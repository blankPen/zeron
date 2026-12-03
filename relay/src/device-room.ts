// DeviceRoom — one room per device: a frame relay for interactive RPC +
// terminal streams + future HTTP tunnel (docs/plans/2026-12-02-device-pairing.md
// §"Device room"). The host keeps one outbound WebSocket; clients multiplex
// over `{s, k, to?, from?, fromDevice?}` headers — a generic byte pipe,
// transport-agnostic by construction.
//
// Frame encoding (binary): uleb128 header-length ‖ UTF-8 JSON header ‖ payload.
// - client → relay: the relay stamps `from = connId` and `fromDevice` (the
//   device the JWT proved) and forwards to the host socket. Nothing a client
//   puts in its own header reaches the host.
// - host → relay: must carry `to = connId`; the relay strips routing keys and
//   delivers to that client socket.
//
// Authorization is pairing identity: the host role requires the caller to be
// the room's own device, and a client must share a group with it
// (`sharedGroup`). The relay is transport only — it never sees plaintext
// chat content or key material.

import { randomUUID } from "node:crypto";
import type { DatabaseSync } from "node:sqlite";
import { sharedGroup } from "./db.ts";
import type { WebSocket } from "./ws.ts";

/** Stream id, unique per (connId, logical stream). */
export interface DeviceFrameHeader {
  s: string;
  /** Stream kind: "rpc" | "term" | … — opaque to the relay. */
  k: string;
  /** Routing: host→client target. */
  to?: string;
  /** Routing: client→host origin (stamped by the relay). */
  from?: string;
  /** The client's verified device (stamped by the relay, never relayed from
   * a client's frame). */
  fromDevice?: string;
}

/** `uleb128 header-length ‖ UTF-8 JSON ‖ payload` (matches
 * crates/rpc/src/device_room.rs and the Workers room). */
export function encodeDeviceFrame(header: DeviceFrameHeader, payload: Buffer): Buffer {
  const headerBytes = Buffer.from(JSON.stringify(header), "utf8");
  let length = headerBytes.length;
  const varint: number[] = [];
  do {
    let byte = length & 0x7f;
    length >>>= 7;
    if (length > 0) byte |= 0x80;
    varint.push(byte);
  } while (length > 0);
  return Buffer.concat([Buffer.from(varint), headerBytes, payload]);
}

export function decodeDeviceFrame(bytes: Buffer): { header: DeviceFrameHeader; payload: Buffer } {
  let offset = 0;
  let headerLength = 0;
  let shift = 0;
  for (;;) {
    if (offset >= bytes.length || shift > 28) throw new Error("bad header length");
    const byte = bytes[offset]!;
    offset += 1;
    headerLength += (byte & 0x7f) * 2 ** shift;
    shift += 7;
    if ((byte & 0x80) === 0) break;
  }
  if (offset + headerLength > bytes.length) throw new Error("truncated header");
  const header = JSON.parse(bytes.subarray(offset, offset + headerLength).toString("utf8")) as DeviceFrameHeader;
  if (typeof header !== "object" || header === null || typeof header.s !== "string" || typeof header.k !== "string") {
    throw new Error("bad header");
  }
  return { header, payload: bytes.subarray(offset + headerLength) };
}

/** Control frames the relay itself emits (kind " relay"). */
// MUST byte-match crates/rpc device-frames RELAY_KIND — clients compare with
// ===; a mismatch makes host_offline/host_closed invisible to them.
export const RELAY_KIND = " relay";

/** Nudge frames: "this chat's doc has pending commands — open it and drain".
 * Durable: queued while the host is offline, replayed on its next join. */
export const NUDGE_KIND = "nudge";
export const NUDGE_ACK_KIND = "nudgeAck";
export const NUDGE_PAGE = 64;
export const NUDGE_CAP = 4096;
const CHAT_ID_RE = /^[A-Za-z0-9_-]{1,64}$/;

