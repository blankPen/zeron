/**
 * Zeron-native edge Worker (design §2, ARCHITECTURE §6): JWT auth at the
 * edge, then forwarding into per-session, per-workspace, and per-device
 * Durable Objects. Also serves content-addressed R2 attachments (§1.2) and
 * the absorbed WorkOS auth routes (formerly apps/server).
 *
 * Routes:
 *   GET  /health
 *   POST /auth/exchange               — WorkOS code → tokens
 *   POST /auth/refresh                — WorkOS refresh → fresh tokens
 *   GET  /auth/orgs                   — caller's active org memberships
 *   POST /auth/orgs                   — create org + admin membership
 *   POST /auth/orgs/:orgId/invitations — admin invites addresses
 *   GET|PATCH /auth/me                — the caller's name and email
 *   PATCH /auth/orgs/:orgId           — admin renames the org
 *   GET  /auth/orgs/:orgId/members    — members (membership ids, never user ids)
 *   PATCH|DELETE /auth/orgs/:orgId/members/:membershipId — admin: role / remove
 *   GET  /auth/orgs/:orgId/invitations — admin: pending + recently expired
 *   DELETE /auth/orgs/:orgId/invitations/:id, POST …/:id/resend — admin
 *   GET  /auth/cli/callback           — headless sign-in paste-code page
 *   GET  /session/:chatId/ws          — loro-protocol room (wss upgrade)
 *   GET  /tail/:chatId                — L2 instant-open tail JSON (§5)
 *   GET  /diff/:chatId                — latest working-tree diff (§6.1)
 *   POST /diff/:chatId                — host publishes the diff sidecar
 *   GET  /snapshot/:chatId            — repair: read current doc snapshot
 *   POST /append/:chatId              — repair: merge-import a Loro update
 *   GET  /workspace/:orgId/ws         — workspace-doc room `ws/{orgId}` (wss; legacy clients)
 *   GET  /workspace/:orgId/tail       — workspace-doc tail JSON
 *   GET  /registry/:orgId/ws          — workspace registry room `reg1/{orgId}/{user}` (wss)
 *   GET  /registry/:orgId/stats       — registry seq/rows/attribution
 *   GET  /registry/:orgId/rows        — registry full-table repair read
 *   POST /registry/:orgId/reset       — registry operator wipe (self-healing)
 *   GET  /device/:deviceId/ws?role=   — device-room byte pipe (§8)
 *   GET  /device/:deviceId/sidecar/:name
 *   POST /device/:deviceId/sidecar/:name
 *   GET  /device/:deviceId/status
 *   PUT  /blob/:chatId/:partId        — tool-output sidecar (chat2-sync A2)
 *   GET  /blob/:chatId/:partId
 *   PUT  /attachments/:uploadId?       — retired attachment mirror: acknowledges
 *                                       and discards (clients ≤0.1.62 drain once)
 *   GET  /chat2/:chatId/ws            — chat2 log-relay room (wss, chat2-sync B)
 *   GET|POST /chat2/:chatId/checkpoint — client-built doc snapshot (Range-resumable GET)
 *   GET|PUT  /chat2/:chatId/tail      — host-published sidecars, served verbatim
 *   GET|PUT  /chat2/:chatId/diff
 *   GET  /chat2/:chatId/stats
 *   POST /chat2/:chatId/reset
 *
 * Account surface (past the bearer):
 *   GET  /username                      — the caller's handle, or null
 *   GET  /username/check?username=      — {available, reason?}
 *   POST /username {username}           — claim the one handle
 *   GET|POST /onboarding                — which onboarding pages are done
 *   POST /plugin-keys, GET /plugin-keys[/:key] — plugin signing keys
 *   GET  /preview/:orgId/ws?device=      — preview tunnel (preview-route.ts)
 *
 * Operator surface (pre-bearer, ADMIN_TOKEN as a bearer; unset ⇒ 404):
 *   GET  /admin/users[?format=csv]
 *   GET  /admin/organizations[?format=csv]
 *   POST /admin/usernames/{set|clear}
 *   GET|PATCH|DELETE /api/errors/*       — error triage (errors-api.ts)
 *
 * User directory (user-directory.ts):
 *   POST /workos/webhook                — pre-bearer, WorkOS-signed user, org and membership events
 */
