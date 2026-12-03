// The registry room, ported from the Workers edge (edge/src/registry-room.ts)
// onto SQLite + in-process sockets, with the pairing identity model:
//
// - the room is scoped by `group_id`, not `org_id`;
// - the caller is authenticated by its device relay JWT and must be a live
//   member of that group (see server.ts);
// - the wire protocol is unchanged (`hello` / `state` / `push` / `ack` /
//   `rows` / `presence` / `probe` / `error`), so a client only changes the
//   identity fields it sends.

import type { DatabaseSync } from "node:sqlite";
import { applyOp, validateOp, type Op, type Row } from "./registry-core.ts";
import type { WebSocket } from "./ws.ts";

/** One push carries a transactionally-applied batch of ops. */
export const MAX_BATCH_OPS = 1000;

export interface SocketState {
  ready: boolean;
  device: string;
}

export type BatchOutcome =
  | { ok: false; code: string; message: string }
  | { ok: true; batch: string; seq: number; applied: number };

/** Storage for one group's registry rows. */
export class RegistryStore {
  readonly groupId: string;
  private readonly db: DatabaseSync;

  constructor(db: DatabaseSync, groupId: string) {
    this.db = db;
    this.groupId = groupId;
  }

  seq(): number {
    const row = this.db
      .prepare("SELECT seq FROM registry_meta WHERE group_id = ?")
      .get(this.groupId) as { seq: number } | undefined;
    return row?.seq ?? 0;
  }

  /** Tombstone GC horizon — this port never purges, so it is always 0. */
  gcFloor(): number {
    return 0;
  }

  rowsSince(cursor: number): Row[] {
    const rows = this.db
      .prepare(
        `SELECT kind, id, seq, deleted, del_hlc, fields, clocks
           FROM registry_row
          WHERE group_id = ? AND seq > ?
          ORDER BY seq ASC, kind ASC, id ASC`,
      )
      .all(this.groupId, cursor) as {
      kind: string;
      id: string;
      seq: number;
      deleted: number;
      del_hlc: string | null;
      fields: string;
      clocks: string;
    }[];
    return rows.map((row) => ({
      kind: row.kind,
      id: row.id,
      seq: row.seq,
      deleted: row.deleted !== 0,
      ...(row.del_hlc === null ? {} : { delHlc: row.del_hlc }),
      fields: JSON.parse(row.fields) as Row["fields"],
      clocks: JSON.parse(row.clocks) as Row["clocks"],
    }));
  }

  loadRow(kind: string, id: string): Row | undefined {
    const row = this.db
      .prepare(
        `SELECT kind, id, seq, deleted, del_hlc, fields, clocks
           FROM registry_row
          WHERE group_id = ? AND kind = ? AND id = ?`,
      )
      .get(this.groupId, kind, id) as
      | {
          kind: string;
          id: string;
          seq: number;
          deleted: number;
          del_hlc: string | null;
          fields: string;
          clocks: string;
        }
      | undefined;
    if (row === undefined) return undefined;
    return {
      kind: row.kind,
      id: row.id,
      seq: row.seq,
      deleted: row.deleted !== 0,
      ...(row.del_hlc === null ? {} : { delHlc: row.del_hlc }),
      fields: JSON.parse(row.fields) as Row["fields"],
      clocks: JSON.parse(row.clocks) as Row["clocks"],
    };
  }

  saveRow(row: Row): void {
    this.db
      .prepare(
        `INSERT INTO registry_row
           (group_id, kind, id, seq, deleted, del_hlc, fields, clocks)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(group_id, kind, id) DO UPDATE SET
           seq = excluded.seq,
           deleted = excluded.deleted,
           del_hlc = excluded.del_hlc,
           fields = excluded.fields,
           clocks = excluded.clocks`,
      )
      .run(
        this.groupId,
        row.kind,
        row.id,
        row.seq,
        row.deleted ? 1 : 0,
        row.delHlc ?? null,
        JSON.stringify(row.fields),
        JSON.stringify(row.clocks),
      );
  }

  setSeq(seq: number): void {
    this.db
      .prepare(
        `INSERT INTO registry_meta (group_id, seq) VALUES (?, ?)
         ON CONFLICT(group_id) DO UPDATE SET seq = excluded.seq`,
      )
      .run(this.groupId, seq);
  }

  /**
   * Validate and atomically apply one op batch. The `.mmap` free store is
   * SQLite's transaction; a mid-batch failure rolls the whole batch back.
   */
  applyPushBatch(frame: Record<string, unknown>): BatchOutcome {
    const batch = typeof frame.batch === "string" ? frame.batch : "";
    if (batch === "" || !Array.isArray(frame.ops)) {
      return { ok: false, code: "bad_push", message: "malformed push" };
    }
    const ops = frame.ops as Op[];
    if (ops.length === 0 || ops.length > MAX_BATCH_OPS) {
      return { ok: false, code: "bad_push", message: `batch of ${ops.length} ops` };
    }
    for (const op of ops) {
      const invalid = validateOp(op);
      if (invalid !== null) {
        return { ok: false, code: "invalid_op", message: `${op.kind}/${op.id}: ${invalid}` };
      }
    }

    const nextSeq = this.seq() + 1;
    const touched = new Map<string, Row>();
    let applied = 0;
    this.db.exec("BEGIN IMMEDIATE");
    try {
      for (const op of ops) {
        const key = `${op.kind} ${op.id}`;
        const before = touched.get(key) ?? this.loadRow(op.kind, op.id);
        const { row, changed } = applyOp(before, op);
        if (!changed || row === undefined) continue;
        applied += 1;
        row.seq = nextSeq;
        touched.set(key, row);
        this.saveRow(row);
      }
      if (applied > 0) this.setSeq(nextSeq);
      this.db.exec("COMMIT");
    } catch (error) {
      this.db.exec("ROLLBACK");
      throw error;
    }

    const seq = applied > 0 ? nextSeq : this.seq();
    return { ok: true, batch, seq, applied };
  }
}

