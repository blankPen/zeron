// The `/pair/*` API (docs/plans/2026-12-02-device-pairing.md, "API").
//
// Handlers are plain functions over a request record so the protocol can be
// tested without sockets; server.ts only adapts node:http to them.

import type { DatabaseSync } from "node:sqlite";
import {
  PairingCodeError,
  codeId as pairingCodeId,
  decodePairingCode,
  fingerprint,
  fromHex,
  hex,
  verifyPairingCode,
} from "./pair-code.ts";
import {
  DeviceAuthError,
  bearerToken,
  verifyDeviceJwt,
} from "./device-auth.ts";
import {
  addMember,
  deviceRow,
  deviceSignPub,
  ensureGroup,
  groupMembers,
  groupsOf,
  isMember,
  mergeGroups,
  revokeDevice,
  touchDevice,
  upsertDevice,
} from "./db.ts";
import { randomUUID } from "node:crypto";

/** The relay's audience claim; clients sign `aud = "relay"`. */
export const RELAY_AUDIENCE = "relay";

export class HttpError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = "HttpError";
    this.status = status;
  }
}

export interface Request {
  method: string;
  path: string;
  headers: Record<string, string | undefined>;
  body: unknown;
  /** Peer address, when the adapter knows it — a second throttle dimension. */
  remote?: string;
}

export interface Response {
  status: number;
  body: unknown;
}

export interface PairContext {
  db: DatabaseSync;
  /** Seconds since the epoch; tests pin it. */
  now: () => number;
  /** Claims accepted per device inside the window. */
  claimRateLimit?: { max: number; windowSecs: number };
}

/** In-memory claim throttle (the relay is a single process by design). */
export class ClaimLimiter {
  private readonly hits = new Map<string, number[]>();
  private readonly max: number;
  private readonly windowSecs: number;

  constructor(max: number, windowSecs: number) {
    this.max = max;
    this.windowSecs = windowSecs;
  }

  /** Record a claim; throws when the bucket is over its budget. */
  check(bucket: string, now: number): void {
    if (this.hits.size > 10_000) {
      for (const [key, times] of this.hits) {
        if (times.every((at) => now - at >= this.windowSecs)) this.hits.delete(key);
      }
    }
    const recent = (this.hits.get(bucket) ?? []).filter((at) => now - at < this.windowSecs);
    if (recent.length >= this.max) {
      this.hits.set(bucket, recent);
      throw new HttpError(429, "too many pairing claims; try again shortly");
    }
    recent.push(now);
    this.hits.set(bucket, recent);
  }
}

const limiter = new WeakMap<DatabaseSync, ClaimLimiter>();

function limiterFor(ctx: PairContext): ClaimLimiter {
  let instance = limiter.get(ctx.db);
  if (instance === undefined) {
    const { max, windowSecs } = ctx.claimRateLimit ?? { max: 10, windowSecs: 60 };
    instance = new ClaimLimiter(max, windowSecs);
    limiter.set(ctx.db, instance);
  }
  return instance;
}

/** Reset the shared throttle (tests that reuse a database). */
export function resetClaimLimiter(db: DatabaseSync): void {
  limiter.delete(db);
}

function requireRecord(body: unknown): Record<string, unknown> {
  if (typeof body !== "object" || body === null || Array.isArray(body)) {
    throw new HttpError(400, "expected a JSON object body");
  }
  return body as Record<string, unknown>;
}

function requireString(body: Record<string, unknown>, key: string): string {
  const value = body[key];
  if (typeof value !== "string" || value.length === 0) {
    throw new HttpError(400, `${key} is required`);
  }
  return value;
}

function requireGroupId(body: Record<string, unknown>, key: string): string {
  const value = requireString(body, key);
  try {
    if (fromHex(value).length !== 16) throw new Error("length");
  } catch {
    throw new HttpError(400, `${key} must be 32 hex characters`);
  }
  return value.toLowerCase();
}

function requireDeviceKey(body: Record<string, unknown>, key: string): Buffer {
  const value = requireString(body, key);
  try {
    const bytes = fromHex(value);
    if (bytes.length !== 32) throw new Error("length");
    return bytes;
  } catch {
    throw new HttpError(400, `${key} must be 64 hex characters`);
  }
}

