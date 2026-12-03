// chat2 wire frames (docs/chat2-sync.md workstream B), ported to the Node relay.
//
// Binary frames: `[type u8][headerLen u32 LE][header JSON utf8][payload]`.
// Headers are tiny JSON (ids, seqs); payloads are opaque byte blobs (Loro
// updates, checkpoint frontiers, presence ephemera) that only CLIENTS parse —
// the relay relays them untouched. Binary because base64'ing update bytes
// costs 33% on the wire. The encoder is byte-compatible with
// crates/sync/src/chat_frames.rs and edge/src/chat-frames.ts.

/** Frame type bytes. Client→server and server→client share one space. */
export const FRAME = {
  // client → server
  hello: 0x01,
  rowsReq: 0x03,
  push: 0x06,
  presence: 0x08,
  probe: 0x09,

  // server → client
  state: 0x02,
  row: 0x04,
  rowsDone: 0x05,
  ack: 0x07,
  probeOk: 0x0a,
  error: 0x0b,

  // relay layer (docs/design/relay-layer.md). The self-hosted relay runs with
  // it off: these are recognised so a client gets a clean `bad_frame` rather
  // than a close, and are never relayed.
  relay: 0x0c,
  announce: 0x0d,
  syncReq: 0x0e,
  syncData: 0x0f,
  enqueue: 0x10,
  queued: 0x11,
  queueReq: 0x12,
  queueDone: 0x13,
  delivered: 0x14,
  legacyPeer: 0x15,
} as const;

export type FrameType = (typeof FRAME)[keyof typeof FRAME];

/** Frames that exist only with the relay layer on. */
export const RELAY_FRAME_TYPES: ReadonlySet<number> = new Set([
  FRAME.relay,
  FRAME.announce,
  FRAME.syncReq,
  FRAME.syncData,
  FRAME.enqueue,
  FRAME.queued,
  FRAME.queueReq,
  FRAME.queueDone,
  FRAME.delivered,
  FRAME.legacyPeer,
]);

export interface Frame {
  type: FrameType;
  header: Record<string, unknown>;
  payload: Buffer;
}

/** Headers are ids + a few integers; anything bigger is a client bug. */
export const MAX_HEADER_BYTES = 4096;

const KNOWN_TYPES = new Set<number>(Object.values(FRAME));

export function encodeFrame(type: FrameType, header: Record<string, unknown>, payload: Buffer = Buffer.alloc(0)): Buffer {
  const headerBytes = Buffer.from(JSON.stringify(header), "utf8");
  const out = Buffer.alloc(5 + headerBytes.length + payload.length);
  out[0] = type;
  out.writeUInt32LE(headerBytes.length, 1);
  headerBytes.copy(out, 5);
  payload.copy(out, 5 + headerBytes.length);
  return out;
}

/** `undefined` = malformed (unknown type, bad length, junk JSON). The room
 * answers malformed frames with an `error` frame, not a close — one corrupt
 * frame from a flaky link must not cost a reconnect cycle. */
export function decodeFrame(bytes: Buffer): Frame | undefined {
  if (bytes.length < 5) return undefined;
  const type = bytes[0]!;
  if (!KNOWN_TYPES.has(type)) return undefined;
  const headerLen = bytes.readUInt32LE(1);
  if (headerLen > MAX_HEADER_BYTES || 5 + headerLen > bytes.length) return undefined;
  let header: unknown;
  try {
    header = JSON.parse(bytes.subarray(5, 5 + headerLen).toString("utf8"));
  } catch {
    return undefined;
  }
  if (typeof header !== "object" || header === null || Array.isArray(header)) return undefined;
  return {
    type: type as FrameType,
    header: header as Record<string, unknown>,
    payload: bytes.subarray(5 + headerLen),
  };
}
