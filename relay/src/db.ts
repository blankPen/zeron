// Relay persistence: one SQLite database, no private key material ever.
//
// See docs/plans/2026-12-02-device-pairing.md ("Data model"). Columns that hold
// public keys store lowercase hex so the wire format and the database agree and
// nothing depends on driver blob quirks.

import { DatabaseSync } from "node:sqlite";

export const SCHEMA_VERSION = 1;

export function openDatabase(path = ":memory:"): DatabaseSync {
  const db = new DatabaseSync(path);
  db.exec("PRAGMA journal_mode = WAL");
  db.exec("PRAGMA foreign_keys = ON");
  db.exec(`
    CREATE TABLE IF NOT EXISTS meta (
      key   TEXT PRIMARY KEY,
      value TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS device (
      id         TEXT PRIMARY KEY,          -- hex fingerprint of sign_pub
      sign_pub   TEXT NOT NULL,
      kex_pub    TEXT NOT NULL,
      name       TEXT,
      created_at INTEGER NOT NULL,
      last_seen  INTEGER
    );

    -- "group" is reserved in SQL; the table is grp.
    CREATE TABLE IF NOT EXISTS grp (
      id         TEXT PRIMARY KEY,
      created_at INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS member (
      group_id   TEXT NOT NULL REFERENCES grp(id) ON DELETE CASCADE,
      device_id  TEXT NOT NULL REFERENCES device(id),
      joined_at  INTEGER NOT NULL,
      revoked_at INTEGER,
      PRIMARY KEY (group_id, device_id)
    );
    CREATE INDEX IF NOT EXISTS member_device ON member(device_id);

    CREATE TABLE IF NOT EXISTS claim (
      code_id     TEXT PRIMARY KEY,
      code_blob   TEXT NOT NULL,
      device_id   TEXT NOT NULL,            -- the code owner (introducer)
      expires_at  INTEGER NOT NULL,
      consumed_at INTEGER
    );

    CREATE TABLE IF NOT EXISTS pending (
      claim_id   TEXT PRIMARY KEY REFERENCES claim(code_id) ON DELETE CASCADE,
      device_id  TEXT NOT NULL,             -- the addressee (code owner)
      payload    TEXT NOT NULL,             -- opaque claim body from the joiner
      created_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS pending_device ON pending(device_id);

    -- Group keys in transit: one member wraps a key to another's X25519 key
    -- and the relay hands the ciphertext over. Opaque here, consumed once.
    CREATE TABLE IF NOT EXISTS key_delivery (
      id          TEXT PRIMARY KEY,
      device_id   TEXT NOT NULL,            -- the addressee
      group_id    TEXT NOT NULL,
      wrapped_key TEXT NOT NULL,            -- JSON, opaque to the relay
      created_at  INTEGER NOT NULL,
      consumed_at INTEGER
    );
    CREATE INDEX IF NOT EXISTS key_delivery_device ON key_delivery(device_id, consumed_at);

    -- Registry rows: current state only, one bag of fields per (kind, id),
    -- each field carrying the HLC of its last write (docs/registry-sync.md).
    CREATE TABLE IF NOT EXISTS registry_meta (
      group_id TEXT PRIMARY KEY,
      seq      INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS registry_row (
      group_id  TEXT NOT NULL,
      kind      TEXT NOT NULL,
      id        TEXT NOT NULL,
      seq       INTEGER NOT NULL,
      deleted   INTEGER NOT NULL,
      del_hlc   TEXT,
      fields    TEXT NOT NULL,
      clocks    TEXT NOT NULL,
      PRIMARY KEY (group_id, kind, id)
    );
    CREATE INDEX IF NOT EXISTS registry_row_seq ON registry_row(group_id, seq);

    -- Server-side conversation of a chat2 room (opaque, end-to-end encrypted
    -- by the clients); the relay only orders and stores it.
    CREATE TABLE IF NOT EXISTS chat_row (
      chat_id   TEXT NOT NULL,
      seq       INTEGER NOT NULL,
      batch_id  TEXT,
      device_id TEXT NOT NULL,
      body      BLOB NOT NULL,
      created_at INTEGER NOT NULL,
      PRIMARY KEY (chat_id, seq)
    );

    -- Which group a chat belongs to (the first paired device to touch it
    -- claims it), plus its log's floor and checkpoint pointers.
    CREATE TABLE IF NOT EXISTS chat_room (
      chat_id         TEXT PRIMARY KEY,
      group_id        TEXT NOT NULL,
      claimed_by      TEXT NOT NULL,
      head_seq        INTEGER NOT NULL DEFAULT 0,
      seq_floor       INTEGER NOT NULL DEFAULT 0,
      checkpoint_seq  INTEGER NOT NULL DEFAULT 0,
      checkpoint_size INTEGER NOT NULL DEFAULT 0,
      checkpoint_at   INTEGER NOT NULL DEFAULT 0,
      created_at      INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS chat_row_batch ON chat_row(chat_id, batch_id);

    -- Chat blobs: the client-built checkpoint, its frontier, the staged
    -- checkpoint upload, and the host-published /tail and /diff sidecars.
    CREATE TABLE IF NOT EXISTS chat_blob (
      chat_id    TEXT NOT NULL,
      name       TEXT NOT NULL,
      bytes      BLOB NOT NULL,
      type       TEXT,
      updated_at INTEGER NOT NULL,
      PRIMARY KEY (chat_id, name)
    );

    -- Device-room sidecars: host-published JSON slots (repos/branches
    -- snapshots), last write wins.
    CREATE TABLE IF NOT EXISTS sidecar (
      device_id  TEXT NOT NULL,
      name       TEXT NOT NULL,
      value      TEXT NOT NULL,
      updated_at INTEGER NOT NULL,
      PRIMARY KEY (device_id, name)
    );

    -- Durable command nudges: one row per chat whose doc has pending work.
    -- The host replays them on join; a nudgeAck host retires its own copies.
    CREATE TABLE IF NOT EXISTS nudge (
      device_id TEXT NOT NULL,
      chat_id   TEXT NOT NULL,
      token     TEXT NOT NULL,
      queued_at INTEGER NOT NULL,
      PRIMARY KEY (device_id, chat_id)
    );

    -- Wildcard receipt: a nudge was dropped at the cap, so every chat needs a
    -- sweep on the host's next join. One row per device.
    CREATE TABLE IF NOT EXISTS nudge_reconcile (
      device_id TEXT PRIMARY KEY,
      token     TEXT NOT NULL
    );
  `);
  db.prepare("INSERT OR IGNORE INTO meta(key, value) VALUES ('schema', ?)").run(String(SCHEMA_VERSION));
  return db;
}

