export interface Env {
  SESSION_ROOMS: DurableObjectNamespace;
  DEVICE_ROOMS: DurableObjectNamespace;
  PREVIEW_ROOMS: DurableObjectNamespace;
  /** Per-user workspace registries (`reg1/{orgId}/{userId}`) — the row-table
   * replacement for the Loro workspace doc (docs/registry-sync.md). */
  REGISTRY_ROOMS: DurableObjectNamespace;
  /** chat2 session rooms (`chat2/{chatId}`) — dumb authenticated log relays
   * replacing SessionRoom's loro-aware s2 rooms (docs/chat2-sync.md). */
  CHAT_ROOMS: DurableObjectNamespace;
  BLOBS: R2Bucket;
  /** Release artifacts (headless tarballs, dmgs, latest.txt) served at
   * /releases/* for the curl-install flow. */
  RELEASES: R2Bucket;
  /** The hosted model list this deployment serves at /models/v1.json
   * (src/model-list.ts): "staging", or unset for none (404). */
  MODEL_LIST?: string;
  WORKOS_CLIENT_ID: string;
  /** "workos" (verify AuthKit JWTs) or "dev" (bearer == userId, never prod). */
  AUTH_MODE: string;
  /** "1": ChatRoom also stores its head on every push. Set this and wait out
   * one bookkeeping flush (5 min) before rolling back past the release that
   * derives the head from the rows: older code reads the stored copy, and a
   * stale one collides on `rows.seq`. */
  CHAT_ROOM_WRITE_THROUGH?: string;
  /** "1": RegistryRoom also stores its seq on every push. Set this and wait
   * out one bookkeeping flush (5 min) before rolling back past the release that
   * derives the seq from the rows: older code reads the stored copy, and a
   * stale one would stamp new rows below cursors clients already hold. */
  REGISTRY_ROOM_WRITE_THROUGH?: string;
  /** Who the chat rooms offer the relay layer to (docs/design/relay-layer.md): "1" for
   * everyone, or a comma-separated list of user ids. Empty, nothing changes at all. */
  CHAT_RELAY_LAYER?: string;
  /** Optional overrides for the WorkOS trust anchor. */
  WORKOS_ISSUER?: string;
  WORKOS_JWKS_URL?: string;
  /** WorkOS secret API key (wrangler secret) — powers the absorbed /auth/*
   * routes (code exchange, refresh, orgs). Unset ⇒ those routes answer 501,
   * matching the old apps/server dev-mode behavior. */
  WORKOS_API_KEY?: string;
  /** Signing secret of the WorkOS webhook endpoint `https://<edge>/workos/webhook`
   * (wrangler secret), subscribed to created/updated/deleted of user,
   * organization and organization_membership. Unset ⇒ that route answers 503
   * and WorkOS retries. */
  WORKOS_WEBHOOK_SECRET?: string;
  /** Every WorkOS user and organization, with members (`users1`; user-directory.ts). */
  USER_DIRECTORY?: DurableObjectNamespace<import("./user-directory").UserDirectory>;
  /** APNs auth key (contents of AuthKey_XXXX.p8, wrangler secret) and its
   * key id. Unset ⇒ session notifications are decided and logged, not sent. */
  APNS_KEY_P8?: string;
  APNS_KEY_ID?: string;
  /** Apple team id and the app's bundle id (defaults: the Zeron iOS app). */
  APNS_TEAM_ID?: string;
  APNS_TOPIC?: string;
  /** D1 database storing error/crash issues, events, and FTS5 search index
   * (migrations/0001_errors.sql). Optional until provisioned. */
  ERRORS_DB?: D1Database;
  /** Error ingest rate limit per client IP (POST /telemetry/errors). Unset ⇒ unlimited. */
  ERROR_INGEST?: RateLimit;
  /** Days to retain raw `error_events` rows in D1 (default 90). */
  ERROR_RETENTION_DAYS?: string;
  /** The operator's static secret (wrangler secret) — the only way into the
   * operator routes (`/admin/users`, `/admin/organizations`, the error
   * triage API). Unset ⇒ those routes answer 404. */
  ADMIN_TOKEN?: string;
}

/** APNs settings, when push is set up for this deployment. */
export const apnsConfig = (env: Env) =>
  env.APNS_KEY_P8 && env.APNS_KEY_ID
    ? {
        keyP8: env.APNS_KEY_P8,
        keyId: env.APNS_KEY_ID,
        teamId: env.APNS_TEAM_ID ?? "5XY3M483YQ",
        topic: env.APNS_TOPIC ?? "sh.zeron.ios"
      }
    : undefined;

/** Header the Worker stamps on requests it forwards into DOs after verifying
 * the caller's JWT. DOs trust it blindly — they are only reachable through the
 * Worker (design §2: "DO never sees an unauthenticated frame"). */
export const AUTH_USER_HEADER = "x-zeron-auth-user";
/** Worker-controlled, like the user header: the caller's org, for a chat room
 * that has to ask the registry who hosts its chat. */
export const AUTH_ORG_HEADER = "x-zeron-auth-org";

/** Header the Worker stamps on requests forwarded into workspace-doc rooms
 * (`ws/{orgId}`). Membership (JWT org claim == orgId) is enforced at the
 * Worker; the SessionRoom DO sees this and skips its per-chat
 * claim-on-first-join ownership discipline for the room. */
export const ROOM_KIND_HEADER = "x-zeron-room-kind";

/** The runner headers are gone with the Cloud device — nothing sets them
 * any more, and nothing reads them. They are still stripped from inbound
 * requests (forward.ts, chat-route.ts): they are Worker-controlled trust
 * headers, and a caller must never be able to set one, even one nobody reads. */
export const RUNNER_DEVICE_HEADER = "x-zeron-runner-device";
export const RUNNER_ACCOUNT_HEADER = "x-zeron-runner-account";
export const RUNNER_EPOCH_HEADER = "x-zeron-runner-epoch";

/** Header the Worker stamps on a device-room client dial whose calling device
 * it verified (device-link.ts): a device that proved possession of its
 * registered plugin key. DeviceRoom puts it on every frame that client
 * relays (`fromDevice`). Same strip-then-stamp discipline. */
export const CALLER_DEVICE_HEADER = "x-zeron-caller-device";
