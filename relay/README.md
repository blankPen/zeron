# zeron-relay

The self-hosted Zeron relay: one Node process, no accounts.

Devices pair by typing each other's **pairing code**. From then on they share a
**group**, and the group's key never leaves the devices — the relay stores and
forwards membership and ciphertext only. It never holds a private key, a group
key, a chat, or a file.

Design and phasing: [`docs/plans/2026-12-02-device-pairing.md`](../docs/plans/2026-12-02-device-pairing.md).
Deploying it (systemd, TLS, backups): [`DEPLOY.md`](DEPLOY.md).

## Run

From npm (the package has no dependencies; Node ≥ 22.18):

```sh
npm i -g zeron-relay
zeron-relay                    # http://127.0.0.1:27641, db ~/.zeron/relay.sqlite
zeron-relay --help
npx zeron-relay               # try it without installing
```

From a checkout:

```sh
cd relay
npm test            # node --test (no dependencies to install)
npm start           # http://127.0.0.1:27641, db ./zeron-relay.sqlite
npm install && npm run typecheck   # optional: full TypeScript check
```

As a service, the CLI prints the unit for the machine it runs on:

```sh
zeron-relay systemd-unit --data-dir /var/lib/zeron   # Linux
zeron-relay launchd-plist                            # macOS
```

Environment (flags win over these):

| Variable | Default | Meaning |
|---|---|---|
| `ZERON_RELAY_PORT` | `27641` | Listen port |
| `ZERON_RELAY_HOST` | `127.0.0.1` | Listen host |
| `ZERON_RELAY_DB` | `~/.zeron/relay.sqlite` (`zeron-relay` CLI) / `zeron-relay.sqlite` (`npm start`) | SQLite path |

Requires Node ≥ 22.18 (native TypeScript type stripping and `node:sqlite`). No
npm dependencies.

## Device identity

A device is an Ed25519 signing key + an X25519 key-agreement key, generated on
the device. Its `device_id` is the first 16 bytes of `sha256(sign_pub)`, hex.

The device authenticates to the relay with a **self-signed EdDSA JWT**:
`sub = device_id`, `aud = "relay"`, `exp ≤ 5 min`. There are no passwords and no
relay-side secret; the relay verifies against `device.sign_pub`.

## Pairing code

A code is self-signed and self-describing, so the relay can verify it but can
never mint one. Wire layout (185 bytes, shown as inline base32 in groups of 5):

```
version(1) | group_id(16) | device_id(16) | sign_pub(32) | kex_pub(32)
           | expires(8, BE) | nonce(16) | signature(64)
```

The signature covers `"zeron/pair-code/v1"` + every byte before it. Codes are
single-use and expire after 10 minutes.

`relay/fixtures/pairing-code.json` is the cross-language contract: the Rust
client (`crates/client/src/pairing.rs`) generates it and both test suites assert
it, so a format drift on either side fails a test.

## API

All responses are JSON. `POST` bodies are JSON. Authenticated routes take
`Authorization: Bearer <relay JWT>`.

### `POST /pair/claim`

Device B presents device A's code and its own public keys.

```json
{ "code": "<pairing code>", "device_id": "…", "sign_pub": "…hex…",
  "kex_pub": "…hex…", "name": "Pixel", "wrapped_key": { "epk": "…", "nonce": "…", "ciphertext": "…" } }
```

- `202` — claim recorded, owner notified on its next poll.
- `200` — the same device re-claimed the same code (idempotent).
- `400` — malformed or forged code; `410` — expired; `409` — already used or
  claimed by another device, or a device claiming its own code; `429` — rate
  limited.

`wrapped_key` is opaque to the relay. It is the joiner's candidate group key,
wrapped to the code owner's X25519 key (AES-256-GCM).

### `GET /pair/pending` *(auth)*

Claims addressed to this device:

```json
{ "claims": [ { "claimId": "…", "deviceId": "…", "signPub": "…", "kexPub": "…",
                "name": "Pixel", "wrappedKey": {…}, "groupId": "…",
                "createdAt": 0, "expiresAt": 0 } ] }
```

### `POST /pair/approve` *(auth)*

```json
{ "claim_id": "…", "group_id": "… (32 hex)" }
```

Creates the membership rows and answers the surviving group plus its members,
so the owner can wrap the group key to each of them:

```json
{ "groupId": "…", "groupIds": ["…"], "members": [ { "deviceId": "…", "kexPub": "…", "name": "…" } ] }
```

**Auto-grouping.** Approving unions every non-revoked group of both parties with
the requested id, and the lexicographically smallest id survives. That makes the
"B and C pair later → the two groups merge" case deterministic without a
coordinator, and it is retry-safe.

### `POST /pair/reject` *(auth)*

`{ "claim_id": "…" }` → `204`. Consumes the code without granting membership.

### `POST /pair/key` *(auth)*

Deliver wrapped group keys to the other members of a group:

```json
{ "group_id": "… (32 hex)",
  "deliveries": [ { "device_id": "…", "wrapped_key": { "epk": "…", "nonce": "…", "ciphertext": "…" } } ] }
```

`204`. The caller must be a live member, each addressee must be one too, and a
device cannot deliver to itself. The relay stores ciphertext only. This is how
approval and revocation hand the (re-keyed) group key to everyone who remains.

