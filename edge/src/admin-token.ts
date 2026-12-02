/**
 * The operator token: a single static secret an operator presents as a
 * bearer to reach the routes that only the operator may see (`/admin/users`,
 * `/admin/organizations`, `/api/errors/*`).
 *
 * There is no account behind it and no session: the deployment's owner sets
 * `ADMIN_TOKEN` and holds it. That is enough for a self-hosted server whose
 * operator is its only user.
 */

const sha256Hex = async (text: string): Promise<string> =>
  [...new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)))]
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");

/** Constant-time comparison of two hex digests of equal length. */
const sameDigest = (a: string, b: string): boolean => {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
};

/** Whether the request carries the operator token. False when none is set:
 * an unset secret never authorizes anything. */
export const adminAuthorized = async (request: Request, token: string | undefined): Promise<boolean> => {
  if (!token) return false;
  const header = request.headers.get("authorization") ?? "";
  const bearer = header.toLowerCase().startsWith("bearer ") ? header.slice(7).trim() : "";
  if (!bearer) return false;
  return sameDigest(await sha256Hex(bearer), await sha256Hex(token));
};
