// The self-hosted relay: one Node process. HTTP for pairing, WebSocket rooms
// for sync (docs/plans/2026-12-02-device-pairing.md).
//
// Identity is pairing-only. The relay carries ciphertext and membership; it
// never holds a private key or a group key.

import {
  createServer as createHttpServer,
  type IncomingMessage,
  type Server,
  type ServerResponse,
} from "node:http";
import { randomUUID } from "node:crypto";
import type { Duplex } from "node:stream";
import type { DatabaseSync } from "node:sqlite";
import { deviceRow, isMember, openDatabase, sharedGroup, touchDevice } from "./db.ts";
import { BadChatId, DeviceHub, mayReach } from "./device-room.ts";
import { authorizeChat, ChatHub, handleChatRequest, type ChatReply } from "./chat-room.ts";
import { bearerToken, verifyDeviceJwt } from "./device-auth.ts";
import { handlePairRequest, RELAY_AUDIENCE, type PairContext, type Request, type Response } from "./pair-routes.ts";
import { RegistryHub, RegistryStore } from "./registry-room.ts";
import { acceptWebSocket } from "./ws.ts";

export interface RelayOptions {
  /** SQLite path, or ":memory:" (tests). */
  database?: string;
  /** Mounted database handle (tests share one). */
  db?: DatabaseSync;
  /** Clock override for tests. */
  now?: () => number;
  claimRateLimit?: { max: number; windowSecs: number };
}

export interface Relay {
  server: Server;
  db: DatabaseSync;
  /** Bind an ephemeral port and return the base URL. */
  listen(port?: number, host?: string): Promise<string>;
  close(): Promise<void>;
}

const MAX_BODY_BYTES = 64 * 1024;

function readBody(request: IncomingMessage): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let size = 0;
    request.on("data", (chunk: Buffer) => {
      size += chunk.length;
      if (size > MAX_BODY_BYTES) {
        reject(new Error("request body too large"));
        request.destroy();
        return;
      }
      chunks.push(chunk);
    });
    request.on("end", () => {
      const text = Buffer.concat(chunks).toString("utf8");
      if (text.trim().length === 0) {
        resolve(undefined);
        return;
      }
      try {
        resolve(JSON.parse(text));
      } catch {
        reject(new Error("request body is not JSON"));
      }
    });
    request.on("error", reject);
  });
}

function send(response: ServerResponse, status: number, body: unknown): void {
  if (status === 204 || body === null || body === undefined) {
    response.writeHead(status, { "content-length": "0" });
    response.end();
    return;
  }
  const payload = Buffer.from(JSON.stringify(body), "utf8");
  response.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "content-length": String(payload.length),
  });
  response.end(payload);
}

function headersOf(request: IncomingMessage): Record<string, string | undefined> {
  const headers: Record<string, string | undefined> = {};
  for (const [key, value] of Object.entries(request.headers)) {
    headers[key] = Array.isArray(value) ? value[0] : value;
  }
  return headers;
}

/** A `{group}` path segment, or null when it is not a group id. */
function groupFromPath(path: string, prefix: string, suffix: string): string | null {
  if (!path.startsWith(prefix) || !path.endsWith(suffix)) return null;
  const middle = path.slice(prefix.length, path.length - suffix.length);
  if (middle.includes("/")) return null;
  const decoded = decodeURIComponent(middle);
  return /^[0-9a-fA-F]{32}$/.test(decoded) ? decoded.toLowerCase() : null;
}

interface DevicePath {
  deviceId: string;
  /** Whatever follows `/device/{deviceId}/`. */
  rest: string;
}

/** A `/device/{deviceId}/…` path, or null when it is not one. */
function deviceFromPath(path: string): DevicePath | null {
  if (!path.startsWith("/device/")) return null;
  const tail = path.slice("/device/".length);
  const slash = tail.indexOf("/");
  const raw = slash === -1 ? tail : tail.slice(0, slash);
  let deviceId: string;
  try {
    deviceId = decodeURIComponent(raw);
  } catch {
    return null;
  }
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(deviceId)) return null;
  return { deviceId, rest: slash === -1 ? "" : tail.slice(slash + 1) };
}

interface ChatPath {
  chatId: string;
  /** Whatever follows `/chat2/{chatId}`, starting with `/` (or ""). */
  route: string;
}