import { authenticate } from "./auth";
import { chatRoute } from "./chat-route";
import { dialDeviceRoom } from "./device-link";
import { deviceParam, forward } from "./forward";
import { handleAuthRoute } from "./auth-routes";
import type { Env } from "./env";
import { SessionRoom } from "./session-room";
import { previewRoute } from "./preview-route";
import { modelListRoute } from "./model-list";
import { releaseRoute } from "./releases";
import { PreviewRoom } from "./preview-room";
import { DeviceRoom } from "./device-room";
import { RegistryRoom } from "./registry-room";
import { ChatRoom } from "./chat-room";
import { handleOnboardingRoute } from "./onboarding-routes";
import { handlePluginKeyRoute } from "./plugin-keys";
import { handleUserDirectoryRoute, UserDirectory } from "./user-directory";
import { handleUsernameRoute } from "./username-routes";
import { captureWorkerError, handleErrorIngest, runErrorRetentionCron } from "./errors";
import { handleErrorsApi } from "./errors-api";
import installSh from "./install.sh";

export { SessionRoom, DeviceRoom, RegistryRoom, ChatRoom, PreviewRoom, UserDirectory };

const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;

/** `decodeURIComponent` that answers `undefined` for malformed %-escapes. */
const safeDecode = (segment: string): string | undefined => {
  try {
    return decodeURIComponent(segment);
  } catch {
    return undefined;
  }
};
/** Tool part ids are harness-minted (`tool-1`, `call_x`, `m1#c1`-style) —
 * wider than ID_RE but still no slashes, so a part id can't traverse keys. */
const PART_RE = /^[A-Za-z0-9._:#~-]{1,200}$/;
const MAX_TOOL_BLOB_BYTES = 1024 * 1024;

const json = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" }
  });

