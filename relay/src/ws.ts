// A minimal RFC 6455 WebSocket server over node:http's `upgrade` event.
//
// The relay's registry and chat rooms carry text frames only (JSON protocol,
// same shapes the Workers rooms spoke). The device room carries binary frames
// (its `uleb128 ‖ JSON ‖ payload` byte pipe), so both opcodes are supported.
// No npm dependency: the handshake and frame codec are here, and the client
// half of the tests uses Node's built-in WebSocket.

import { createHash } from "node:crypto";
import type { IncomingMessage } from "node:http";
import type { Duplex } from "node:stream";

const GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const OP_CONT = 0x0;
const OP_TEXT = 0x1;
const OP_BINARY = 0x2;
const OP_CLOSE = 0x8;
const OP_PING = 0x9;
const OP_PONG = 0xa;
/** A room frame is a JSON batch; 1 MiB is far above any real push. */
export const MAX_FRAME_BYTES = 1024 * 1024;

export interface WebSocket {
  readonly device: string;
  send(text: string): void;
  /** Binary frames (the device room's `uleb128 ‖ JSON ‖ payload` wire). */
  sendBinary(bytes: Buffer): void;
  close(code?: number, reason?: string): void;
  readonly closed: boolean;
  /** Text frames from the client; the room sets these. */
  onMessage: (text: string) => void;
  /** Binary frames; a room that only speaks JSON leaves the default, which
   * closes the socket (text frames only). */
  onBinary: (bytes: Buffer) => void;
  /** Any inbound frame — text, binary or a ping/pong — for liveness. */
  onActivity: () => void;
  onClose: () => void;
}

interface Parsed {
  frames: { opcode: number; payload: Buffer }[];
  rest: Buffer;
}

function parseFrames(buffer: Buffer): Parsed {
  const frames: { opcode: number; payload: Buffer }[] = [];
  let offset = 0;
  while (offset + 2 <= buffer.length) {
    const first = buffer[offset]!;
    const second = buffer[offset + 1]!;
    const fin = (first & 0x80) !== 0;
    const opcode = first & 0x0f;
    let length = second & 0x7f;
    let at = offset + 2;
    if (length === 126) {
      if (at + 2 > buffer.length) break;
      length = buffer.readUInt16BE(at);
      at += 2;
    } else if (length === 127) {
      if (at + 8 > buffer.length) break;
      length = Number(buffer.readBigUInt64BE(at));
      at += 8;
    }
    const masked = (second & 0x80) !== 0;
    let mask: Buffer | null = null;
    if (masked) {
      if (at + 4 > buffer.length) break;
      mask = buffer.subarray(at, at + 4);
      at += 4;
    }
    if (at + length > buffer.length) break;
    const payload = Buffer.from(buffer.subarray(at, at + length));
    if (mask !== null) {
      for (let i = 0; i < payload.length; i += 1) {
        payload[i] = payload[i]! ^ mask[i % 4]!;
      }
    }
    frames.push({ opcode, payload });
    offset = at + length;
    if (!fin) {
      // The protocol only sends whole text frames; a fragmented one is torn.
      return { frames: [], rest: buffer.subarray(offset) };
    }
  }
  return { frames, rest: buffer.subarray(offset) };
}

function encodeFrame(opcode: number, payload: Buffer): Buffer {
  const length = payload.length;
  let header: Buffer;
  if (length < 126) {
    header = Buffer.alloc(2);
    header[1] = length;
  } else if (length < 65536) {
    header = Buffer.alloc(4);
    header[1] = 126;
    header.writeUInt16BE(length, 2);
  } else {
    header = Buffer.alloc(10);
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(length), 2);
  }
  header[0] = 0x80 | opcode;
  return Buffer.concat([header, payload]);
}

const CLOSE_MESSAGES: Record<number, string> = {
  1002: "protocol error",
  1009: "frame too large",
};

/**
 * Complete the handshake and return a connection, or null when the request is
 * not a valid upgrade (the socket is destroyed).
 */
export function acceptWebSocket(
  request: IncomingMessage,
  socket: Duplex,
  device: string,
): WebSocket | null {
  const key = request.headers["sec-websocket-key"];
  if (typeof key !== "string" || key.length === 0) {
    socket.destroy();
    return null;
  }
  const accept = createHash("sha1").update(`${key}${GUID}`).digest("base64");
  socket.write(
    "HTTP/1.1 101 Switching Protocols\r\n" +
      "Upgrade: websocket\r\n" +
      "Connection: Upgrade\r\n" +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
  );

  let closed = false;
  const connection: WebSocket = {
    device,
    closed: false,
    send(text: string): void {
      if (closed) return;
      socket.write(encodeFrame(OP_TEXT, Buffer.from(text, "utf8")));
    },
    sendBinary(bytes: Buffer): void {
      if (closed) return;
      socket.write(encodeFrame(OP_BINARY, bytes));
    },
    close(code = 1000, reason = ""): void {
      if (closed) return;
      let payload = Buffer.alloc(0);
      if (code !== 1000 || reason.length > 0) {
        payload = Buffer.alloc(2 + Buffer.byteLength(reason));
        payload.writeUInt16BE(code, 0);
        payload.write(reason, 2);
      }
      socket.write(encodeFrame(OP_CLOSE, payload));
      finish(code, reason);
    },
    onMessage: () => {},
    onBinary: () => connection.close(1003, "text frames only"),
    onActivity: () => {},
    onClose: () => {},
  };

  const finish = (code: number, reason: string) => {
    if (closed) return;
    closed = true;
    (connection as { closed: boolean }).closed = true;
    try {
      socket.end();
    } catch {
      /* already gone */
    }
    connection.onClose();
    void code;
    void reason;
  };

  let buffer: Buffer = Buffer.alloc(0);
  socket.on("data", (chunk: Buffer) => {
    buffer = Buffer.concat([buffer, chunk]);
    const parsed = parseFrames(buffer);
    buffer = parsed.rest;
    for (const frame of parsed.frames) {
      switch (frame.opcode) {
        case OP_TEXT: {
          if (frame.payload.length > MAX_FRAME_BYTES) {
            connection.send(JSON.stringify({ t: "error", code: "too_large", message: "frame too large" }));
            connection.close(1009, "frame too large");
            return;
          }
          connection.onActivity();
          connection.onMessage(frame.payload.toString("utf8"));
          break;
        }
        case OP_BINARY: {
          if (frame.payload.length > MAX_FRAME_BYTES) {
            connection.close(1009, "frame too large");
            return;
          }
          connection.onActivity();
          connection.onBinary(frame.payload);
          break;
        }
        case OP_PING:
          connection.onActivity();
          if (!closed) socket.write(encodeFrame(OP_PONG, frame.payload));
          break;
        case OP_PONG:
          connection.onActivity();
          break;
        case OP_CLOSE: {
          const code = frame.payload.length >= 2 ? frame.payload.readUInt16BE(0) : 1000;
          const reason =
            frame.payload.length > 2 ? frame.payload.subarray(2).toString("utf8") : "";
          if (!closed) socket.write(encodeFrame(OP_CLOSE, frame.payload.subarray(0, 2)));
          finish(code, reason || CLOSE_MESSAGES[code] || "");
          return;
        }
        default:
          // Binary frames are not part of the protocol.
          connection.close(1003, "text frames only");
          return;
      }
    }
  });
  socket.on("error", () => finish(1006, "socket error"));
  socket.on("close", () => finish(1000, "socket closed"));
  socket.on("end", () => finish(1000, "socket ended"));
  return connection;
}