/** Resolve the caller from its relay JWT; 401 when anything is off. */
export function authenticate(ctx: PairContext, request: Request): string {
  const token = bearerToken(request.headers);
  if (token === null) {
    throw new HttpError(401, "missing bearer token");
  }
  try {
    return verifyDeviceJwt(
      token,
      (deviceId) => deviceSignPub(ctx.db, deviceId),
      RELAY_AUDIENCE,
      ctx.now(),
    );
  } catch (error) {
    if (error instanceof DeviceAuthError) {
      throw new HttpError(error.status, error.message);
    }
    throw error;
  }
}

interface ClaimPayload {
  deviceId: string;
  signPub: string;
  kexPub: string;
  name: string | null;
  wrappedKey: unknown;
  claimedAt: number;
}

function readPayload(pending: { payload: string }): ClaimPayload {
  return JSON.parse(pending.payload) as ClaimPayload;
}

/** `POST /pair/claim` — the joiner presents a code and its own keys. */
function claim(ctx: PairContext, request: Request): Response {
  const body = requireRecord(request.body);
  const codeText = requireString(body, "code");
  const claimerId = requireString(body, "device_id");
  const claimerSign = requireDeviceKey(body, "sign_pub");
  const claimerKex = requireDeviceKey(body, "kex_pub");
  const name = typeof body.name === "string" ? body.name : null;
  const wrappedKey = body.wrapped_key ?? body.wrappedKey ?? null;
  const now = ctx.now();

  let code;
  try {
    code = decodePairingCode(codeText);
    verifyPairingCode(code, now);
  } catch (error) {
    if (error instanceof PairingCodeError) {
      const status = error.kind === "expired" ? 410 : 400;
      throw new HttpError(status, error.message);
    }
    throw error;
  }

  // The caller must own the key it presents, or a relay could impersonate it.
  if (hex(fingerprint(claimerSign)) !== claimerId.toLowerCase()) {
    throw new HttpError(400, "device_id does not match sign_pub");
  }
  const ownerId = hex(code.deviceId);
  if (ownerId === claimerId.toLowerCase()) {
    throw new HttpError(409, "a device cannot pair with itself");
  }

  limiterFor(ctx).check(`device:${claimerId.toLowerCase()}`, now);
  // Device ids are free to mint, so the peer address is a second budget: one
  // host cannot spray codes by inventing identities.
  if (request.remote !== undefined) {
    limiterFor(ctx).check(`ip:${request.remote}`, now);
  }

  upsertDevice(
    ctx.db,
    { id: claimerId.toLowerCase(), signPub: hex(claimerSign), kexPub: hex(claimerKex), name },
    now,
  );
  upsertDevice(ctx.db, { id: ownerId, signPub: hex(code.signPub), kexPub: hex(code.kexPub) }, now);

  const id = pairingCodeId(code.raw);
  const existing = ctx.db
    .prepare("SELECT * FROM claim WHERE code_id = ?")
    .get(id) as
    | { code_id: string; expires_at: number; consumed_at: number | null }
    | undefined;

  if (existing !== undefined) {
    if (existing.consumed_at !== null) {
      throw new HttpError(409, "pairing code already used");
    }
    if (now >= existing.expires_at) {
      throw new HttpError(410, "pairing code expired");
    }
    const pending = ctx.db
      .prepare("SELECT * FROM pending WHERE claim_id = ?")
      .get(id) as { payload: string } | undefined;
    if (pending !== undefined) {
      const payload = readPayload(pending);
      if (payload.deviceId !== claimerId.toLowerCase()) {
        throw new HttpError(409, "pairing code already claimed");
      }
      return {
        status: 200,
        body: { claimId: id, expiresAt: existing.expires_at, status: "pending" },
      };
    }
  }

  const payload: ClaimPayload = {
    deviceId: claimerId.toLowerCase(),
    signPub: hex(claimerSign),
    kexPub: hex(claimerKex),
    name,
    wrappedKey,
    claimedAt: now,
  };
  ctx.db
    .prepare(
      `INSERT INTO claim (code_id, code_blob, device_id, expires_at, consumed_at)
       VALUES (?, ?, ?, ?, NULL)
       ON CONFLICT(code_id) DO UPDATE SET code_blob = excluded.code_blob`,
    )
    .run(id, codeText, ownerId, code.expiresAt);
  ctx.db
    .prepare(
      `INSERT INTO pending (claim_id, device_id, payload, created_at)
       VALUES (?, ?, ?, ?)
       ON CONFLICT(claim_id) DO UPDATE SET payload = excluded.payload, created_at = excluded.created_at`,
    )
    .run(id, ownerId, JSON.stringify(payload), now);

  return { status: 202, body: { claimId: id, expiresAt: code.expiresAt, status: "pending" } };
}

