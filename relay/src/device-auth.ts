// Device authentication at the relay: a short-lived Ed25519 JWT the device
// signs itself (sub = device_id, aud = relay, exp <= 5 min). No passwords, no
// sessions, no server-side secret — the relay verifies against the device's
// published signing key.

import { fromHex, verifyEd25519 } from "./pair-code.ts";

export const RELAY_JWT_TTL_SECS = 240;
/** Hard ceiling (the plan caps relay JWTs at five minutes). */
export const MAX_RELAY_JWT_TTL_SECS = 300;

export class DeviceAuthError extends Error {
  readonly status: 401 | 403;

  constructor(status: 401 | 403, message: string) {
    super(message);
    this.name = "DeviceAuthError";
    this.status = status;
  }
}

function base64urlDecode(text: string): Buffer {
  return Buffer.from(text.replace(/-/g, "+").replace(/_/g, "/"), "base64");
}

function base64urlJson(text: string): unknown {
  return JSON.parse(base64urlDecode(text).toString("utf8"));
}

/**
 * Verify a relay JWT and return the device id it names.
 *
 * `lookup` resolves a device id to its published signing key (hex), or
 * undefined for an unregistered device. The key used for verification is the
 * stored one, never a claim from the token.
 */
export function verifyDeviceJwt(
  token: string,
  lookup: (deviceId: string) => string | undefined,
  audience: string,
  nowSecs: number,
): string {
  const segments = token.split(".");
  if (segments.length !== 3) {
    throw new DeviceAuthError(401, "relay JWT is not three segments");
  }
  const [headerSegment, payloadSegment, signatureSegment] = segments as [string, string, string];

  let header: { alg?: string };
  let claims: { sub?: string; aud?: string; exp?: number };
  try {
    header = base64urlJson(headerSegment) as { alg?: string };
    claims = base64urlJson(payloadSegment) as { sub?: string; aud?: string; exp?: number };
  } catch {
    throw new DeviceAuthError(401, "relay JWT does not parse");
  }
  if (header.alg !== "EdDSA") {
    throw new DeviceAuthError(401, "relay JWT alg is not EdDSA");
  }
  const sub = claims.sub;
  if (typeof sub !== "string" || sub.length === 0) {
    throw new DeviceAuthError(401, "relay JWT has no sub");
  }
  const signPub = lookup(sub);
  if (signPub === undefined) {
    throw new DeviceAuthError(401, "unknown device");
  }

  const signingInput = Buffer.from(`${headerSegment}.${payloadSegment}`, "utf8");
  if (!verifyEd25519(fromHex(signPub), signingInput, base64urlDecode(signatureSegment))) {
    throw new DeviceAuthError(401, "relay JWT signature did not verify");
  }
  if (claims.aud !== audience) {
    throw new DeviceAuthError(401, "relay JWT audience mismatch");
  }
  if (typeof claims.exp !== "number" || nowSecs >= claims.exp) {
    throw new DeviceAuthError(401, "relay JWT expired");
  }
  // A stolen token is only useful for minutes: the device cannot mint a long one.
  if (claims.exp - nowSecs > MAX_RELAY_JWT_TTL_SECS) {
    throw new DeviceAuthError(401, "relay JWT lives too long");
  }
  return sub;
}

/** `Authorization: Bearer <jwt>` → the token, or null. */
export function bearerToken(headers: Record<string, string | undefined>): string | null {
  const value = headers.authorization ?? headers.Authorization;
  if (typeof value !== "string") return null;
  const match = /^Bearer\s+(.+)$/i.exec(value.trim());
  return match?.[1] ?? null;
}
