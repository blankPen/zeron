// The chat2 session room, ported from the Workers edge (edge/src/chat-room.ts)
// onto node:sqlite + in-process sockets, with the pairing identity model.
//
// A room is scoped by a chat id; the first paired device to touch the chat
// claims it for its group, and every later request must come from a live
// member of that group (or of a group it merged into). The room's entire job:
//
// - append opaque update blobs to a seq-ordered log and relay them to live
//   sockets;
// - store one client-built checkpoint plus its frontier, and serve it back
//   (range-resumable);
// - store and serve the host-published `/tail` and `/diff` sidecars verbatim.
//
// All CRDT semantics live in the clients. Cold start is a table read; the
// relay never parses an update. The Workers relay layer
// (docs/design/relay-layer.md) is off in the self-hosted relay, so `state`
// never advertises `relay` and relay frame types get a clean `bad_frame`.

import type { IncomingMessage } from "node:http";
import type { DatabaseSync } from "node:sqlite";
import { groupsOf, isMember, sharedGroup } from "./db.ts";
import { decodeFrame, encodeFrame, FRAME, RELAY_FRAME_TYPES, type FrameType } from "./chat-frames.ts";
import {
  appendBlob,
  appendRow,
  blobSize,
  blobType,
  commitCheckpoint,
  commitStagedCheckpoint,
  deleteBlob,
  getBlob,
  headSeq,
  logStats,
  putBlob,
  rowsAfter,
  CHECKPOINT_BLOB,
  FRONTIER_BLOB,
  MAX_ROW_BYTES,
  roomRow,
  STAGED_CHECKPOINT_BLOB,
  type LogRow,
} from "./chat-log.ts";
import type { WebSocket } from "./ws.ts";

/** Inbound frame budget: one pushed row (+ header slack). */
export const MAX_FRAME_BYTES = MAX_ROW_BYTES + 8192;
/** Host-published sidecar budget (tail JSON / diff payload). */
export const MAX_SIDECAR_BYTES = 4 * 1024 * 1024;
/** One checkpoint request's most; a larger one comes in parts. */
export const MAX_CHECKPOINT_BYTES = 32 * 1024 * 1024;
/** One `/checkpoint-part` piece's most. */
export const MAX_CHECKPOINT_PART_BYTES = 8 * 1024 * 1024;
/** The most a checkpoint sent in parts may come to. */
export const MAX_STAGED_CHECKPOINT_BYTES = 256 * 1024 * 1024;
/** Presence beats older than this are swept before /stats. */
const PRESENCE_TTL_MS = 30_000;
/** Per-device push quota, rolling window (in-memory; it exists to contain a
 * runaway client loop, not to meter honest traffic). */
const QUOTA_WINDOW_MS = 60_000;
const QUOTA_MAX_PUSHES = 300;
const QUOTA_MAX_BYTES = 8 * 1024 * 1024;
/** A buffered `/rows` response cap. Past it the response ends without
 * `rowsDone`; the client's cursor advances per row and the next pull resumes. */
const ROWS_BODY_CAP = 4 * 1024 * 1024;
const CHAT_ID_RE = /^[A-Za-z0-9_-]{1,128}$/;

/** Resolve (and on first touch, claim) the chat's owning group for `caller`.
 * `undefined` = the caller may not touch this chat. */
export function authorizeChat(
  db: DatabaseSync,
  chatId: string,
  caller: string,
  now: number,
): string | undefined {
  if (!CHAT_ID_RE.test(chatId)) return undefined;
  const room = roomRow(db, chatId);
  if (room === undefined) {
    const groups = groupsOf(db, caller);
    if (groups.length === 0) return undefined;
    const group = [...groups].sort()[0]!;
    db.prepare(
      `INSERT INTO chat_room (chat_id, group_id, claimed_by, created_at) VALUES (?, ?, ?, ?)`,
    ).run(chatId, group, caller, now);
    return group;
  }
  if (isMember(db, room.group_id, caller)) return room.group_id;
  // A merge may have retired the claimed group's rows; the claimed device is
  // the bridge, and once it shares a group with the caller, re-home the chat.
  const shared = sharedGroup(db, caller, room.claimed_by);
  if (shared === undefined) return undefined;
  const groupExists = db.prepare("SELECT 1 AS ok FROM grp WHERE id = ?").get(room.group_id) as
    | { ok: number }
    | undefined;
  if (groupExists === undefined) {
    db.prepare("UPDATE chat_room SET group_id = ? WHERE chat_id = ?").run(shared, chatId);
  }
  return shared;
}