/** A `/chat2/{chatId}/…` path, or null when it is not one. */
function chatFromPath(path: string): ChatPath | null {
  if (!path.startsWith("/chat2/")) return null;
  const tail = path.slice("/chat2/".length);
  const slash = tail.indexOf("/");
  const raw = slash === -1 ? tail : tail.slice(0, slash);
  let chatId: string;
  try {
    chatId = decodeURIComponent(raw);
  } catch {
    return null;
  }
  if (!/^[A-Za-z0-9_-]{1,128}$/.test(chatId)) return null;
  return { chatId, route: slash === -1 ? "" : tail.slice(slash) };
}

/** Write a chat reply: a Buffer verbatim, an object as JSON, nothing as empty. */
function reply(response: ServerResponse, result: ChatReply): void {
  const headers: Record<string, string> = { ...(result.headers ?? {}) };
  if (result.body === undefined || result.body === null) {
    response.writeHead(result.status, { ...headers, "content-length": "0" });
    response.end();
    return;
  }
  if (Buffer.isBuffer(result.body)) {
    headers["content-length"] = String(result.body.length);
    response.writeHead(result.status, headers);
    response.end(result.body);
    return;
  }
  send(response, result.status, result.body);
}

export function createRelay(options: RelayOptions = {}): Relay {
  const db = options.db ?? openDatabase(options.database ?? ":memory:");
  const nowFn = options.now ?? (() => Math.floor(Date.now() / 1000));
  const ctx: PairContext = {
    db,
    now: nowFn,
    claimRateLimit: options.claimRateLimit,
  };
  const hub = new RegistryHub(db);
  const devices = new DeviceHub(db);
  const chats = new ChatHub(db);

  /** Authenticate a device from a bearer header or a `?token=` query. */
  function authenticate(request: IncomingMessage, url: URL): string | null {
    const headers = headersOf(request);
    const token = bearerToken(headers) ?? url.searchParams.get("token");
    if (token === null) return null;
    try {
      return verifyDeviceJwt(
        token,
        (deviceId) => {
          const row = db.prepare("SELECT sign_pub FROM device WHERE id = ?").get(deviceId) as
            | { sign_pub: string }
            | undefined;
          return row?.sign_pub;
        },
        RELAY_AUDIENCE,
        nowFn(),
      );
    } catch {
      return null;
    }
  }

  const server = createHttpServer(async (request, response) => {
    const url = new URL(request.url ?? "/", "http://relay.invalid");
    const path = url.pathname;

    try {
      if (path === "/health") {
        send(response, 200, { ok: true, service: "zeron-relay" });
        return;
      }
      if (path.startsWith("/pair/")) {
        if (request.method === "OPTIONS") {
          send(response, 204, null);
          return;
        }
        let body: unknown;
        try {
          body = await readBody(request);
        } catch (error) {
          send(response, 400, { error: (error as Error).message });
          return;
        }
        const result: Response = handlePairRequest(ctx, {
          method: request.method ?? "GET",
          path,
          headers: headersOf(request),
          body,
          remote: request.socket.remoteAddress ?? undefined,
        });
        send(response, result.status, result.body);
        return;
      }

      const rowsGroup =
        groupFromPath(path, "/registry/", "/rows") ?? groupFromPath(path, "/registry/", "/push");
      const wantsRows = path.endsWith("/rows");
      if (rowsGroup !== null) {
        const deviceId = authenticate(request, url);
        if (deviceId === null) {
          send(response, 401, { error: "missing or invalid device token" });
          return;
        }
        if (!isMember(db, rowsGroup, deviceId)) {
          send(response, 403, { error: "not a member of this group" });
          return;
        }
        const store = new RegistryStore(db, rowsGroup);
        const since = Number(url.searchParams.get("since") ?? "0");
        const cursor = Number.isFinite(since) && since >= 0 ? since : 0;
        if (request.method === "GET" && wantsRows) {
          send(response, 200, {
            seq: store.seq(),
            gcFloor: store.gcFloor(),
            rows: store.rowsSince(cursor),
          });
          return;
        }
        if (request.method === "POST") {
          let body: unknown;
          try {
            body = await readBody(request);
          } catch (error) {
            send(response, 400, { error: (error as Error).message });
            return;
          }
          const outcome = store.applyPushBatch(
            (body ?? {}) as Record<string, unknown>,
          );
          if (!outcome.ok) {
            send(response, 400, { error: outcome.message, code: outcome.code });
            return;
          }
          const rows = outcome.applied > 0 ? store.rowsSince(outcome.seq - 1) : [];
          hub.broadcastRows(rowsGroup, outcome.seq, rows);
          send(response, 200, {
            batch: outcome.batch,
            seq: outcome.seq,
            applied: outcome.applied,
          });
          return;
        }
        send(response, 405, { error: "method not allowed" });
        return;
      }

      const device = deviceFromPath(path);
      if (device !== null) {
        const caller = authenticate(request, url);
        if (caller === null) {
          send(response, 401, { error: "missing or invalid device token" });
          return;
        }
        const target = device.deviceId;
        if (deviceRow(db, target) === undefined) {
          send(response, 404, { error: "unknown device" });
          return;
        }
        const isSelf = caller === target;
        if (!isSelf && sharedGroup(db, caller, target) === undefined) {
          send(response, 403, { error: "not paired with this device" });
          return;
        }
        touchDevice(db, caller, nowFn());

        // Host-published JSON slots (repos/branches snapshot; capability
        // metadata). Any paired device may read the last-known snapshot; only
        // the room's own device may write it.
        const sidecar = device.rest.match(/^sidecar\/([a-z0-9-]{1,64})$/);
        if (sidecar !== null) {
          const name = sidecar[1]!;
          if (request.method === "GET") {
            const row = db
              .prepare("SELECT value FROM sidecar WHERE device_id = ? AND name = ?")
              .get(target, name) as { value: string } | undefined;
            if (row === undefined) {
              send(response, 404, { error: "not_found" });
              return;
            }
            send(response, 200, JSON.parse(row.value) as unknown);
            return;
          }
          if (request.method === "POST") {
            if (!isSelf) {
              send(response, 403, { error: "only this device may publish its sidecars" });
              return;
            }
            let body: unknown;
            try {
              body = await readBody(request);
            } catch (error) {
              send(response, 400, { error: (error as Error).message });
              return;
            }
            if (body === undefined) {
              send(response, 400, { error: "sidecar body is required" });
              return;
            }
            db.prepare(
              `INSERT INTO sidecar (device_id, name, value, updated_at) VALUES (?, ?, ?, ?)
               ON CONFLICT(device_id, name) DO UPDATE SET
                 value = excluded.value, updated_at = excluded.updated_at`,
            ).run(target, name, JSON.stringify(body), nowFn());
            send(response, 200, { ok: true });
            return;
          }
          send(response, 405, { error: "method not allowed" });
          return;
        }

        if (device.rest === "status" && request.method === "GET") {
          send(response, 200, devices.status(target));
          return;
        }

        // Pairing made membership the claim: a room's device exists as soon
        // as it has paired. Kept for wire parity with the Workers room — a
        // session device no longer needs a first-join owner write.
        if (device.rest === "claim" && request.method === "POST") {
          if (!isSelf) {
            send(response, 403, { error: "only this device may claim its room" });
            return;
          }
          send(response, 200, { ok: true });
          return;
        }

        // Durable command nudge: "chat X has pending commands — open its doc
        // and drain". The payload is only a chat id; the host validates it
        // against its own doc before executing anything.
        if (device.rest === "nudge" && request.method === "POST") {
          let body: unknown;
          try {
            body = await readBody(request);
          } catch (error) {
            send(response, 400, { error: (error as Error).message });
            return;
          }
          const chatId = (body as { chatId?: unknown } | undefined)?.chatId;
          if (typeof chatId !== "string") {
            send(response, 400, { error: "bad_chat_id" });
            return;
          }
          try {
            const queued = devices.nudge(target, chatId);
            if (!queued) {
              send(response, 503, { error: "nudge_queue_full", retryable: true });
              return;
            }
            send(response, 200, {
              delivered: devices.status(target).hostConnected,
              queued: true,
            });
          } catch (error) {
            if (error instanceof BadChatId) {
              send(response, 400, { error: "bad_chat_id" });
              return;
            }
            throw error;
          }
          return;
        }

        send(response, 404, { error: "not found" });
        return;
      }

      const chat = chatFromPath(path);
      if (chat !== null) {
        const caller = authenticate(request, url);
        if (caller === null) {
          send(response, 401, { error: "missing or invalid device token" });
          return;
        }
        const group = authorizeChat(db, chat.chatId, caller, nowFn());
        if (group === undefined) {
          send(response, 403, { error: "not paired with this chat" });
          return;
        }
        touchDevice(db, caller, nowFn());
        const result = await handleChatRequest(
          { db, hub: chats, now: nowFn },
          request,
          url,
          chat.chatId,
          chat.route,
          caller,
        );
        reply(response, result);
        return;
      }

      send(response, 404, { error: "not found" });
    } catch (error) {
      console.error("[relay] unhandled request failure", error);
      send(response, 500, { error: "internal error" });
    }
  });

  server.on("upgrade", (request: IncomingMessage, socket: Duplex) => {
    const url = new URL(request.url ?? "/", "http://relay.invalid");

    const groupId = groupFromPath(url.pathname, "/registry/", "/ws");
    if (groupId !== null) {
      const deviceId = authenticate(request, url);
      if (deviceId === null) {
        socket.end("HTTP/1.1 401 Unauthorized\r\n\r\n");
        return;
      }
      if (!isMember(db, groupId, deviceId)) {
        socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
        return;
      }
      const ws = acceptWebSocket(request, socket, deviceId);
      if (ws === null) return;
      hub.attach(groupId, ws);
      ws.onMessage = (text) => hub.onMessage(groupId, ws, text);
      ws.onClose = () => hub.detach(groupId, ws);
      return;
    }

    const device = deviceFromPath(url.pathname);
    if (device !== null && device.rest === "ws") {
      const caller = authenticate(request, url);
      if (caller === null) {
        socket.end("HTTP/1.1 401 Unauthorized\r\n\r\n");
        return;
      }
      const target = device.deviceId;
      if (deviceRow(db, target) === undefined) {
        socket.end("HTTP/1.1 404 Not Found\r\n\r\n");
        return;
      }
      const role = url.searchParams.get("role") === "host" ? "host" : "client";
      if (role === "host") {
        // The device's own backend claims the room; every client dial is
        // checked against the group it shares with this device.
        if (caller !== target) {
          socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
          return;
        }
      } else if (!mayReach(db, caller, target)) {
        socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
        return;
      }
      const ws = acceptWebSocket(request, socket, caller);
      if (ws === null) return;
      touchDevice(db, caller, nowFn());
      const conn = devices.attach(target, ws, {
        role,
        connId: url.searchParams.get("connId") ?? randomUUID(),
        deviceId: caller,
        nudgeAck: url.searchParams.get("nudgeAck") === "1",
      });
      ws.onActivity = () => devices.markActivity(conn);
      ws.onMessage = () => devices.onText(conn);
      ws.onBinary = (bytes) => devices.onBinary(conn, bytes);
      ws.onClose = () => devices.detach(conn);
      return;
    }

    const chat = chatFromPath(url.pathname);
    if (chat !== null && chat.route === "/ws") {
      const caller = authenticate(request, url);
      if (caller === null) {
        socket.end("HTTP/1.1 401 Unauthorized\r\n\r\n");
        return;
      }
      if (authorizeChat(db, chat.chatId, caller, nowFn()) === undefined) {
        socket.end("HTTP/1.1 403 Forbidden\r\n\r\n");
        return;
      }
      const ws = acceptWebSocket(request, socket, caller);
      if (ws === null) return;
      touchDevice(db, caller, nowFn());
      const hostDevice = url.searchParams.get("hostDevice") ?? "";
      chats.attach(chat.chatId, ws, caller, hostDevice);
      ws.onMessage = () => chats.onText(chat.chatId, ws);
      ws.onBinary = (bytes) => chats.onBinary(chat.chatId, ws, bytes);
      ws.onClose = () => chats.detach(chat.chatId, ws);
      return;
    }

    socket.end("HTTP/1.1 404 Not Found\r\n\r\n");
  });

  return {
    server,
    db,
    listen(port = 0, host = "127.0.0.1"): Promise<string> {
      return new Promise((resolve, reject) => {
        server.once("error", reject);
        server.listen(port, host, () => {
          const address = server.address();
          if (address === null || typeof address === "string") {
            reject(new Error("relay did not get a TCP address"));
            return;
          }
          resolve(`http://${host}:${address.port}`);
        });
      });
    },
    close(): Promise<void> {
      return new Promise((resolve, reject) => {
        server.close((error) => (error ? reject(error) : resolve()));
      });
    },
  };
}

/** `node src/server.ts` — the self-hosted default. */
if (import.meta.url === `file://${process.argv[1]}`) {
  const port = Number(process.env.ZERON_RELAY_PORT ?? 27641);
  const host = process.env.ZERON_RELAY_HOST ?? "127.0.0.1";
  const database = process.env.ZERON_RELAY_DB ?? "zeron-relay.sqlite";
  const relay = createRelay({ database });
  relay.listen(port, host).then((url) => {
    console.log(`[relay] listening on ${url} (db: ${database})`);
  });
}