/** `GET /pair/pending` — claims waiting on this device's approval. */
function pending(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  touchDevice(ctx.db, deviceId, ctx.now());
  const now = ctx.now();
  const rows = ctx.db
    .prepare(
      `SELECT p.claim_id AS claim_id, p.payload AS payload, p.created_at AS created_at,
              c.code_blob AS code_blob, c.expires_at AS expires_at
         FROM pending p JOIN claim c ON c.code_id = p.claim_id
        WHERE p.device_id = ? AND c.consumed_at IS NULL AND c.expires_at > ?
        ORDER BY p.created_at ASC`,
    )
    .all(deviceId, now) as {
    claim_id: string;
    payload: string;
    created_at: number;
    code_blob: string;
    expires_at: number;
  }[];

  const claims = rows.map((row) => {
    const payload = readPayload(row);
    let groupId: string | null = null;
    try {
      groupId = hex(decodePairingCode(row.code_blob).groupId);
    } catch {
      groupId = null;
    }
    return {
      claimId: row.claim_id,
      deviceId: payload.deviceId,
      signPub: payload.signPub,
      kexPub: payload.kexPub,
      name: payload.name,
      wrappedKey: payload.wrappedKey,
      groupId,
      createdAt: row.created_at,
      expiresAt: row.expires_at,
    };
  });
  return { status: 200, body: { claims } };
}

function loadPendingFor(ctx: PairContext, claimId: string, deviceId: string) {
  const pendingRow = ctx.db
    .prepare("SELECT * FROM pending WHERE claim_id = ?")
    .get(claimId) as { claim_id: string; device_id: string; payload: string } | undefined;
  if (pendingRow === undefined || pendingRow.device_id !== deviceId) {
    throw new HttpError(404, "no such pending claim");
  }
  const claimRow = ctx.db
    .prepare("SELECT * FROM claim WHERE code_id = ?")
    .get(claimId) as
    | { code_id: string; expires_at: number; consumed_at: number | null }
    | undefined;
  if (claimRow === undefined) {
    throw new HttpError(404, "no such pairing claim");
  }
  if (claimRow.consumed_at !== null) {
    throw new HttpError(409, "pairing claim already resolved");
  }
  if (ctx.now() >= claimRow.expires_at) {
    throw new HttpError(410, "pairing claim expired");
  }
  return { pendingRow, claimRow };
}

/** `POST /pair/approve` — membership rows for both devices. */
function approve(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  const body = requireRecord(request.body);
  const claimId = requireString(body, "claim_id");
  const requestedGroupId = requireGroupId(body, "group_id");
  // The name this device goes by: the relay keeps it, so the group’s other
  // devices see it (a device that only ever approved would have none).
  const name = typeof body.name === "string" ? body.name : null;
  const now = ctx.now();

  const { pendingRow } = loadPendingFor(ctx, claimId, deviceId);
  const payload = readPayload(pendingRow);

  const survivor = mergeGroups(ctx.db, [deviceId, payload.deviceId], requestedGroupId, now);
  ensureGroup(ctx.db, survivor, now);
  addMember(ctx.db, survivor, deviceId, now);
  addMember(ctx.db, survivor, payload.deviceId, now);

  if (name !== null) {
    ctx.db.prepare("UPDATE device SET name = ? WHERE id = ?").run(name, deviceId);
  }

  ctx.db.prepare("UPDATE claim SET consumed_at = ? WHERE code_id = ?").run(now, claimId);
  ctx.db.prepare("DELETE FROM pending WHERE claim_id = ?").run(claimId);

  return {
    status: 200,
    body: {
      groupId: survivor,
      groupIds: groupsOf(ctx.db, deviceId).sort(),
      members: groupMembers(ctx.db, survivor).map((member) => ({
        deviceId: member.device_id,
        kexPub: member.kex_pub,
        name: member.name,
      })),
    },
  };
}

