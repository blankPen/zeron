// Test-only device identities and wire encoders — the same formats the Rust
// client (crates/client/src/pairing.rs) mints.

import { createHash, generateKeyPairSync, sign, type KeyObject } from "node:crypto";
import { base32Encode, fingerprint, hex } from "../src/pair-code.ts";

const SIGN_DOMAIN = Buffer.from("zeron/pair-code/v1", "utf8");
const ED25519_TTL = 600;

function rawPublic(key: KeyObject): Buffer {
  const der = key.export({ format: "der", type: "spki" }) as Buffer;
  return der.subarray(der.length - 32);
}

export interface TestDevice {
  deviceId: string;
  signPub: string;
  kexPub: string;
  signKey: KeyObject;
}

export function newDevice(): TestDevice {
  const signing = generateKeyPairSync("ed25519");
  const agreement = generateKeyPairSync("x25519");
  const signPub = rawPublic(signing.publicKey);
  return {
    deviceId: hex(fingerprint(signPub)),
    signPub: hex(signPub),
    kexPub: hex(rawPublic(agreement.publicKey)),
    signKey: signing.privateKey,
  };
}

function base64url(bytes: Buffer): string {
  return bytes.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export function relayJwt(device: TestDevice, audience: string, now: number, ttl = 240): string {
  const header = base64url(Buffer.from(JSON.stringify({ alg: "EdDSA", typ: "JWT" })));
  const claims = base64url(
    Buffer.from(
      JSON.stringify({ sub: device.deviceId, aud: audience, iat: now, exp: now + ttl }),
    ),
  );
  const signature = sign(null, Buffer.from(`${header}.${claims}`), device.signKey);
  return `${header}.${claims}.${base64url(signature)}`;
}

export interface MintOptions {
  groupId: string;
  now: number;
  /** Defaults to ten minutes, matching the client. */
  ttl?: number;
  /** Override nonce bytes for deterministic vectors. */
  nonce?: Buffer;
}

/** Mint a self-signed pairing code and return its display form. */
export function mintCode(device: TestDevice, options: MintOptions): string {
  const nonce = options.nonce ?? Buffer.from(
    Array.from({ length: 16 }, () => Math.floor(Math.random() * 256)),
  );
  const expiresAt = options.now + (options.ttl ?? ED25519_TTL);
  const expires = Buffer.alloc(8);
  expires.writeBigInt64BE(BigInt(expiresAt));

  const body = Buffer.concat([
    Buffer.from([1]),
    Buffer.from(options.groupId, "hex"),
    Buffer.from(device.deviceId, "hex"),
    Buffer.from(device.signPub, "hex"),
    Buffer.from(device.kexPub, "hex"),
    expires,
    nonce,
  ]);
  const signature = sign(null, Buffer.concat([SIGN_DOMAIN, body]), device.signKey);
  const wire = Buffer.concat([body, signature]);
  const encoded = base32Encode(wire);
  return encoded.match(/.{1,5}/g)!.join("-");
}

export function sha256(bytes: Buffer): string {
  return createHash("sha256").update(bytes).digest("hex");
}
