// chat2 log storage, ported from the Workers edge (edge/src/chat-log.ts) onto
// node:sqlite. The room is an append-only log of opaque Loro update blobs plus
// one client-written checkpoint blob. No wasm, no replay, no materialization:
// cold start is a table read.
//
// Rows carry bytes only the clients parse; the relay never looks inside them.

import type { DatabaseSync } from "node:sqlite";

/** Per-row byte cap, rejected at the frame header. Post-strip updates are
 * KB-scale; a full checkpoint travels over HTTP, never as a row. */
export const MAX_ROW_BYTES = 1024 * 1024;

/** Blob-store names for the checkpoint payload, its frontier, and the staged
 * (`/checkpoint-part`) upload. */
export const CHECKPOINT_BLOB = "checkpoint";
export const FRONTIER_BLOB = "checkpoint-frontier";
export const STAGED_CHECKPOINT_BLOB = "checkpoint-upload";

/** How far back a push looks for its own batch id. An older replay is what a
 * replay after a checkpoint prune already is: a new row whose re-import is a
 * Loro no-op. */
export const DEDUPE_WINDOW = 4096;

export interface ChatRoomRow {
  chat_id: string;
  group_id: string;
  claimed_by: string;
  head_seq: number;
  seq_floor: number;
  checkpoint_seq: number;
  checkpoint_size: number;
  checkpoint_at: number;
  created_at: number;
}

export interface LogRow {
  seq: number;
  device: string;
  batchId: string;
  bytes: Buffer;
}

export function roomRow(db: DatabaseSync, chatId: string): ChatRoomRow | undefined {
  return db.prepare("SELECT * FROM chat_room WHERE chat_id = ?").get(chatId) as
    | ChatRoomRow
    | undefined;
}

/** The log's head comes from what the log holds, so it can never disagree with
 * the rows: the highest row, or the floor when a checkpoint pruned them all.
 * `head_seq` is a lagging copy kept for readers that want one table read. */
export function headSeq(db: DatabaseSync, chatId: string): number {
  const top = db.prepare("SELECT MAX(seq) AS top FROM chat_row WHERE chat_id = ?").get(chatId) as
    | { top: number | null }
    | undefined;
  const room = roomRow(db, chatId);
  return Math.max(top?.top ?? 0, room?.seq_floor ?? 0, room?.head_seq ?? 0);
}

/** Rows with `seq <= seq_floor` are gone — covered by the checkpoint. */
export function seqFloor(db: DatabaseSync, chatId: string): number {
  return roomRow(db, chatId)?.seq_floor ?? 0;
}

export type AppendOutcome =
  | { ok: true; seq: number; dup: boolean }
  | { ok: false; error: "too_large" | "empty" };

/** Append one update row. The batch id dedupes reconnect re-pushes: a replay
 * acks the ORIGINAL seq and appends nothing. */