const routeFetch = async (request: Request, env: Env, url: URL): Promise<Response> => {
  const parts = url.pathname.split("/").filter(Boolean);

  if (url.pathname === "/health") {
    return json({ ok: true, auth: env.AUTH_MODE === "dev" ? "dev" : "workos" });
  }

  // ── public install surface (also routed from zeron.sh): the
  //    `curl | sh` installer and the release artifacts it downloads ───────
  if (url.pathname === "/install.sh" && (request.method === "GET" || request.method === "HEAD")) {
    return new Response(request.method === "HEAD" ? null : installSh, {
      headers: {
        "content-type": "application/x-sh",
        "cache-control": "public, max-age=0, must-revalidate"
      }
    });
  }
  const release = await releaseRoute(request, env, url);
  if (release) return release;
  const modelList = await modelListRoute(request, env, url);
  if (modelList) return modelList;

  // ── error & crash telemetry ingest (optional WorkOS bearer, IP rate-limited)
  const errorIngest = await handleErrorIngest(request, env, url);
  if (errorIngest) return errorIngest;

  // ── error triage (operator token, pre-bearer) ───────────────────────────
  const errorsApi = await handleErrorsApi(request, env, url);
  if (errorsApi) return errorsApi;

  // ── WorkOS auth routes (pre-bearer: exchange/refresh/callback have no
  //    access token yet; the org routes verify the bearer themselves) ─────
  const authRouted = await handleAuthRoute(request, env, url);
  if (authRouted) return authRouted;

  const usersRouted = await handleUserDirectoryRoute(request, env, url);
  if (usersRouted) return usersRouted;

  const auth = await authenticate(env, request);
  if (!auth) return json({ error: "unauthenticated" }, 401);

  const onboardingRouted = await handleOnboardingRoute(request, env, auth, url);
  if (onboardingRouted) return onboardingRouted;
  const pluginKeysRouted = await handlePluginKeyRoute(request, env, auth, url);
  if (pluginKeysRouted) return pluginKeysRouted;
  const usernameRouted = await handleUsernameRoute(request, env, auth, url);
  if (usernameRouted) return usernameRouted;

  const preview = previewRoute(request, env, auth);
  if (preview) return preview;

  // ── session rooms ───────────────────────────────────────────────────────
  if (parts[0] === "session" && parts[1] && ID_RE.test(parts[1]) && parts[2] === "ws") {
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
      return json({ error: "expected websocket" }, 426);
    }
    // `s2/` = the WorkOS staging→production identity break: rooms are
    // claim-on-first-join per user id, and prod issued a fresh id for
    // everyone — a new namespace lets prod identities claim fresh rooms
    // while hosts re-upload doc state from their local snapshots (same
    // playbook as `ws3` below). Frame-level room ids stay the bare chatId.
    return forward(
      env.SESSION_ROOMS,
      `s2/${parts[1]}`,
      request,
      auth,
      "/ws",
      `?chatId=${parts[1]}${deviceParam(url)}`
    );
  }
  if (parts[0] === "tail" && parts[1] && ID_RE.test(parts[1]) && request.method === "GET") {
    return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/tail", "");
  }
  if (parts[0] === "stats" && parts[1] && ID_RE.test(parts[1]) && request.method === "GET") {
    return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/stats", "");
  }
  if (parts[0] === "diff" && parts[1] && ID_RE.test(parts[1])) {
    return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/diff", "");
  }
  if (parts[0] === "snapshot" && parts[1] && ID_RE.test(parts[1]) && request.method === "GET") {
    return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/snapshot", "");
  }
  if (parts[0] === "append" && parts[1] && ID_RE.test(parts[1]) && request.method === "POST") {
    return forward(env.SESSION_ROOMS, `s2/${parts[1]}`, request, auth, "/append", "");
  }

  // ── chat2 rooms (docs/chat2-sync.md B): dumb log relays, one per chat.
  //    Claim-on-first-join ownership enforced in the DO (chat ids are
  //    client-minted). The DO handles /ws, /checkpoint (GET Range-resumable
  //    + POST floor-guarded), host-published /tail + /diff sidecars,
  //    /stats, /reset. ──────────────────────────────────────────────────────
  const chatResponse = chatRoute(request, env, auth.userId, auth.orgId);
  if (chatResponse) return chatResponse;

  // ── workspace rooms (ARCHITECTURE §2.2/§6.1): same SessionRoom DO class;
  //    the caller's WorkOS org claim (`org_id`) must equal the URL's orgId,
  //    and the room itself is derived from the caller's OWN user id — the
  //    workspace doc (spaces, chats index, devices) is per-user; teammates
  //    in the same org can never address each other's rooms. ──────────────
  if (parts[0] === "workspace" && parts[1] && ID_RE.test(parts[1])) {
    const orgId = parts[1];
    if (auth.orgId !== orgId) return json({ error: "forbidden" }, 403);
    // `ws4` = the 2026-08-04 incident break: the ws3 instance's storage was
    // left with causally-broken update rows by the abort-thrash loop (acks
    // outran the debounced flush) and could not be trusted again even after
    // /reset-log; a name bump allocates a virgin DO. (`ws3` was the per-user
    // privacy break, `ws2` the spaces overhaul.) Legacy rooms are orphaned
    // (hibernated, ~zero cost). URL path stays `/workspace/:orgId/*`; the
    // name is worker-internal — clients echo their own roomId strings.
    const room = `ws4/${orgId}/${auth.userId}`;
    if (parts[2] === "ws") {
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
        return json({ error: "expected websocket" }, 426);
      }
      return forward(
        env.SESSION_ROOMS,
        room,
        request,
        auth,
        "/ws",
        `?chatId=${encodeURIComponent(room)}${deviceParam(url)}`,
        "workspace"
      );
    }
    if (parts[2] === "tail" && request.method === "GET") {
      return forward(env.SESSION_ROOMS, room, request, auth, "/tail", "", "workspace");
    }
    // Observability: log/snapshot sizes for the per-user workspace room, so a
    // human can see whether the compaction budget is holding (org-membership
    // was already checked above; the DO bypasses the owner gate for
    // workspace kind).
    if (parts[2] === "stats" && request.method === "GET") {
      return forward(env.SESSION_ROOMS, room, request, auth, "/stats", "", "workspace");
    }
    // Raw doc snapshot: the repair/reseed read (2026-08-04: a device stranded
    // behind the shallow-locked rebuild converges by replacing its local
    // workspace doc with this — see the incident repair recipe).
    if (parts[2] === "snapshot" && request.method === "GET") {
      return forward(env.SESSION_ROOMS, room, request, auth, "/snapshot", "", "workspace");
    }
    // Operator wedge-break: clear a workspace room whose update log grew big
    // enough to CPU-reset the DO on every cold start (org-membership already
    // checked; state re-uploads from each device's local doc on rejoin).
    if (parts[2] === "reset-log" && request.method === "POST") {
      return forward(env.SESSION_ROOMS, room, request, auth, "/reset-log", "", "workspace");
    }
    // Merge-safe repair write (the chat rooms' /append, for the workspace
    // doc): lets an operator seed a reset room with ONE compact
    // locally-exported history blob instead of waiting for every device to
    // re-upload its whole doc — the N-way redundant re-seed is what kept
    // ballooning the update log after the 2026-08-05 wedge breaks.
    if (parts[2] === "append" && request.method === "POST") {
      return forward(env.SESSION_ROOMS, room, request, auth, "/append", "", "workspace");
    }
  }

  // ── registry rooms (docs/registry-sync.md): the row-table replacement for
  //    the Loro workspace doc. Same trust shape as /workspace: org claim
  //    must match the URL, room derived from the caller's OWN user id, DO
  //    trusts the stamped header. `reg1` = first registry generation. ─────
  if (parts[0] === "registry" && parts[1] && ID_RE.test(parts[1])) {
    const orgId = parts[1];
    if (auth.orgId !== orgId) return json({ error: "forbidden" }, 403);
    const room = `reg1/${orgId}/${auth.userId}`;
    if (parts[2] === "ws") {
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
        return json({ error: "expected websocket" }, 426);
      }
      return forward(
        env.REGISTRY_ROOMS,
        room,
        request,
        auth,
        "/ws",
        `?${deviceParam(url).replace(/^&/, "")}`
      );
    }
    if (parts[2] === "stats" && request.method === "GET") {
      return forward(env.REGISTRY_ROOMS, room, request, auth, "/stats", "");
    }
    // Pull over plain HTTPS: `?since=` returns the same delta the WS
    // hello would (full table without it — the original repair read).
    // One round trip on any network that passes HTTPS at all, where the
    // WS upgrade needs 4 and a cooperative middlebox.
    if (parts[2] === "rows" && request.method === "GET") {
      return forward(env.REGISTRY_ROOMS, room, request, auth, "/rows", url.search);
    }
    // Push over plain HTTPS — the WS push's fallback twin (LWW clocks
    // make replays no-ops, so at-least-once delivery is safe).
    if (parts[2] === "push" && request.method === "POST") {
      return forward(env.REGISTRY_ROOMS, room, request, auth, "/push", url.search);
    }
    // A phone's APNs token + notification choices (POST), or removal on
    // sign-out / turning notifications off (DELETE). `?device=` required.
    if (parts[2] === "push-target" && (request.method === "POST" || request.method === "DELETE")) {
      return forward(env.REGISTRY_ROOMS, room, request, auth, "/push-target", url.search);
    }
    // Operator wipe. Unlike the CRDT rooms this needs no recipe: clients
    // detect the seq regression on their next hello and re-seed the table
    // from local rows with original clocks, automatically.
    if (parts[2] === "reset" && request.method === "POST") {
      return forward(env.REGISTRY_ROOMS, room, request, auth, "/reset", "");
    }
  }

  // ── device rooms ────────────────────────────────────────────────────────
  if (parts[0] === "device" && parts[1] && ID_RE.test(parts[1])) {
    const deviceId = parts[1];
    if (parts[2] === "ws") {
      if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
        return json({ error: "expected websocket" }, 426);
      }
      return dialDeviceRoom(env, auth, request, url, deviceId);
    }
    if (parts[2] === "sidecar" && parts[3] && /^[a-z0-9-]{1,64}$/.test(parts[3])) {
      return forward(env.DEVICE_ROOMS, `d2/${deviceId}`, request, auth, `/sidecar/${parts[3]}`, "");
    }
    if (parts[2] === "status") {
      return forward(env.DEVICE_ROOMS, `d2/${deviceId}`, request, auth, "/status", "");
    }
    // Durable command nudge (§7): "chat X has pending commands — open its
    // doc". Delivered live if the host is connected, else queued in the DO
    // and replayed on the host's next join.
    if (parts[2] === "nudge" && request.method === "POST") {
      return forward(env.DEVICE_ROOMS, `d2/${deviceId}`, request, auth, "/nudge", "");
    }
  }

  // ── R2 tool-output sidecar (docs/chat2-sync.md A2): full tool outputs
  //    and diffs live here, keyed `{chatId}/{partId}[.diff]`; the doc keeps
  //    only a one-line summary + this key. Straight R2, no DO involvement —
  //    the doc stays thin whether or not these uploads land. Per-user
  //    prefix = owner auth. ─────────────────────────────────────────────
  if (parts[0] === "blob" && parts.length === 3 && ID_RE.test(parts[1])) {
    // Percent-decode the part segment before validating: PART_RE allows
    // `#` (`m1#c1`-style harness ids), which HTTP clients cannot send raw
    // (fragment delimiter) — the host percent-encodes it. Decode-then-
    // validate keeps traversal shut: `%2F` decodes to `/`, fails PART_RE.
    const partId = safeDecode(parts[2]);
    if (partId === undefined || !PART_RE.test(partId)) {
      return json({ error: "bad part id" }, 400);
    }
    const key = `blob/${auth.userId}/${parts[1]}/${partId}`;
    if (request.method === "PUT") {
      const body = await request.arrayBuffer();
      // Outputs are 4KiB-capped at the harness boundary; diffs can run
      // larger but a sidecar entry is one tool result, never a dump.
      if (body.byteLength > MAX_TOOL_BLOB_BYTES) return json({ error: "too_large" }, 413);
      await env.BLOBS.put(key, body, {
        httpMetadata: {
          contentType: request.headers.get("content-type") ?? "text/plain; charset=utf-8"
        }
      });
      return json({ ok: true, bytes: body.byteLength });
    }
    if (request.method === "GET" || request.method === "HEAD") {
      const object =
        request.method === "GET" ? await env.BLOBS.get(key) : await env.BLOBS.head(key);
      if (!object) return json({ error: "not_found" }, 404);
      const headers = new Headers();
      object.writeHttpMetadata(headers);
      headers.set("etag", object.httpEtag);
      // Re-resolved tool parts overwrite their key, so short-lived caching only.
      headers.set("cache-control", "private, max-age=300");
      const body =
        request.method === "GET" && "body" in object ? (object as R2ObjectBody).body : null;
      return new Response(body, { headers });
    }
  }

  // ── retired attachment mirror (clients ≤0.1.62): acknowledge and discard
  //    so old outboxes drain once instead of retrying the PUT forever ──────
  if (parts[0] === "attachments" && parts[1] && request.method === "PUT") {
    return json({ ok: true });
  }

  return json({ error: "not_found" }, 404);
};

export default {
  async fetch(request: Request, env: Env, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    try {
      return await routeFetch(request, env, url);
    } catch (err) {
      console.error("edge: unhandled fetch exception", request.method, url.pathname, String(err));
      ctx.waitUntil(
        captureWorkerError(env, err, {
          handler: "fetch",
          method: request.method,
          path: url.pathname,
          host: url.hostname
        })
      );
      return json({ error: "internal_error" }, 500);
    }
  },

  /** Daily (`17 * * * *`): D1 error event retention pruning (errors.ts). */
  scheduled(controller: ScheduledController, env: Env, ctx: ExecutionContext): void {
    ctx.waitUntil(
      runErrorRetentionCron(env, controller.scheduledTime).catch((err) => {
        console.error("edge: error retention cron failed", String(err));
        return captureWorkerError(env, err, { handler: "scheduled", path: "cron:error-retention" });
      })
    );
  }
} satisfies ExportedHandler<Env>;