interface SocketState {
  ready: boolean;
  device: string;
  hostDevice: string;
}

interface Attached {
  socket: WebSocket;
  state: SocketState;
}

interface QuotaWindow {
  since: number;
  pushes: number;
  bytes: number;
}

/** All live chat sockets, per-device quotas, and presence. */
export class ChatHub {
  private readonly db: DatabaseSync;
  private readonly sockets = new Map<string, Set<Attached>>();
  private readonly quotients = new Map<string, QuotaWindow>();
  private readonly presence = new Map<string, Map<string, number>>();

  constructor(db: DatabaseSync) {
    this.db = db;
  }

  connections(chatId: string): number {
    return this.sockets.get(chatId)?.size ?? 0;
  }

  attach(chatId: string, socket: WebSocket, device: string, hostDevice: string): void {
    const set = this.sockets.get(chatId) ?? new Set<Attached>();
    set.add({ socket, state: { ready: false, device, hostDevice } });
    this.sockets.set(chatId, set);
  }

  detach(chatId: string, socket: WebSocket): void {
    const set = this.sockets.get(chatId);
    if (set === undefined) return;
    for (const attached of set) if (attached.socket === socket) set.delete(attached);
    if (set.size === 0) this.sockets.delete(chatId);
    this.presence.get(chatId)?.delete(socket.device);
  }

  /** A text frame is not part of the protocol (binary only). */
  onText(_chatId: string, socket: WebSocket): void {
    socket.close(1003, "binary frames only");
  }

  onBinary(chatId: string, socket: WebSocket, bytes: Buffer): void {
    if (bytes.length > MAX_FRAME_BYTES) {
      socket.close(1009, "frame too large");
      return;
    }
    const frame = decodeFrame(bytes);
    const attached = this.find(chatId, socket);
    if (attached === undefined) return;
    if (frame === undefined) {
      this.send(socket, FRAME.error, { code: "bad_frame", message: "malformed frame" });
      return;
    }
    if (RELAY_FRAME_TYPES.has(frame.type)) {
      this.send(socket, FRAME.error, { code: "bad_frame", message: "the relay layer is off" });
      return;
    }
    switch (frame.type) {
      case FRAME.hello:
        this.handleHello(chatId, socket, attached, frame.header);
        return;
      case FRAME.rowsReq:
        this.handleRowsReq(chatId, socket, attached, frame.header);
        return;
      case FRAME.push:
        this.handlePush(chatId, socket, attached, frame.header, frame.payload);
        return;
      case FRAME.presence:
        this.handlePresence(chatId, socket, attached, frame.header, frame.payload);
        return;
      case FRAME.probe:
        this.send(socket, FRAME.probeOk, { headSeq: headSeq(this.db, chatId) });
        return;
      default:
        this.send(socket, FRAME.error, { code: "bad_frame", message: `unexpected type ${frame.type}` });
    }
  }

  /** Live relay of a row accepted over HTTP. */
  broadcastRow(chatId: string, row: LogRow): void {
    for (const attached of this.sockets.get(chatId) ?? []) {
      if (!attached.state.ready) continue;
      this.send(attached.socket, FRAME.row, { seq: row.seq, device: row.device, batchId: row.batchId }, row.bytes);
    }
  }

  /** Send a row accepted over a socket to the OTHER ready sockets. */
  private broadcastRowExcept(chatId: string, socket: WebSocket, row: LogRow): void {
    for (const attached of this.sockets.get(chatId) ?? []) {
      if (attached.socket === socket || !attached.state.ready) continue;
      this.send(attached.socket, FRAME.row, { seq: row.seq, device: row.device, batchId: row.batchId }, row.bytes);
    }
  }