/** How long a host socket may go without proving liveness before the relay
 * stops routing to it. A host whose network dies silently (lid, NAT reaping
 * an idle flow) leaves a socket the OS still calls open: no close event ever
 * fires, so without this window clients would pipe frames into a corpse.
 * Hosts ping every 10s (crates/rpc/src/device_room.rs PING_INTERVAL), and the
 * window is 7.5 of those. */
export const HOST_LIVENESS_MS = 75_000;

/** A nudgeAck host's seen-but-unacked receipts are retried after this pause
 * (mirrors the Workers alarm). */
const REPLAY_DELAY_MS = 5_000;

interface Connection {
  ws: WebSocket;
  target: string;
  role: "host" | "client";
  connId: string;
  /** The device the dial's JWT proved. */
  deviceId: string;
  joinedAt: number;
  lastSeenAt: number;
  nudgeAck: boolean;
  nudgeInflight: Set<string>;
  replayTimer?: ReturnType<typeof setTimeout>;
}

export interface AttachOptions {
  role: "host" | "client";
  connId: string;
  deviceId: string;
  nudgeAck: boolean;
}

const nowMs = (): number => Date.now();

/**
 * In-process registry of the device rooms. One live host socket per device;
 * any number of client sockets keyed by `connId`.
 *
 * Pure of HTTP: the server authenticates, this class routes.
 */
export class DeviceHub {
  private readonly hosts = new Map<string, Connection>();
  private readonly clients = new Map<string, Map<string, Connection>>();
  private readonly db: DatabaseSync;

  constructor(db: DatabaseSync) {
    this.db = db;
  }

  /** Register a freshly accepted socket. Hosts supersede their predecessor; */
  attach(target: string, ws: WebSocket, options: AttachOptions): Connection {
    const at = nowMs();
    const conn: Connection = {
      ws,
      target,
      role: options.role,
      connId: options.connId,
      deviceId: options.deviceId,
      joinedAt: at,
      lastSeenAt: at,
      nudgeAck: options.nudgeAck,
      nudgeInflight: new Set<string>(),
    };

    if (options.role === "host") {
      const previous = this.hosts.get(target);
      // Install the successor BEFORE closing the predecessor: the close handler
      // then sees a live host and does not knock clients off the new link.
      this.hosts.set(target, conn);
      previous?.ws.close(4409, "superseded by new host connection");
      this.replayNudges(conn);
    } else {
      let room = this.clients.get(target);
      if (!room) {
        room = new Map();
        this.clients.set(target, room);
      }
      const previous = room.get(options.connId);
      room.set(options.connId, conn);
      previous?.ws.close(4409, "superseded by new client connection");
    }
    return conn;
  }

  /** A socket closed: announce it to the counterpart whose streams it served. */
  detach(conn: Connection): void {
    if (conn.replayTimer !== undefined) {
      clearTimeout(conn.replayTimer);
      conn.replayTimer = undefined;
    }
    const target = conn.target;
    if (conn.role === "client") {
      const room = this.clients.get(target);
      if (room?.get(conn.connId) !== conn) return; // superseded: the new socket owns the streams
      room.delete(conn.connId);
      if (room.size === 0) this.clients.delete(target);
      const host = this.liveHost(target);
      host?.ws.sendBinary(
        encodeDeviceFrame(
          { s: "", k: RELAY_KIND, from: conn.connId },
          encodeRelayError("client_closed"),
        ),
      );
      return;
    }
    if (this.hosts.get(target) === conn) this.hosts.delete(target);
    // Only a host that leaves no live successor may tear clients' links down:
    // a superseded predecessor closing must not knock clients off its
    // replacement.
    const successor = this.liveHost(target, conn);
    if (successor) return;
    const room = this.clients.get(target);
    if (!room) return;
    for (const client of room.values()) {
      this.deliver(client, { s: "", k: RELAY_KIND }, encodeRelayError("host_closed"));
    }
  }