export interface DeviceRow {
  id: string;
  sign_pub: string;
  kex_pub: string;
  name: string | null;
  created_at: number;
  last_seen: number | null;
}

export interface ClaimRow {
  code_id: string;
  code_blob: string;
  device_id: string;
  expires_at: number;
  consumed_at: number | null;
}

export interface PendingRow {
  claim_id: string;
  device_id: string;
  payload: string;
  created_at: number;
}

/** Insert a device on first sight; refresh its keys and presence after. */
export function upsertDevice(
  db: DatabaseSync,
  device: { id: string; signPub: string; kexPub: string; name?: string | null },
  now: number,
): void {
  db.prepare(
    `INSERT INTO device (id, sign_pub, kex_pub, name, created_at, last_seen)
     VALUES (?, ?, ?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       sign_pub = excluded.sign_pub,
       kex_pub = excluded.kex_pub,
       name = COALESCE(excluded.name, device.name),
       last_seen = excluded.last_seen`,
  ).run(device.id, device.signPub, device.kexPub, device.name ?? null, now, now);
}

export function deviceSignPub(db: DatabaseSync, deviceId: string): string | undefined {
  const row = db.prepare("SELECT sign_pub FROM device WHERE id = ?").get(deviceId) as
    | { sign_pub: string }
    | undefined;
  return row?.sign_pub;
}

export function deviceRow(db: DatabaseSync, deviceId: string): DeviceRow | undefined {
  return db.prepare("SELECT * FROM device WHERE id = ?").get(deviceId) as DeviceRow | undefined;
}

export function touchDevice(db: DatabaseSync, deviceId: string, now: number): void {
  db.prepare("UPDATE device SET last_seen = ? WHERE id = ?").run(now, deviceId);
}

/** Group ids the device is still a member of. */
export function groupsOf(db: DatabaseSync, deviceId: string): string[] {
  const rows = db
    .prepare("SELECT group_id FROM member WHERE device_id = ? AND revoked_at IS NULL")
    .all(deviceId) as { group_id: string }[];
  return rows.map((row) => row.group_id);
}