  presenceOf(chatId: string): Record<string, number> {
    return Object.fromEntries(this.presence.get(chatId) ?? new Map());
  }

  admitQuota(chatId: string, device: string, bytes: number): boolean {
    const key = `${chatId}\u0000${device}`;
    const now = Date.now();
    let window = this.quotients.get(key);
    if (window === undefined || now - window.since > QUOTA_WINDOW_MS) {
      window = { since: now, pushes: 0, bytes: 0 };
      this.quotients.set(key, window);
    }
    window.pushes += 1;
    window.bytes += bytes;
    return window.pushes <= QUOTA_MAX_PUSHES && window.bytes <= QUOTA_MAX_BYTES;
  }

  /** Operator wipe: drop the chat's rows and blobs, close its sockets. */
  reset(chatId: string): void {
    this.db.prepare("DELETE FROM chat_row WHERE chat_id = ?").run(chatId);
    this.db.prepare("DELETE FROM chat_blob WHERE chat_id = ?").run(chatId);
    this.db.prepare("DELETE FROM chat_room WHERE chat_id = ?").run(chatId);
    this.presence.delete(chatId);
    for (const attached of this.sockets.get(chatId) ?? []) {
      try {
        attached.socket.close(4410, "chat room reset");
      } catch {
        /* already gone */
      }
    }
  }

  private handleHello(chatId: string, socket: WebSocket, attached: Attached, header: Record<string, unknown>): void {
    if (typeof header.device === "string" && header.device.length > 0) {
      attached.state.device = header.device;
    }
    attached.state.ready = true;
    const stats = logStats(this.db, chatId);
    const frontier = getBlob(this.db, chatId, FRONTIER_BLOB) ?? Buffer.alloc(0);
    // Metadata + frontier only — the CLIENT decides what to load next
    // (frontier included in its doc → rows only; not → GET /checkpoint first;
    // cursor > headSeq → the relay lost state, re-seed).
    this.send(
      socket,
      FRAME.state,
      {
        headSeq: stats.headSeq,
        seqFloor: stats.seqFloor,
        checkpointSeq: stats.checkpointSeq,
        checkpointSize: stats.checkpointSize,
        rowCount: stats.rowCount,
        rowBytes: stats.rowBytes,
      },
      frontier,
    );
  }

  private handleRowsReq(chatId: string, socket: WebSocket, attached: Attached, header: Record<string, unknown>): void {
    if (!attached.state.ready) {
      this.send(socket, FRAME.error, { code: "hello_first", message: "rows before hello" });
      return;
    }
    const after = typeof header.after === "number" && header.after >= 0 ? header.after : 0;
    const exclude = header.excludeOwn === true ? attached.state.device : undefined;
    for (const row of rowsAfter(this.db, chatId, after, exclude)) {
      this.send(socket, FRAME.row, { seq: row.seq, device: row.device, batchId: row.batchId }, row.bytes);
    }
    this.send(socket, FRAME.rowsDone, { headSeq: headSeq(this.db, chatId) });
  }

  private handlePush(
    chatId: string,
    socket: WebSocket,
    attached: Attached,
    header: Record<string, unknown>,
    payload: Buffer,
  ): void {
    const batchId = typeof header.batchId === "string" ? header.batchId : "";
    // Push errors carry the batchId so clients can retire permanently
    // rejected batches from their replay queues.
    if (!attached.state.ready || batchId === "" || batchId.length > 128) {
      this.send(socket, FRAME.error, {
        code: "bad_push",
        message: "hello first / malformed push",
        batchId,
      });
      return;
    }
    if (!this.admitQuota(chatId, attached.state.device, payload.length)) {
      this.send(socket, FRAME.error, {
        code: "quota",
        message: "per-device push quota exceeded",
        batchId,
      });
      return;
    }
    const outcome = appendRow(
      this.db,
      chatId,
      attached.state.device,
      batchId,
      payload,
      Date.now(),
    );
    if (!outcome.ok) {
      this.send(socket, FRAME.error, {
        code: outcome.error,
        message: `push rejected: ${outcome.error}`,
        batchId,
      });
      return;
    }
    if (!outcome.dup) {
      this.broadcastRowExcept(chatId, socket, {
        seq: outcome.seq,
        device: attached.state.device,
        batchId,
        bytes: payload,
      });
    }
    this.send(socket, FRAME.ack, { batchId, seq: outcome.seq, dup: outcome.dup });
  }