  /** The host socket to route to: proven alive inside [`HOST_LIVENESS_MS`].
   * `exclude` skips a socket whose close is being handled. */
  liveHost(target: string, exclude?: Connection): Connection | undefined {
    const host = this.hosts.get(target);
    if (!host || host === exclude) return undefined;
    return nowMs() - Math.max(host.lastSeenAt, host.joinedAt) <= HOST_LIVENESS_MS
      ? host
      : undefined;
  }

  /** Liveness for the host socket, kept by the ws layer's frame callback. */
  markActivity(conn: Connection): void {
    conn.lastSeenAt = nowMs();
  }

  /** Text frames are not part of the device protocol (JSON lives in headers). */
  onText(conn: Connection): void {
    this.markActivity(conn);
  }

  /** A binary frame from a client or the host. */
  onBinary(conn: Connection, bytes: Buffer): void {
    this.markActivity(conn);
    let header: DeviceFrameHeader;
    let payload: Buffer;
    try {
      ({ header, payload } = decodeDeviceFrame(bytes));
    } catch {
      conn.ws.close(1002, "Frame error");
      return;
    }

    if (conn.role === "client") {
      const host = this.liveHost(conn.target);
      if (!host) {
        // Host offline: bounce a relay-level error so the client surfaces
        // "device is asleep" instead of hanging.
        this.deliver(conn, { s: header.s, k: RELAY_KIND }, encodeRelayError("host_offline"));
        return;
      }
      this.deliver(
        host,
        { s: header.s, k: header.k, from: conn.connId, fromDevice: conn.deviceId },
        payload,
      );
      return;
    }

    if (header.k === NUDGE_ACK_KIND && conn.nudgeAck) {
      try {
        const ack = JSON.parse(payload.toString("utf8")) as { chatId?: string; token?: string };
        if (typeof ack.chatId === "string" && typeof ack.token === "string") {
          acknowledgeNudge(this.db, conn.target, ack.chatId, ack.token);
          conn.nudgeInflight.delete(ack.token);
          this.scheduleReplay(conn);
        }
      } catch {
        /* A malformed ACK cannot retire work. */
      }
      return;
    }

    const to = header.to;
    if (!to) return;
    const client = this.clients.get(conn.target)?.get(to);
    if (!client) {
      this.deliver(conn, { s: header.s, k: RELAY_KIND, to }, encodeRelayError("client_gone"));
      return;
    }
    this.deliver(client, { s: header.s, k: header.k }, payload);
  }

  /** Queue a wake for `chatId`; true when accepted. */
  nudge(target: string, chatId: string): boolean {
    if (!CHAT_ID_RE.test(chatId)) throw new BadChatId();
    const queued = enqueueNudge(this.db, target, chatId);
    const host = this.liveHost(target);
    if (host) this.replayNudges(host);
    return queued;
  }

  status(target: string): { hostConnected: boolean; hostSockets: number } {
    return {
      hostConnected: this.liveHost(target) !== undefined,
      hostSockets: this.hosts.has(target) ? 1 : 0,
    };
  }

  /** Send the device's pending receipts to its host, paged. */
  private replayNudges(host: Connection): void {
    const inflight = host.nudgeInflight;
    let sent = 0;
    for (const row of pendingNudges(this.db, host.target)) {
      if (host.nudgeAck && inflight.has(row.token)) continue;
      if (host.nudgeAck ? inflight.size >= NUDGE_PAGE : sent >= NUDGE_PAGE) break;
      // The wildcard receipt means "sweep every chat"; only a host that ACKs
      // can retire it, so best-effort hosts skip it.
      if (row.chat_id === "*" && !host.nudgeAck) continue;
      this.deliver(
        host,
        { s: row.chat_id, k: NUDGE_KIND },
        Buffer.from(JSON.stringify({ chatId: row.chat_id, token: row.token }), "utf8"),
      );
      if (host.nudgeAck) inflight.add(row.token);
      else acknowledgeNudge(this.db, host.target, row.chat_id, row.token);
      sent += 1;
    }
    if (host.nudgeAck && (sent > 0 || inflight.size > 0)) this.scheduleReplay(host);
  }