/** Whether `deviceId` may read or write this group's rooms. */
export function isMember(db: DatabaseSync, groupId: string, deviceId: string): boolean {
  if (!/^[0-9a-f]{32}$/.test(groupId)) return false;
  const row = db
    .prepare("SELECT 1 AS ok FROM member WHERE group_id = ? AND device_id = ? AND revoked_at IS NULL")
    .get(groupId, deviceId) as { ok: number } | undefined;
  return row !== undefined;
}

/**
 * The first group both devices are live members of — the relay's only
 * authorization for one device reaching another's room.
 */
export function sharedGroup(
  db: DatabaseSync,
  a: string,
  b: string,
): string | undefined {
  const row = db
    .prepare(
      `SELECT a.group_id AS group_id
         FROM member a JOIN member b ON a.group_id = b.group_id
        WHERE a.device_id = ? AND b.device_id = ?
          AND a.revoked_at IS NULL AND b.revoked_at IS NULL
        ORDER BY a.group_id ASC
        LIMIT 1`,
    )
    .get(a, b) as { group_id: string } | undefined;
  return row?.group_id;
}

export function ensureGroup(db: DatabaseSync, groupId: string, now: number): void {
  db.prepare("INSERT OR IGNORE INTO grp (id, created_at) VALUES (?, ?)").run(groupId, now);
}

export function addMember(
  db: DatabaseSync,
  groupId: string,
  deviceId: string,
  now: number,
): void {
  db.prepare(
    `INSERT INTO member (group_id, device_id, joined_at, revoked_at)
     VALUES (?, ?, ?, NULL)
     ON CONFLICT(group_id, device_id) DO UPDATE SET revoked_at = NULL`,
  ).run(groupId, deviceId, now);
}

export interface MemberRow {
  device_id: string;
  kex_pub: string;
  name: string | null;
  joined_at: number;
  last_seen: number | null;
}

/** Live members of a group, owner first by join time. */
export function groupMembers(db: DatabaseSync, groupId: string): MemberRow[] {
  return db
    .prepare(
      `SELECT m.device_id AS device_id, d.kex_pub AS kex_pub, d.name AS name,
              m.joined_at AS joined_at, d.last_seen AS last_seen
         FROM member m JOIN device d ON d.id = m.device_id
        WHERE m.group_id = ? AND m.revoked_at IS NULL
        ORDER BY m.joined_at ASC, m.device_id ASC`,
    )
    .all(groupId) as unknown as MemberRow[];
}

/**
 * Star-membership merge: every non-revoked group of `devices` plus the
 * requested id collapse into one group. The survivor is the lexicographically
 * smallest id, so concurrent pairings agree without a coordinator.
 */
export function mergeGroups(
  db: DatabaseSync,
  devices: string[],
  requestedGroupId: string,
  now: number,
): string {
  const candidates = new Set<string>([requestedGroupId]);
  for (const device of devices) {
    for (const groupId of groupsOf(db, device)) candidates.add(groupId);
  }
  const survivor = [...candidates].sort()[0]!;

  ensureGroup(db, survivor, now);
  for (const groupId of candidates) {
    if (groupId === survivor) continue;
    db.prepare(
      `INSERT OR IGNORE INTO member (group_id, device_id, joined_at, revoked_at)
       SELECT ?, device_id, joined_at, revoked_at FROM member WHERE group_id = ?`,
    ).run(survivor, groupId);
    db.prepare("DELETE FROM member WHERE group_id = ?").run(groupId);
    db.prepare("DELETE FROM grp WHERE id = ?").run(groupId);
  }
  return survivor;
}

/** Remove a device from every group it shares with `byDeviceId`. */
export function revokeDevice(db: DatabaseSync, byDeviceId: string, deviceId: string, now: number): string[] {
  const shared = db
    .prepare(
      `SELECT a.group_id AS group_id
         FROM member a JOIN member b ON a.group_id = b.group_id
        WHERE a.device_id = ? AND b.device_id = ?
          AND a.revoked_at IS NULL AND b.revoked_at IS NULL`,
    )
    .all(byDeviceId, deviceId) as { group_id: string }[];
  const groupIds = shared.map((row) => row.group_id);
  for (const groupId of groupIds) {
    db.prepare("UPDATE member SET revoked_at = ? WHERE group_id = ? AND device_id = ?").run(
      now,
      groupId,
      deviceId,
    );
  }
  // Claims still waiting on the revoked device are dead.
  db.prepare("DELETE FROM pending WHERE device_id = ?").run(deviceId);
  return groupIds;
}