/** `POST /pair/reject` — drop the claim without granting membership. */
function reject(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  const body = requireRecord(request.body);
  const claimId = requireString(body, "claim_id");
  loadPendingFor(ctx, claimId, deviceId);

  ctx.db.prepare("UPDATE claim SET consumed_at = ? WHERE code_id = ?").run(ctx.now(), claimId);
  ctx.db.prepare("DELETE FROM pending WHERE claim_id = ?").run(claimId);
  return { status: 204, body: null };
}

/**
 * `POST /pair/name` — the name the group's other devices see this device by.
 *
 * The relay keeps the name it shows for a device, so a rename has to reach
 * it: the other devices read the peers list, not each other.
 */
function setName(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  const body = requireRecord(request.body);
  const name = requireString(body, "name").trim();
  if (name.length === 0) {
    throw new HttpError(400, "a device needs a name");
  }
  if (name.length > 64) {
    throw new HttpError(400, "a device's name is at most 64 characters");
  }
  if (deviceRow(ctx.db, deviceId) === undefined) {
    throw new HttpError(404, "unknown device");
  }
  ctx.db.prepare("UPDATE device SET name = ? WHERE id = ?").run(name, deviceId);
  touchDevice(ctx.db, deviceId, ctx.now());
  return { status: 200, body: { name } };
}

/** `GET /pair/peers` — every device sharing a group with the caller. */
function peers(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  touchDevice(ctx.db, deviceId, ctx.now());
  const rows = ctx.db
    .prepare(
      `SELECT DISTINCT m2.device_id AS device_id, d.name AS name, d.last_seen AS last_seen
         FROM member m1
         JOIN member m2 ON m1.group_id = m2.group_id
         JOIN device d ON d.id = m2.device_id
        WHERE m1.device_id = ? AND m1.revoked_at IS NULL
          AND m2.revoked_at IS NULL AND m2.device_id != ?
        ORDER BY d.name IS NULL, d.name, m2.device_id`,
    )
    .all(deviceId, deviceId) as { device_id: string; name: string | null; last_seen: number | null }[];

  return {
    status: 200,
    body: {
      deviceId,
      groups: groupsOf(ctx.db, deviceId).sort(),
      peers: rows.map((row) => ({
        deviceId: row.device_id,
        name: row.name,
        lastSeen: row.last_seen,
        groups: groupsOf(ctx.db, row.device_id).sort(),
      })),
    },
  };
}

/**
 * `POST /pair/revoke` — remove a device from every shared group.
 *
 * The relay cannot rotate the group key (it never has one); it answers with
 * the remaining members so the caller wraps the new key to each of them.
 */
function revoke(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  const body = requireRecord(request.body);
  const target = requireString(body, "device_id").toLowerCase();
  if (target === deviceId) {
    throw new HttpError(400, "a device cannot revoke itself");
  }
  if (deviceRow(ctx.db, target) === undefined) {
    throw new HttpError(404, "no such device");
  }

  const groupIds = revokeDevice(ctx.db, deviceId, target, ctx.now());
  if (groupIds.length === 0) {
    throw new HttpError(404, "the device shares no group with you");
  }

  const remaining = new Map<string, { deviceId: string; kexPub: string }>();
  for (const groupId of groupIds) {
    for (const member of groupMembers(ctx.db, groupId)) {
      if (member.device_id === target) continue;
      remaining.set(member.device_id, { deviceId: member.device_id, kexPub: member.kex_pub });
    }
  }

  return {
    status: 200,
    body: {
      revoked: target,
      groupIds: groupIds.sort(),
      members: [...remaining.values()].sort((a, b) => a.deviceId.localeCompare(b.deviceId)),
    },
  };
}