  /** Retry withheld receipts after a pause, in case the ACK was lost. */
  private scheduleReplay(host: Connection): void {
    if (host.replayTimer !== undefined) return;
    host.replayTimer = setTimeout(() => {
      host.replayTimer = undefined;
      if (host.ws.closed || this.hosts.get(host.target) !== host) return;
      host.nudgeInflight.clear();
      this.replayNudges(host);
    }, REPLAY_DELAY_MS);
    // Never keep the relay process alive just for a retry.
    (host.replayTimer as { unref?: () => void }).unref?.();
  }

  private deliver(conn: Connection, header: DeviceFrameHeader, payload: Buffer): void {
    try {
      conn.ws.sendBinary(encodeDeviceFrame(header, payload));
    } catch {
      /* stale socket */
    }
  }
}

export class BadChatId extends Error {
  constructor() {
    super("bad chat id");
  }
}

export interface PendingNudge {
  chat_id: string;
  token: string;
}

/** Queue a wake; a full queue drops the NEW one and leaves a wildcard receipt
 * so the sender's command is reconciled on the host's next join. */
export function enqueueNudge(db: DatabaseSync, deviceId: string, chatId: string): boolean {
  const exists = db
    .prepare("SELECT 1 AS ok FROM nudge WHERE device_id = ? AND chat_id = ?")
    .get(deviceId, chatId) as { ok: number } | undefined;
  const count = db
    .prepare("SELECT count(*) AS n FROM nudge WHERE device_id = ?")
    .get(deviceId) as { n: number } | undefined;
  if (!exists && (count?.n ?? 0) >= NUDGE_CAP) {
    // Never silently discard an accepted wake: new senders keep their command
    // and retry a 503; the wildcard covers older best-effort senders.
    db.prepare(
      `INSERT INTO nudge_reconcile (device_id, token) VALUES (?, ?)
       ON CONFLICT(device_id) DO UPDATE SET token = excluded.token`,
    ).run(deviceId, randomUUID());
    return false;
  }
  db.prepare(
    `INSERT INTO nudge (device_id, chat_id, token, queued_at) VALUES (?, ?, ?, ?)
     ON CONFLICT(device_id, chat_id) DO UPDATE SET
       token = excluded.token, queued_at = excluded.queued_at`,
  ).run(deviceId, chatId, randomUUID(), nowMs());
  return true;
}

/** The wildcard receipt (if any) first, then the oldest page of chats. */
export function pendingNudges(db: DatabaseSync, deviceId: string): PendingNudge[] {
  const reconcile = db
    .prepare("SELECT '*' AS chat_id, token FROM nudge_reconcile WHERE device_id = ?")
    .all(deviceId) as unknown as PendingNudge[];
  const rows = db
    .prepare(
      `SELECT chat_id, token FROM nudge WHERE device_id = ?
       ORDER BY queued_at, chat_id LIMIT ?`,
    )
    .all(deviceId, NUDGE_PAGE * 2) as unknown as PendingNudge[];
  return [...reconcile, ...rows];
}

/** Retire a receipt — only the token that delivered it. */
export function acknowledgeNudge(
  db: DatabaseSync,
  deviceId: string,
  chatId: string,
  token: string,
): void {
  if (chatId === "*") {
    db.prepare("DELETE FROM nudge_reconcile WHERE device_id = ? AND token = ?").run(deviceId, token);
  } else {
    db.prepare("DELETE FROM nudge WHERE device_id = ? AND chat_id = ? AND token = ?").run(
      deviceId,
      chatId,
      token,
    );
  }
}

/** Whether a dialed client may reach `target`'s room. */
export function mayReach(db: DatabaseSync, caller: string, target: string): boolean {
  return caller === target || sharedGroup(db, caller, target) !== undefined;
}

function encodeRelayError(code: string): Buffer {
  return Buffer.from(JSON.stringify({ error: code }), "utf8");
}