  private handlePresence(
    chatId: string,
    socket: WebSocket,
    attached: Attached,
    header: Record<string, unknown>,
    payload: Buffer,
  ): void {
    if (!attached.state.ready || attached.state.device === "") return;
    const at = typeof header.at === "number" ? header.at : Date.now();
    const beats = this.presence.get(chatId) ?? new Map<string, number>();
    beats.set(attached.state.device, at);
    this.presence.set(chatId, beats);
    this.sweepPresence(chatId);
    // Broadcast-only relay of the opaque payload — no storage; a device that
    // joins later simply waits for the next beat.
    const headerOut = { device: attached.state.device, at };
    for (const peer of this.sockets.get(chatId) ?? []) {
      if (peer.socket === socket || !peer.state.ready) continue;
      this.send(peer.socket, FRAME.presence, headerOut, payload);
    }
  }

  private sweepPresence(chatId: string): void {
    const beats = this.presence.get(chatId);
    if (beats === undefined) return;
    const horizon = Date.now() - PRESENCE_TTL_MS;
    for (const [device, at] of beats) if (at < horizon) beats.delete(device);
  }

  private send(socket: WebSocket, type: FrameType, header: Record<string, unknown>, payload?: Buffer): void {
    try {
      socket.sendBinary(encodeFrame(type, header, payload));
    } catch {
      /* stale socket */
    }
  }

  private find(chatId: string, socket: WebSocket): Attached | undefined {
    for (const attached of this.sockets.get(chatId) ?? []) {
      if (attached.socket === socket) return attached;
    }
    return undefined;
  }
}

// ── HTTP surface ────────────────────────────────────────────────────────────

export interface ChatContext {
  db: DatabaseSync;
  hub: ChatHub;
  now: () => number;
}

/** What the server writes: a Buffer body verbatim, anything else as JSON. */
export interface ChatReply {
  status: number;
  headers?: Record<string, string>;
  body?: Buffer | Record<string, unknown> | null;
}

const json = (body: Record<string, unknown>, status = 200): ChatReply => ({ status, body });

/** Read a raw body up to `cap` bytes; null when it is larger. */
export function readRawBody(request: IncomingMessage, cap: number): Promise<Buffer | null> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let size = 0;
    let tooLarge = false;
    request.on("data", (chunk: Buffer) => {
      if (tooLarge) return;
      size += chunk.length;
      if (size > cap) {
        tooLarge = true;
        chunks.length = 0;
        return;
      }
      chunks.push(chunk);
    });
    request.on("end", () => resolve(tooLarge ? null : Buffer.concat(chunks)));
    request.on("error", reject);
  });
}

function decodeFrontier(raw: string | string[] | undefined): Buffer | undefined {
  const text = Array.isArray(raw) ? raw[0] : raw;
  if (text === undefined) return undefined;
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(text) || text.length % 4 !== 0) return undefined;
  return Buffer.from(text, "base64");
}

/** `bytes=N-` start, or null when the header is absent/unusable. */
function rangeStart(header: string | string[] | undefined): number | null {
  const text = Array.isArray(header) ? header[0] : header;
  if (text === undefined) return null;
  const match = /^bytes=(\d+)-$/.exec(text.trim());
  return match === null ? null : Number(match[1]);
}

function intParam(url: URL, name: string): number | null {
  const raw = url.searchParams.get(name);
  if (raw === null) return null;
  const value = Number(raw);
  return Number.isSafeInteger(value) && value >= 0 ? value : null;
}

