// Self-signed pairing codes (docs/plans/2026-12-02-device-pairing.md).
//
// The relay's copy of the wire format the Rust client mints
// (crates/client/src/pairing.rs). It can VERIFY a code — signature, id
// fingerprint, expiry — and therefore cannot forge an owner, but it can never
// mint one: the signing key never leaves the device.
//
// Wire (185 bytes): version(1) | group_id(16) | device_id(16) | sign_pub(32) |
// kex_pub(32) | expires(8, BE) | nonce(16) | signature(64).
// The signature covers "zeron/pair-code/v1" plus every byte before it.

import { createHash, createPublicKey, verify } from "node:crypto";

export const CODE_VERSION = 1;
export const CODE_TTL_SECS = 600;
export const ID_LEN = 16;

const SIGN_DOMAIN = Buffer.from("zeron/pair-code/v1", "utf8");
const WIRE_LEN = 1 + ID_LEN + ID_LEN + 32 + 32 + 8 + 16 + 64;
const BASE32_ALPHABET = "abcdefghijklmnopqrstuvwxyz234567";

export class PairingCodeError extends Error {
  readonly kind: "malformed" | "bad_signature" | "expired" | "id_mismatch" | "rejected";

  constructor(
    kind: "malformed" | "bad_signature" | "expired" | "id_mismatch" | "rejected",
    message: string,
  ) {
    super(message);
    this.name = "PairingCodeError";
    this.kind = kind;
  }
}

export interface PairingCode {
  version: number;
  groupId: Buffer;
  deviceId: Buffer;
  signPub: Buffer;
  kexPub: Buffer;
  expiresAt: number;
  nonce: Buffer;
  signature: Buffer;
  /** The signed bytes, without the domain tag. */
  body: Buffer;
  /** The full wire bytes including the signature. */
  raw: Buffer;
}

export function hex(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("hex");
}

export function fromHex(text: string): Buffer {
  if (text.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(text)) {
    throw new PairingCodeError("malformed", `not a hex string: ${text}`);
  }
  return Buffer.from(text, "hex");
}

/** `device_id` = first 16 bytes of sha256(sign_pub), hex on the wire. */
export function fingerprint(signPub: Uint8Array): Buffer {
  return createHash("sha256").update(Buffer.from(signPub)).digest().subarray(0, ID_LEN);
}

/** Stable opaque id of an exact code — the relay's `claim.code_id`. */
export function codeId(raw: Uint8Array): string {
  return createHash("sha256").update(Buffer.from(raw)).digest().subarray(0, 8).toString("hex");
}

export function base32Encode(bytes: Uint8Array): string {
  let out = "";
  let buffer = 0;
  let bits = 0;
  for (const byte of bytes) {
    buffer = ((buffer << 8) | byte) & 0xffffff;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      out += BASE32_ALPHABET[(buffer >> bits) & 0x1f];
    }
    buffer &= (1 << bits) - 1;
  }
  if (bits > 0) out += BASE32_ALPHABET[(buffer << (5 - bits)) & 0x1f];
  return out;
}

export function base32Decode(text: string): Buffer {
  const out: number[] = [];
  let buffer = 0;
  let bits = 0;
  for (const original of Buffer.from(text, "utf8")) {
    if (original === 0x2d /* - */ || original === 0x20 || (original >= 0x09 && original <= 0x0d)) {
      continue;
    }
    const char = String.fromCharCode(original).toLowerCase();
    const value = BASE32_ALPHABET.indexOf(char);
    if (value < 0) {
      throw new PairingCodeError("malformed", `not a base32 digit: ${char}`);
    }
    buffer = (buffer << 5) | value;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      out.push((buffer >> bits) & 0xff);
      buffer &= (1 << bits) - 1;
    }
  }
  if (bits >= 5 || buffer !== 0) {
    throw new PairingCodeError("malformed", "trailing base32 bits");
  }
  return Buffer.from(out);
}

/** Parse a typed code; dashes, spaces, and case are ignored. */
export function decodePairingCode(text: string): PairingCode {
  const raw = base32Decode(text);
  if (raw.length !== WIRE_LEN) {
    throw new PairingCodeError(
      "malformed",
      `pairing code is ${raw.length} bytes, expected ${WIRE_LEN}`,
    );
  }
  let at = 0;
  const take = (length: number): Buffer => {
    const slice = raw.subarray(at, at + length);
    at += length;
    return slice;
  };

  const version = take(1)[0]!;
  if (version !== CODE_VERSION) {
    throw new PairingCodeError("rejected", `unsupported pairing code version ${version}`);
  }
  const groupId = take(ID_LEN);
  const deviceId = take(ID_LEN);
  const signPub = take(32);
  const kexPub = take(32);
  const expiresAt = Number(take(8).readBigInt64BE(0));
  const nonce = take(16);
  const signature = take(64);

  return {
    version,
    groupId: Buffer.from(groupId),
    deviceId: Buffer.from(deviceId),
    signPub: Buffer.from(signPub),
    kexPub: Buffer.from(kexPub),
    expiresAt,
    nonce: Buffer.from(nonce),
    signature: Buffer.from(signature),
    body: Buffer.from(raw.subarray(0, WIRE_LEN - 64)),
    raw: Buffer.from(raw),
  };
}

const SPKI_ED25519_PREFIX = Buffer.from("302a300506032b6570032100", "hex");

/** True when `signature` is a valid Ed25519 signature over `message`. */
export function verifyEd25519(
  signPub: Uint8Array,
  message: Uint8Array,
  signature: Uint8Array,
): boolean {
  try {
    const key = createPublicKey({
      key: Buffer.concat([SPKI_ED25519_PREFIX, Buffer.from(signPub)]),
      format: "der",
      type: "spki",
    });
    return verify(null, Buffer.from(message), key, Buffer.from(signature));
  } catch {
    return false;
  }
}

/** Reject a forged, relabelled, or expired code. */
export function verifyPairingCode(code: PairingCode, nowSecs: number): void {
  if (code.version !== CODE_VERSION) {
    throw new PairingCodeError("rejected", `unsupported pairing code version ${code.version}`);
  }
  if (!fingerprint(code.signPub).equals(code.deviceId)) {
    throw new PairingCodeError("id_mismatch", "pairing code device id does not match its key");
  }
  const signed = Buffer.concat([SIGN_DOMAIN, code.body]);
  if (!verifyEd25519(code.signPub, signed, code.signature)) {
    throw new PairingCodeError("bad_signature", "pairing code signature did not verify");
  }
  if (nowSecs >= code.expiresAt) {
    throw new PairingCodeError("expired", "pairing code expired");
  }
}