/**
 * `POST /pair/key` — deliver wrapped group keys to members of a group.
 *
 * The body is `{group_id, deliveries: [{device_id, wrapped_key}]}`. The caller
 * must be a live member; each addressee must be one too. The relay stores the
 * ciphertext and hands it over once (`GET /pair/keys`); it never holds a key.
 */
function deliverKeys(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  const body = requireRecord(request.body);
  const groupId = requireGroupId(body, "group_id");
  if (!isMember(ctx.db, groupId, deviceId)) {
    throw new HttpError(403, "not a member of that group");
  }
  const raw = body.deliveries;
  if (!Array.isArray(raw) || raw.length === 0) {
    throw new HttpError(400, "deliveries is required");
  }
  const now = ctx.now();
  const insert = ctx.db.prepare(
    `INSERT INTO key_delivery(id, device_id, group_id, wrapped_key, created_at)
     VALUES (?, ?, ?, ?, ?)`,
  );
  const seen = new Set<string>();
  for (const entry of raw) {
    const delivery = requireRecord(entry);
    const target = requireString(delivery, "device_id").toLowerCase();
    if (target === deviceId || seen.has(target)) {
      throw new HttpError(400, "each delivery must name a distinct other member");
    }
    if (deviceRow(ctx.db, target) === undefined || !isMember(ctx.db, groupId, target)) {
      throw new HttpError(404, "the addressee is not a member of that group");
    }
    const wrappedKey = delivery["wrapped_key"];
    if (typeof wrappedKey !== "object" || wrappedKey === null || Array.isArray(wrappedKey)) {
      throw new HttpError(400, "wrapped_key must be an object");
    }
    insert.run(randomUUID(), target, groupId, JSON.stringify(wrappedKey), now);
    seen.add(target);
  }
  return { status: 204, body: null };
}

/**
 * `GET /pair/keys` — wrapped keys this device hasn't collected yet.
 *
 * Each delivery is handed out once; the relay marks it consumed. Expired keys
 * (an hour old) are pruned rather than delivered.
 */
const KEY_DELIVERY_TTL_SECS = 60 * 60;

function fetchKeys(ctx: PairContext, request: Request): Response {
  const deviceId = authenticate(ctx, request);
  const now = ctx.now();
  const rows = ctx.db
    .prepare(
      `SELECT id, group_id, wrapped_key, created_at
         FROM key_delivery
        WHERE device_id = ? AND consumed_at IS NULL AND created_at > ?
        ORDER BY created_at ASC`,
    )
    .all(deviceId, now - KEY_DELIVERY_TTL_SECS) as {
    id: string;
    group_id: string;
    wrapped_key: string;
    created_at: number;
  }[];
  const consume = ctx.db.prepare("UPDATE key_delivery SET consumed_at = ? WHERE id = ?");
  for (const row of rows) consume.run(now, row.id);
  ctx.db
    .prepare("DELETE FROM key_delivery WHERE consumed_at IS NOT NULL AND consumed_at <= ?")
    .run(now - KEY_DELIVERY_TTL_SECS);
  return {
    status: 200,
    body: {
      deliveries: rows.map((row) => ({
        groupId: row.group_id,
        wrappedKey: JSON.parse(row.wrapped_key),
        createdAt: row.created_at,
      })),
    },
  };
}

const ROUTES: Record<string, (ctx: PairContext, request: Request) => Response> = {
  "POST /pair/claim": claim,
  "GET /pair/pending": pending,
  "POST /pair/approve": approve,
  "POST /pair/reject": reject,
  "GET /pair/peers": peers,
  "POST /pair/name": setName,
  "POST /pair/revoke": revoke,
  "POST /pair/key": deliverKeys,
  "GET /pair/keys": fetchKeys,
};

/** Dispatch a `/pair/*` request. Unknown paths are a 404, not a 500. */
export function handlePairRequest(ctx: PairContext, request: Request): Response {
  const route = ROUTES[`${request.method} ${request.path}`];
  if (route === undefined) {
    return { status: 404, body: { error: `no route for ${request.method} ${request.path}` } };
  }
  try {
    return route(ctx, request);
  } catch (error) {
    if (error instanceof HttpError) {
      return { status: error.status, body: { error: error.message } };
    }
    throw error;
  }
}