/**
 * Handle one `/chat2/{chatId}/{route}` request. The server has already
 * authenticated the caller and checked group membership (`authorizeChat`).
 * `route` is the part after the chat id, starting with `/`.
 */
export async function handleChatRequest(
  ctx: ChatContext,
  request: IncomingMessage,
  url: URL,
  chatId: string,
  route: string,
  device: string,
): Promise<ChatReply> {
  const { db, hub } = ctx;

  if (route === "/checkpoint" && request.method === "POST") {
    const seqCovered = intParam(url, "seqCovered");
    if (seqCovered === null) return json({ error: "bad_seq_covered" }, 400);
    const frontier = decodeFrontier(request.headers["x-chat2-frontier"]);
    if (frontier === undefined) return json({ error: "bad_frontier" }, 400);
    // A checkpoint that claims to cover rows must name its state: an empty
    // frontier label on a content-bearing checkpoint made every fresh reader
    // skip it and park all dependent rows invisibly. Empty stays legal only
    // for seqCovered 0 (the empty-doc seed).
    if (frontier.length === 0 && seqCovered > 0) {
      return json({ error: "bad_frontier", message: "empty frontier on a content checkpoint" }, 400);
    }
    const staged = url.searchParams.get("staged");
    let outcome;
    if (staged !== null) {
      const size = intParam(url, "staged");
      if (size === null || size <= 0) return json({ error: "bad_staged" }, 400);
      outcome = commitStagedCheckpoint(db, chatId, seqCovered, frontier, size, ctx.now());
    } else {
      const body = await readRawBody(request, MAX_CHECKPOINT_BYTES);
      if (body === null) return json({ error: "too_large" }, 413);
      outcome = commitCheckpoint(db, chatId, seqCovered, frontier, body, ctx.now());
    }
    if (!outcome.ok) return json({ error: outcome.error }, 409);
    return json({ ok: true, seqFloor: outcome.seqFloor, pruned: outcome.pruned });
  }

  if (route === "/checkpoint-part" && request.method === "POST") {
    const offset = intParam(url, "offset");
    if (offset === null) return json({ error: "bad_offset" }, 400);
    const body = await readRawBody(request, MAX_CHECKPOINT_PART_BYTES);
    if (body === null) return json({ error: "too_large" }, 413);
    if (body.length === 0) return json({ error: "empty" }, 400);
    if (offset === 0) deleteBlob(db, chatId, STAGED_CHECKPOINT_BLOB);
    const staged = blobSize(db, chatId, STAGED_CHECKPOINT_BLOB) ?? 0;
    if (offset !== staged) return json({ error: "offset", staged }, 409);
    if (staged + body.length > MAX_STAGED_CHECKPOINT_BYTES) {
      return json({ error: "too_large" }, 413);
    }
    const size = appendBlob(db, chatId, STAGED_CHECKPOINT_BLOB, body, ctx.now());
    return json({ ok: true, staged: size });
  }

  if (route === "/checkpoint" && request.method === "GET") {
    const size = blobSize(db, chatId, CHECKPOINT_BLOB);
    const bytes = size === undefined ? undefined : getBlob(db, chatId, CHECKPOINT_BLOB);
    if (size === undefined || bytes === undefined) return json({ error: "not_found" }, 404);
    const range = rangeStart(request.headers["range"]);
    if (range !== null && range >= size) {
      return {
        status: 416,
        headers: { "content-range": `bytes */${size}` },
      };
    }
    const headers: Record<string, string> = {
      "content-type": "application/octet-stream",
      "content-length": String(size - (range ?? 0)),
      "accept-ranges": "bytes",
      "x-chat2-checkpoint-seq": String(roomRow(db, chatId)?.checkpoint_seq ?? 0),
    };
    if (range !== null) headers["content-range"] = `bytes ${range}-${size - 1}/${size}`;
    return { status: range === null ? 200 : 206, headers, body: bytes.subarray(range ?? 0) };
  }

  if (route === "/heal" && request.method === "POST") {
    // The relay layer is off: a heal claim has nothing to answer. The client
    // reads 404 as "unsupported" and sends the checkpoint.
    return json({ error: "not_found" }, 404);
  }

  if (route === "/rows" && request.method === "GET") {
    const after = intParam(url, "after") ?? 0;
    const deviceParam = url.searchParams.get("device") ?? "";
    const exclude =
      url.searchParams.get("excludeOwn") === "1" && deviceParam !== "" ? deviceParam : undefined;
    const frames: Buffer[] = [
      encodeFrame(
        FRAME.state,
        logStats(db, chatId) as unknown as Record<string, unknown>,
        getBlob(db, chatId, FRONTIER_BLOB) ?? Buffer.alloc(0),
      ),
    ];
    let bodyBytes = 0;
    let truncated = false;
    for (const row of rowsAfter(db, chatId, after, exclude)) {
      const frame = encodeFrame(
        FRAME.row,
        { seq: row.seq, device: row.device, batchId: row.batchId },
        row.bytes,
      );
      bodyBytes += 4 + frame.length;
      if (bodyBytes > ROWS_BODY_CAP) {
        truncated = true;
        break;
      }
      frames.push(frame);
    }
    if (!truncated) frames.push(encodeFrame(FRAME.rowsDone, { headSeq: headSeq(db, chatId) }));
    const total = frames.reduce((n, frame) => n + 4 + frame.length, 0);
    const body = Buffer.alloc(total);
    let at = 0;
    for (const frame of frames) {
      body.writeUInt32LE(frame.length, at);
      frame.copy(body, at + 4);
      at += 4 + frame.length;
    }
    return { status: 200, headers: { "content-type": "application/octet-stream" }, body };
  }

  if (route === "/rows" && request.method === "POST") {
    const batchId = url.searchParams.get("batchId") ?? "";
    if (batchId === "" || batchId.length > 128) return json({ error: "bad_push" }, 400);
    const lengthHeader = Number(request.headers["content-length"] ?? "0");
    if (Number.isFinite(lengthHeader) && lengthHeader > MAX_ROW_BYTES + 4096) {
      return json({ error: "too_large" }, 413);
    }
    const body = await readRawBody(request, MAX_ROW_BYTES + 4096);
    if (body === null) return json({ error: "too_large" }, 413);
    if (!hub.admitQuota(chatId, device, body.length)) return json({ error: "quota" }, 429);
    const outcome = appendRow(db, chatId, device, batchId, body, ctx.now());
    if (!outcome.ok) {
      return json({ error: outcome.error }, outcome.error === "too_large" ? 413 : 400);
    }
    if (!outcome.dup) {
      hub.broadcastRow(chatId, { seq: outcome.seq, device, batchId, bytes: body });
    }
    return json({ batchId, seq: outcome.seq, dup: outcome.dup });
  }

  if (route === "/tail" || route === "/diff") {
    const name = route === "/tail" ? "sidecar-tail" : "sidecar-diff";
    if (request.method === "PUT") {
      const body = await readRawBody(request, MAX_SIDECAR_BYTES);
      if (body === null) return json({ error: "too_large" }, 413);
      putBlob(db, chatId, name, body, (request.headers["content-type"] as string) ?? "application/json", ctx.now());
      return json({ ok: true, bytes: body.length });
    }
    if (request.method === "GET") {
      const bytes = getBlob(db, chatId, name);
      if (bytes === undefined) return json({ error: "not_found" }, 404);
      return {
        status: 200,
        headers: {
          "content-type": blobType(db, chatId, name) ?? "application/json",
          "content-length": String(bytes.length),
        },
        body: bytes,
      };
    }
    return json({ error: "method not allowed" }, 405);
  }

  if (route === "/stats" && request.method === "GET") {
    return json({
      ...logStats(db, chatId),
      connectedSockets: hub.connections(chatId),
      presence: hub.presenceOf(chatId),
    });
  }

  if (route === "/reset" && request.method === "POST") {
    // Operator wipe. Recovery is host-driven: the host detects `headSeq <
    // cursor` on its next hello and re-seeds via checkpoint.
    hub.reset(chatId);
    return json({ ok: true });
  }

  return json({ error: "not found" }, 404);
}