### `GET /pair/keys` *(auth)*

`{ "deliveries": [ { "groupId": "…", "wrappedKey": {…}, "createdAt": 0 } ] }` —
keys addressed to this device that it hasn't collected yet. Each delivery is
handed over **once**; uncollected ones expire after an hour.

### `GET /pair/peers` *(auth)*

```json
{ "deviceId": "…", "groups": ["…"], "peers": [ { "deviceId": "…", "name": "…", "lastSeen": 0, "groups": ["…"] } ] }
```

### `POST /pair/revoke` *(auth)*

`{ "device_id": "…" }` removes the device from every group it shares with the
caller and drops pending claims addressed to it. The relay cannot rotate the
group key; it answers with the remaining members so the caller wraps a new key
to each:

```json
{ "revoked": "…", "groupIds": ["…"], "members": [ { "deviceId": "…", "kexPub": "…" } ] }
```

### `GET /health`

`{ "ok": true, "service": "zeron-relay" }`

## Rooms (phase 2, registry first)

Every room route takes a device relay JWT (`Authorization: Bearer …`, or
`?token=` on the socket) **and** requires the device to be a live member of the
group in the path. A non-member gets `403`; a bad token `401`; an unknown group
id shape `404`.

```
GET  /registry/{group}/rows?since=N     -> { seq, gcFloor, rows }
POST /registry/{group}/push             -> { batch, seq, applied }
POST /registry/{group}/rows             (alias of /push)
WS   /registry/{group}/ws?token=…       hello|push|presence|probe
```

The wire protocol is unchanged from the Workers `RegistryRoom`
(`hello` → `state {seq, full, gcFloor, rows, presence}`, `push {batch, ops}` →
`ack {batch, seq, applied}` plus a `rows {seq, rows}` broadcast to every member,
`presence {at}` → `presence {device, at}`, `probe` → `probe-ok {seq}`), and the
merge core is ported verbatim (`relay/src/registry-core.ts`), so a client
changes only the identity it presents. Rows are last-writer-wins per field on
hybrid-logical clocks; a batch is transactional and a stale write is a no-op.

The chat2 session room (log relay, loro checkpoints/tails/diffs) is ported too;
see `relay/src/chat-room.ts`.

## Device room

The byte pipe between one device (the host) and the devices paired with it
(clients). Authorization is pairing identity, not an account:

- `role=host` requires the caller to be the room's own device (`deviceId`).
- `role=client` requires the caller to share a live group with it.
- Everything else: `401` without a JWT, `403` without the relationship, `404`
  for an unregistered device.

```
WS   /device/{deviceId}/ws?role=host|client&connId=…&nudgeAck=1&token=…
POST /device/{deviceId}/nudge            { "chatId": "…" }
GET  /device/{deviceId}/sidecar/{name}
POST /device/{deviceId}/sidecar/{name}   (the room's own device only)
GET  /device/{deviceId}/status           -> { hostConnected, hostSockets }
POST /device/{deviceId}/claim            (wire parity with the Workers room)
```

Frame wire (unchanged from the Workers `DeviceRoom`, binary):
`uleb128 header-length ‖ UTF-8 JSON header ‖ payload`. Header
`{ s: streamId, k: kind, to?, from?, fromDevice? }`.

- client → relay: the relay stamps `from = connId` and `fromDevice = <the
  device the JWT proved>` and forwards to the host. Nothing a client puts in
  its own header reaches the host.
- host → relay: must carry `to`; the relay strips routing keys and delivers.
- Control frames use kind `" relay"` (byte-identical to the Rust client's
  `RELAY_KIND`) with payload `{ "error": code }`: `host_offline`, `host_closed`,
  `client_gone`, `client_closed`.
- A host socket is live for 75 s after its last inbound frame (hosts ping every
  10 s); a new host dial supersedes the old one (`4409`) without knocking
  clients off.
- Nudges are durable: one row per chat while the host is offline, replayed on
  join. A `nudgeAck=1` host acknowledges with a `nudgeAck` frame carrying the
  receipt's `{ chatId, token }`; an unacknowledged receipt is retried after
  5 s. At 4096 queued chats a new nudge is refused (`503`, retryable) and one
  wildcard receipt is left so the host sweeps every chat on its next join.
  A best-effort host (no `nudgeAck`) has delivered receipts retired as they
  are sent.

## Data

SQLite: `device` (public keys only), `grp`, `member`, `claim`, `pending`,
`key_delivery`, `registry_meta`/`registry_row`, `chat_row`, `sidecar`,
`nudge`/`nudge_reconcile`. `claim.code_blob` is the code as received and is
kept only until it expires; every key column holds ciphertext only.

## Status

Device identity, device auth, `/pair/*`, key delivery, the group-scoped registry
room, the device room (frames, liveness, supersede, control errors, durable
nudges, sidecars) and the chat2 room (log relay, checkpoints, tails, diffs) are
implemented and tested. The hosted Workers edge is gone: this relay is the only
server, and the engine/CLI/desktop app default to `http://127.0.0.1:27641`
(`ZERON_RELAY_URL` overrides it). Two surfaces the edge used to carry have no
relay route yet — `/plugin-keys` (so plugin authorship reads as unknown) and
error telemetry (opt-in via `ZERON_TELEMETRY_URL`).