export function appendRow(
  db: DatabaseSync,
  chatId: string,
  device: string,
  batchId: string,
  bytes: Buffer,
  receivedAt: number,
): AppendOutcome {
  if (bytes.length === 0) return { ok: false, error: "empty" };
  if (bytes.length > MAX_ROW_BYTES) return { ok: false, error: "too_large" };
  const head = headSeq(db, chatId);
  const existing = db
    .prepare("SELECT seq FROM chat_row WHERE chat_id = ? AND seq > ? AND batch_id = ?")
    .get(chatId, head - DEDUPE_WINDOW, batchId) as { seq: number } | undefined;
  if (existing !== undefined) {
    return { ok: true, seq: existing.seq, dup: true };
  }
  const seq = head + 1;
  const insert = db
    .prepare(
      "INSERT OR IGNORE INTO chat_row (chat_id, seq, batch_id, device_id, body, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .run(chatId, seq, batchId, device, bytes, receivedAt);
  if (Number(insert.changes) === 0) {
    const original = db
      .prepare("SELECT seq FROM chat_row WHERE chat_id = ? AND batch_id = ?")
      .get(chatId, batchId) as { seq: number } | undefined;
    return { ok: true, seq: original?.seq ?? seq, dup: true };
  }
  db.prepare(
    "UPDATE chat_room SET head_seq = ? WHERE chat_id = ? AND head_seq < ?",
  ).run(seq, chatId, seq);
  return { ok: true, seq, dup: false };
}

/** Rows `seq > after`, in order, optionally excluding one device's own writes
 * (the reconnect-after-offline-work path never re-downloads itself). */
export function rowsAfter(
  db: DatabaseSync,
  chatId: string,
  after: number,
  excludeDevice?: string,
): LogRow[] {
  const rows = (
    excludeDevice
      ? db
          .prepare(
            "SELECT seq, device_id, batch_id, body FROM chat_row WHERE chat_id = ? AND seq > ? AND device_id != ? ORDER BY seq",
          )
          .all(chatId, after, excludeDevice)
      : db
          .prepare(
            "SELECT seq, device_id, batch_id, body FROM chat_row WHERE chat_id = ? AND seq > ? ORDER BY seq",
          )
          .all(chatId, after)
  ) as { seq: number; device_id: string; batch_id: string; body: Uint8Array }[];
  return rows.map((row) => ({
    seq: row.seq,
    device: row.device_id,
    batchId: row.batch_id,
    bytes: Buffer.from(row.body),
  }));
}

export type CheckpointOutcome =
  | { ok: true; seqFloor: number; pruned: number }
  | { ok: false; error: "floor_regression" | "ahead_of_head" | "empty" | "incomplete" };

/** Commit a client-built checkpoint covering rows `seq <= seqCovered`.
 * Floor-monotonic: a checkpoint may only move the floor forward, and may not
 * claim to cover rows that don't exist yet. Within those bounds the relay
 * trusts the payload blindly — the clients own its semantics. Rows covered are
 * deleted in the same transaction, so a crash never leaves floor and rows
 * disagreeing. */
export function commitCheckpoint(
  db: DatabaseSync,
  chatId: string,
  seqCovered: number,
  frontier: Buffer,
  bytes: Buffer,
  committedAt: number,
): CheckpointOutcome {
  if (bytes.length === 0) return { ok: false, error: "empty" };
  if (seqCovered < seqFloor(db, chatId)) return { ok: false, error: "floor_regression" };
  if (seqCovered > headSeq(db, chatId)) return { ok: false, error: "ahead_of_head" };
  db.exec("BEGIN IMMEDIATE");
  try {
    putBlob(db, chatId, CHECKPOINT_BLOB, bytes, null, committedAt);
    const outcome = landCheckpoint(db, chatId, seqCovered, frontier, bytes.length, committedAt);
    db.exec("COMMIT");
    return outcome;
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

/** `commitCheckpoint` for one sent in parts: the staged blob becomes the
 * checkpoint as it is, once it is the `size` it was said to be. */
export function commitStagedCheckpoint(
  db: DatabaseSync,
  chatId: string,
  seqCovered: number,
  frontier: Buffer,
  size: number,
  committedAt: number,
): CheckpointOutcome {
  const staged = blobSize(db, chatId, STAGED_CHECKPOINT_BLOB) ?? 0;
  if (size <= 0 || staged === 0) return { ok: false, error: "empty" };
  if (staged !== size) return { ok: false, error: "incomplete" };
  if (seqCovered < seqFloor(db, chatId)) return { ok: false, error: "floor_regression" };
  if (seqCovered > headSeq(db, chatId)) return { ok: false, error: "ahead_of_head" };
  db.exec("BEGIN IMMEDIATE");
  try {
    renameBlob(db, chatId, STAGED_CHECKPOINT_BLOB, CHECKPOINT_BLOB, committedAt);
    const outcome = landCheckpoint(db, chatId, seqCovered, frontier, size, committedAt);
    db.exec("COMMIT");
    return outcome;
  } catch (error) {
    db.exec("ROLLBACK");
    throw error;
  }
}

function landCheckpoint(
  db: DatabaseSync,
  chatId: string,
  seqCovered: number,
  frontier: Buffer,
  size: number,
  committedAt: number,
): CheckpointOutcome {
  putBlob(db, chatId, FRONTIER_BLOB, frontier, null, committedAt);
  const before = rowCount(db, chatId);
  db.prepare("DELETE FROM chat_row WHERE chat_id = ? AND seq <= ?").run(chatId, seqCovered);
  const pruned = before - rowCount(db, chatId);
  db.prepare(
    `UPDATE chat_room SET
       seq_floor = ?, checkpoint_seq = ?, checkpoint_size = ?, checkpoint_at = ?,
       head_seq = MAX(head_seq, ?)
     WHERE chat_id = ?`,
  ).run(seqCovered, seqCovered, size, committedAt, seqCovered, chatId);
  return { ok: true, seqFloor: seqCovered, pruned };
}

function rowCount(db: DatabaseSync, chatId: string): number {
  const row = db.prepare("SELECT COUNT(*) AS n FROM chat_row WHERE chat_id = ?").get(chatId) as
    | { n: number }
    | undefined;
  return row?.n ?? 0;
}

export interface LogStats {
  headSeq: number;
  seqFloor: number;
  rowCount: number;
  rowBytes: number;
  checkpointSeq: number;
  checkpointSize: number;
  checkpointAt: number;
}

/** The hello/stats surface — also what the host's checkpoint policy reads
 * (`rowBytes > 512KB || rowCount > 200` → post a checkpoint). */
export function logStats(db: DatabaseSync, chatId: string): LogStats {
  const agg = db
    .prepare(
      "SELECT COUNT(*) AS n, COALESCE(SUM(LENGTH(body)), 0) AS b FROM chat_row WHERE chat_id = ?",
    )
    .get(chatId) as { n: number; b: number } | undefined;
  const room = roomRow(db, chatId);
  return {
    headSeq: headSeq(db, chatId),
    seqFloor: room?.seq_floor ?? 0,
    rowCount: agg?.n ?? 0,
    rowBytes: agg?.b ?? 0,
    checkpointSeq: room?.checkpoint_seq ?? 0,
    checkpointSize: room?.checkpoint_size ?? 0,
    checkpointAt: room?.checkpoint_at ?? 0,
  };
}

// ── blobs: checkpoint, frontier, staged upload, /tail and /diff sidecars ──

export function getBlob(db: DatabaseSync, chatId: string, name: string): Buffer | undefined {
  const row = db
    .prepare("SELECT bytes FROM chat_blob WHERE chat_id = ? AND name = ?")
    .get(chatId, name) as { bytes: Uint8Array } | undefined;
  return row === undefined ? undefined : Buffer.from(row.bytes);
}

export function blobType(db: DatabaseSync, chatId: string, name: string): string | undefined {
  const row = db
    .prepare("SELECT type FROM chat_blob WHERE chat_id = ? AND name = ?")
    .get(chatId, name) as { type: string | null } | undefined;
  return row?.type ?? undefined;
}

export function blobSize(db: DatabaseSync, chatId: string, name: string): number | undefined {
  const row = db
    .prepare("SELECT LENGTH(bytes) AS n FROM chat_blob WHERE chat_id = ? AND name = ?")
    .get(chatId, name) as { n: number } | undefined;
  return row === undefined ? undefined : row.n;
}

export function putBlob(
  db: DatabaseSync,
  chatId: string,
  name: string,
  bytes: Buffer,
  type: string | null,
  updatedAt: number,
): void {
  db.prepare(
    `INSERT INTO chat_blob (chat_id, name, bytes, type, updated_at) VALUES (?, ?, ?, ?, ?)
     ON CONFLICT(chat_id, name) DO UPDATE SET
       bytes = excluded.bytes, type = excluded.type, updated_at = excluded.updated_at`,
  ).run(chatId, name, bytes, type, updatedAt);
}

export function deleteBlob(db: DatabaseSync, chatId: string, name: string): void {
  db.prepare("DELETE FROM chat_blob WHERE chat_id = ? AND name = ?").run(chatId, name);
}

/** Append to a blob (the staged checkpoint's parts); returns the new size. */
export function appendBlob(
  db: DatabaseSync,
  chatId: string,
  name: string,
  bytes: Buffer,
  updatedAt: number,
): number {
  const existing = getBlob(db, chatId, name) ?? Buffer.alloc(0);
  const merged = Buffer.concat([existing, bytes]);
  putBlob(db, chatId, name, merged, null, updatedAt);
  return merged.length;
}

export function renameBlob(
  db: DatabaseSync,
  chatId: string,
  from: string,
  to: string,
  updatedAt: number,
): void {
  const fromRow = db
    .prepare("SELECT bytes, type FROM chat_blob WHERE chat_id = ? AND name = ?")
    .get(chatId, from) as { bytes: Uint8Array; type: string | null } | undefined;
  if (fromRow === undefined) return;
  putBlob(db, chatId, to, Buffer.from(fromRow.bytes), fromRow.type, updatedAt);
  deleteBlob(db, chatId, from);
}