interface Attached {
  socket: WebSocket;
  state: SocketState;
}

/** All live connections for every group, plus per-group presence. */
export class RegistryHub {
  private readonly db: DatabaseSync;
  private readonly sockets = new Map<string, Set<Attached>>();
  private readonly presence = new Map<string, Map<string, number>>();

  constructor(db: DatabaseSync) {
    this.db = db;
  }

  /** Number of live sockets in a group (tests and /health). */
  connections(groupId: string): number {
    return this.sockets.get(groupId)?.size ?? 0;
  }

  attach(groupId: string, socket: WebSocket): void {
    const set = this.sockets.get(groupId) ?? new Set<Attached>();
    set.add({ socket, state: { ready: false, device: socket.device } });
    this.sockets.set(groupId, set);
  }

  detach(groupId: string, socket: WebSocket): void {
    const set = this.sockets.get(groupId);
    if (set === undefined) return;
    for (const attached of set) if (attached.socket === socket) set.delete(attached);
    if (set.size === 0) this.sockets.delete(groupId);
    this.presence.get(groupId)?.delete(socket.device);
  }

  /** Merged rows from a batch applied over HTTP go to every ready socket. */
  broadcastRows(groupId: string, seq: number, rows: Row[]): void {
    if (rows.length === 0) return;
    this.broadcast(groupId, { t: "rows", seq, rows });
  }

  private broadcast(groupId: string, frame: unknown, except?: WebSocket): void {
    const set = this.sockets.get(groupId);
    if (set === undefined) return;
    const text = JSON.stringify(frame);
    for (const attached of set) {
      if (except !== undefined && attached.socket === except) continue;
      if (!attached.state.ready) continue;
      attached.socket.send(text);
    }
  }

  onMessage(groupId: string, socket: WebSocket, text: string): void {
    let frame: Record<string, unknown>;
    try {
      frame = JSON.parse(text) as Record<string, unknown>;
    } catch {
      socket.close(1002, "bad json");
      return;
    }
    const store = new RegistryStore(this.db, groupId);
    const attached = this.find(groupId, socket);
    if (attached === undefined) return;

    switch (frame.t) {
      case "hello": {
        attached.state.ready = true;
        const seq = store.seq();
        const gcFloor = store.gcFloor();
        const cursor =
          typeof frame.cursor === "number" && frame.cursor >= 0 ? frame.cursor : null;
        const full = cursor === null || cursor < gcFloor || cursor > seq;
        const rows = cursor === null ? store.rowsSince(0) : store.rowsSince(full ? 0 : cursor);
        socket.send(
          JSON.stringify({
            t: "state",
            seq,
            full,
            gcFloor,
            rows,
            presence: Object.fromEntries(this.presence.get(groupId) ?? new Map()),
          }),
        );
        return;
      }
      case "push": {
        if (!attached.state.ready) {
          socket.send(
            JSON.stringify({ t: "error", code: "bad_push", message: "hello first / malformed push" }),
          );
          return;
        }
        const outcome = store.applyPushBatch(frame);
        if (!outcome.ok) {
          socket.send(JSON.stringify({ t: "error", code: outcome.code, message: outcome.message }));
          return;
        }
        // The merged rows go out BEFORE the ack, so the sender's authoritative
        // state is current when the ack retires its optimistic pending batch.
        if (outcome.applied > 0) {
          const rows = store.rowsSince(outcome.seq - 1);
          this.broadcast(groupId, { t: "rows", seq: outcome.seq, rows });
        }
        socket.send(
          JSON.stringify({ t: "ack", batch: outcome.batch, seq: outcome.seq, applied: outcome.applied }),
        );
        return;
      }
      case "presence": {
        if (!attached.state.ready) return;
        const at = typeof frame.at === "number" ? frame.at : Date.now();
        const group = this.presence.get(groupId) ?? new Map<string, number>();
        group.set(socket.device, at);
        this.presence.set(groupId, group);
        this.broadcast(groupId, { t: "presence", device: socket.device, at }, socket);
        return;
      }
      case "probe":
        socket.send(JSON.stringify({ t: "probe-ok", seq: store.seq() }));
        return;
      default:
        socket.send(
          JSON.stringify({
            t: "error",
            code: "bad_frame",
            message: `unknown frame: ${String(frame.t)}`,
          }),
        );
    }
  }

  private find(groupId: string, socket: WebSocket): Attached | undefined {
    for (const attached of this.sockets.get(groupId) ?? []) {
      if (attached.socket === socket) return attached;
    }
    return undefined;
  }
}
