/**
 * The signed-in user's username handle:
 *   GET  /username                  — the caller's username, or null
 *   GET  /username/check?username=  — {available, reason?: invalid|reserved|taken}
 *   POST /username {username}       — claim; a repeat of the same claim succeeds
 *
 * A username is a handle, not a page: it says who signed a plugin ("Made by
 * @name") and who a teammate is. There is no profile behind it, no picture,
 * no badges and no public page.
 *
 * The routes sit past the bearer gate: the user id is always the token's
 * `sub`, never input.
 */
import type { Verified } from "./auth";
import type { Env } from "./env";
import { json, jsonError, readJsonBody } from "./http";
import { foldUsername, isReservedUsername } from "./username";
import { userDirectoryStub } from "./user-directory";

const MAX_CLAIM_BODY = 1024;

const tooManyAttempts = (): Response =>
  new Response(JSON.stringify({ error: "rate_limited", message: "Too many tries. Wait a minute." }), {
    status: 429,
    headers: { "content-type": "application/json", "retry-after": "60" }
  });

/** `/username[/check]`; undefined when neither. */
export const handleUsernameRoute = async (
  request: Request,
  env: Env,
  auth: Verified,
  url: URL
): Promise<Response | undefined> => {
  const parts = url.pathname.split("/").filter(Boolean);
  if (parts[0] !== "username") return undefined;
  const directory = userDirectoryStub(env);
  if (!directory) return jsonError(503, "unavailable", "The user directory isn't set up on this server.");

  if (parts[1] === "check" && parts.length === 2) {
    if (request.method !== "GET") return jsonError(405, "method_not_allowed", "GET only.");
    const username = foldUsername(url.searchParams.get("username"));
    if (!username) return json({ available: false, reason: "invalid" });
    if (isReservedUsername(username)) return json({ available: false, reason: "reserved" });
    const available = await directory.checkUsername(auth.userId, username);
    if (available === undefined) return tooManyAttempts();
    return json(available ? { available } : { available, reason: "taken" });
  }

  if (parts.length !== 1) return undefined;
  if (request.method === "GET") return json({ username: await directory.username(auth.userId) });
  if (request.method !== "POST") return jsonError(405, "method_not_allowed", "GET or POST only.");

  const body = await readJsonBody(request, MAX_CLAIM_BODY);
  const username = foldUsername((body as { username?: unknown } | undefined)?.username);
  if (!username) {
    return jsonError(400, "invalid_username", "Use 3–20 letters, digits, _ or -, starting with a letter or digit.");
  }
  if (isReservedUsername(username)) return jsonError(403, "reserved_username", "That username is reserved.");
  const claimed = await directory.claimUsername(auth.userId, username);
  switch (claimed.error) {
    case undefined:
      return json({ username: claimed.username });
    case "rate_limited":
      return tooManyAttempts();
    case "already_claimed":
      return jsonError(409, "already_claimed", "You already have a username, and it can't be changed.");
    case "username_taken":
      return jsonError(409, "username_taken", "That username is taken.");
    case "unknown_user":
      // Sign-up and its webhook race; the client can retry.
      return jsonError(409, "not_ready", "Your account is still being set up. Try again in a moment.");
    case "deleted_user":
      return jsonError(403, "deleted_user", "This account has been deleted.");
  }
};
