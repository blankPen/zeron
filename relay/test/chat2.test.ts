// The chat2 session room over the pairing identity: a group-owned opaque log,
// client-built checkpoints, sidecars, and the unchanged Workers wire protocol.

import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { addMember, ensureGroup, openDatabase, upsertDevice } from "../src/db.ts";
import { decodeFrame, encodeFrame, FRAME, type Frame, type FrameType } from "../src/chat-frames.ts";
import { roomRow } from "../src/chat-log.ts";
import { createRelay, type Relay } from "../src/server.ts";
import { newDevice, relayJwt, type TestDevice } from "./device.ts";

const RELAY = "relay";
const GROUP = "ab".repeat(16);
const NOW = 1_700_000_000;

interface Ctx {
  relay: Relay;
  base: string;
  now: { value: number };
  a: TestDevice;
  b: TestDevice;
  c: TestDevice; // an unpaired outsider
}

async function context(): Promise<Ctx> {
  const db = openDatabase(":memory:");
  const now = { value: NOW };
  const a = newDevice();
  const b = newDevice();
  const c = newDevice();
  for (const device of [a, b, c]) {
    upsertDevice(db, { id: device.deviceId, signPub: device.signPub, kexPub: device.kexPub }, now.value);
  }
  ensureGroup(db, GROUP, now.value);
  addMember(db, GROUP, a.deviceId, now.value);
  addMember(db, GROUP, b.deviceId, now.value);
  const relay = createRelay({ db, now: () => now.value });
  const base = await relay.listen();
  return { relay, base, now, a, b, c };
}

function token(ctx: Ctx, device: TestDevice): string {
  return relayJwt(device, RELAY, ctx.now.value);
}

function httpUrl(ctx: Ctx, chatId: string, route: string, query = ""): string {
  return `${ctx.base}/chat2/${encodeURIComponent(chatId)}${route}${query}`;
}

function wsUrl(ctx: Ctx, chatId: string, device: TestDevice): string {
  const base = ctx.base.replace(/^http/, "ws");
  return `${base}/chat2/${encodeURIComponent(chatId)}/ws?token=${encodeURIComponent(token(ctx, device))}&device=${encodeURIComponent(device.deviceId)}`;
}

interface Client {
  socket: WebSocket;
  send(type: FrameType, header: Record<string, unknown>, payload?: Buffer): void;
  next(predicate?: (frame: Frame) => boolean, timeoutMs?: number): Promise<Frame>;
  close(): void;
}

function open(url: string): Promise<Client> {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    socket.binaryType = "arraybuffer";
    const queue: Frame[] = [];
    const waiters: {
      predicate: (frame: Frame) => boolean;
      resolve: (frame: Frame) => void;
      timer: ReturnType<typeof setTimeout>;
    }[] = [];
    const flush = () => {
      for (let i = 0; i < queue.length; i += 1) {
        const frame = queue[i]!;
        const index = waiters.findIndex((w) => w.predicate(frame));
        if (index < 0) continue;
        const waiter = waiters.splice(index, 1)[0]!;
        clearTimeout(waiter.timer);
        queue.splice(i, 1);
        i -= 1;
        waiter.resolve(frame);
      }
    };
    socket.addEventListener("message", (event: MessageEvent) => {
      const frame = decodeFrame(Buffer.from(event.data as ArrayBuffer));
      if (frame !== undefined) queue.push(frame);
      flush();
    });
    socket.addEventListener("open", () => {
      resolve({
        socket,
        send(type, header, payload = Buffer.alloc(0)) {
          socket.send(encodeFrame(type, header, payload));
        },
        next(predicate = () => true, timeoutMs = 3_000) {
          const ready = queue.find(predicate);
          if (ready !== undefined) {
            queue.splice(queue.indexOf(ready), 1);
            return Promise.resolve(ready);
          }
          return new Promise<Frame>((res, rej) => {
            const timer = setTimeout(() => {
              const index = waiters.findIndex((w) => w.timer === timer);
              if (index >= 0) waiters.splice(index, 1);
              rej(new Error("timed out waiting for a chat frame"));
            }, timeoutMs);
            waiters.push({ predicate, resolve: res, timer });
          });
        },
        close() {
          socket.close();
        },
      });
    });
    socket.addEventListener("error", () => reject(new Error("chat socket failed to open")));
  });
}

function refused(url: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    socket.addEventListener("error", () => resolve());
    socket.addEventListener("open", () => {
      socket.close();
      reject(new Error("dial unexpectedly opened"));
    });
  });
}

async function fetchJson(ctx: Ctx, device: TestDevice, url: string, init: RequestInit = {}) {
  return fetch(url, {
    ...init,
    headers: {
      authorization: `Bearer ${token(ctx, device)}`,
      ...(init.headers as Record<string, string> | undefined),
    },
  });
}

/** The length-prefixed frames of a `GET /rows` body. */
function framesOf(body: Buffer): Frame[] {
  const frames: Frame[] = [];
  let at = 0;
  while (at + 4 <= body.length) {
    const length = body.readUInt32LE(at);
    const frame = decodeFrame(body.subarray(at + 4, at + 4 + length));
    if (frame !== undefined) frames.push(frame);
    at += 4 + length;
  }
  return frames;
}

describe("chat2 authorization and claim", () => {
  it("claims a chat for the first paired device's group and refuses outsiders", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const stranger = await fetchJson(ctx, ctx.c, httpUrl(ctx, "chat-1", "/rows", "?after=0"));
    assert.equal(stranger.status, 403);

    const claim = await fetchJson(ctx, ctx.a, httpUrl(ctx, "chat-1", "/rows", "?after=0"));
    assert.equal(claim.status, 200);
    assert.equal(roomRow(ctx.relay.db, "chat-1")?.group_id, GROUP);
    assert.equal(roomRow(ctx.relay.db, "chat-1")?.claimed_by, ctx.a.deviceId);

    const peer = await fetchJson(ctx, ctx.b, httpUrl(ctx, "chat-1", "/rows", "?after=0"));
    assert.equal(peer.status, 200);
    await refused(wsUrl(ctx, "chat-1", ctx.c));
  });

  it("answers a socket hello with state, and never advertises the relay layer", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const client = await open(wsUrl(ctx, "chat-1", ctx.a));
    client.send(FRAME.hello, { device: ctx.a.deviceId, relay: 1 });
    const state = await client.next((f) => f.type === FRAME.state);
    assert.equal(state.header.headSeq, 0);
    assert.equal(state.header.relay, undefined, "the relay layer is off");
    assert.equal(state.payload.length, 0);
    client.send(FRAME.announce, {});
    const refusedLayer = await client.next((f) => f.type === FRAME.error);
    assert.equal(refusedLayer.header.code, "bad_frame");
    client.close();
  });
});

describe("chat2 log relay", () => {
  it("acks a socket push and relays the row to a peer, then backfills", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const a = await open(wsUrl(ctx, "chat-1", ctx.a));
    const b = await open(wsUrl(ctx, "chat-1", ctx.b));
    a.send(FRAME.hello, { device: ctx.a.deviceId });
    b.send(FRAME.hello, { device: ctx.b.deviceId });
    await a.next((f) => f.type === FRAME.state);
    await b.next((f) => f.type === FRAME.state);

    a.send(FRAME.push, { batchId: "b-1" }, Buffer.from("op-1"));
    const ack = await a.next((f) => f.type === FRAME.ack);
    assert.deepEqual(ack.header, { batchId: "b-1", seq: 1, dup: false });
    const live = await b.next((f) => f.type === FRAME.row);
    assert.deepEqual(live.header, { seq: 1, device: ctx.a.deviceId, batchId: "b-1" });
    assert.equal(live.payload.toString(), "op-1");

    // A replay acks the original seq and appends nothing.
    a.send(FRAME.push, { batchId: "b-1" }, Buffer.from("op-1"));
    const replay = await a.next((f) => f.type === FRAME.ack);
    assert.equal(replay.header.seq, 1);
    assert.equal(replay.header.dup, true);

    b.send(FRAME.rowsReq, { after: 0 });
    const row = await b.next((f) => f.type === FRAME.row);
    assert.equal(row.header.seq, 1);
    const done = await b.next((f) => f.type === FRAME.rowsDone);
    assert.equal(done.header.headSeq, 1);

    a.send(FRAME.probe, {});
    const probe = await a.next((f) => f.type === FRAME.probeOk);
    assert.equal(probe.header.headSeq, 1);

    const rows = ctx.relay.db
      .prepare("SELECT COUNT(*) AS n FROM chat_row WHERE chat_id = ?")
      .get("chat-1") as { n: number };
    assert.equal(rows.n, 1, "the replay did not append");
    a.close();
    b.close();
  });

  it("pushes and pulls over plain HTTP, relaying to live sockets", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const observer = await open(wsUrl(ctx, "chat-1", ctx.b));
    observer.send(FRAME.hello, { device: ctx.b.deviceId });
    await observer.next((f) => f.type === FRAME.state);

    const push = await fetchJson(ctx, ctx.a, httpUrl(ctx, "chat-1", "/rows", "?batchId=b-http&device=d"), {
      method: "POST",
      body: Buffer.from("http-op"),
    });
    assert.equal(push.status, 200);
    assert.deepEqual(await push.json(), { batchId: "b-http", seq: 1, dup: false });
    const relayed = await observer.next((f) => f.type === FRAME.row);
    assert.equal(relayed.payload.toString(), "http-op");

    const pull = await fetchJson(ctx, ctx.a, httpUrl(ctx, "chat-1", "/rows", "?after=0&device=d"));
    assert.equal(pull.status, 200);
    const frames = framesOf(Buffer.from(await pull.arrayBuffer()));
    assert.deepEqual(
      frames.map((f) => f.type),
      [FRAME.state, FRAME.row, FRAME.rowsDone],
    );
    assert.equal(frames[1]!.payload.toString(), "http-op");
    assert.equal(frames[2]!.header.headSeq, 1);

    const bad = await fetchJson(ctx, ctx.a, httpUrl(ctx, "chat-1", "/rows", "?batchId="), {
      method: "POST",
      body: Buffer.alloc(0),
    });
    assert.equal(bad.status, 400);
    observer.close();
  });

  it("stores a sealed row verbatim: the relay never sees what it holds", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());

    // What a paired device sends: the group's key has sealed the row.
    const sealed = Buffer.from([0x01, ...Buffer.alloc(12, 7), ...Buffer.alloc(16, 9), 0xaa, 0xbb]);
    const push = await fetchJson(ctx, ctx.a, httpUrl(ctx, "chat-1", "/rows", "?batchId=b-sealed&device=d"), {
      method: "POST",
      body: sealed,
    });
    assert.equal(push.status, 200);

    // The room hands back exactly those bytes: it stores what it is given
    // and never interprets it.
    const pull = await fetchJson(ctx, ctx.b, httpUrl(ctx, "chat-1", "/rows", "?after=0&device=d"));
    assert.equal(pull.status, 200);
    const frames = framesOf(Buffer.from(await pull.arrayBuffer()));
    const row = frames.find((f) => f.type === FRAME.row);
    assert.ok(row, "the sealed row is there");
    assert.deepEqual(row.payload, sealed, "the relay returned the ciphertext verbatim");
  });

  it("relays presence beats without storing them", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const a = await open(wsUrl(ctx, "chat-1", ctx.a));
    const b = await open(wsUrl(ctx, "chat-1", ctx.b));
    a.send(FRAME.hello, { device: ctx.a.deviceId });
    b.send(FRAME.hello, { device: ctx.b.deviceId });
    await a.next((f) => f.type === FRAME.state);
    await b.next((f) => f.type === FRAME.state);
    b.send(FRAME.presence, { at: 5 }, Buffer.from("cursor"));
    const beat = await a.next((f) => f.type === FRAME.presence);
    assert.equal(beat.header.device, ctx.b.deviceId);
    assert.equal(beat.payload.toString(), "cursor");
    a.close();
    b.close();
  });
});

describe("chat2 checkpoints", () => {
  it("commits a checkpoint, prunes covered rows, and serves it range-resumable", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const chatId = "chat-1";
    await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/rows", "?batchId=b-1"), {
      method: "POST",
      body: Buffer.from("op-1"),
    });
    const frontier = Buffer.from([1, 2, 3]);
    const posted = await fetchJson(
      ctx,
      ctx.a,
      httpUrl(ctx, chatId, "/checkpoint", "?seqCovered=1"),
      {
        method: "POST",
        headers: { "x-chat2-frontier": frontier.toString("base64") },
        body: Buffer.from("snapshot-bytes"),
      },
    );
    assert.equal(posted.status, 200);
    assert.deepEqual(await posted.json(), { ok: true, seqFloor: 1, pruned: 1 });

    const got = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint"));
    assert.equal(got.status, 200);
    assert.equal(got.headers.get("x-chat2-checkpoint-seq"), "1");
    assert.equal(got.headers.get("accept-ranges"), "bytes");
    assert.equal(Buffer.from(await got.arrayBuffer()).toString(), "snapshot-bytes");

    const tail = await fetch(ctx.base + `/chat2/${chatId}/checkpoint`, {
      headers: {
        authorization: `Bearer ${token(ctx, ctx.a)}`,
        range: "bytes=5-",
      },
    });
    assert.equal(tail.status, 206);
    assert.equal(tail.headers.get("content-range"), "bytes 5-13/14");
    assert.equal(Buffer.from(await tail.arrayBuffer()).toString(), "hot-bytes");

    const pull = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/rows", "?after=0&device=d"));
    const frames = framesOf(Buffer.from(await pull.arrayBuffer()));
    assert.equal(frames[0]!.type, FRAME.state);
    assert.equal(frames[0]!.header.seqFloor, 1);
    assert.equal(frames[0]!.payload.toString("hex"), "010203");
    assert.deepEqual(frames.slice(1).map((f) => f.type), [FRAME.rowsDone]);
    assert.equal(frames[1]!.header.headSeq, 1);
  });

  it("refuses a floor regression, a checkpoint ahead of the head, and an empty frontier", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const chatId = "chat-1";
    await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/rows", "?batchId=b-1"), {
      method: "POST",
      body: Buffer.from("op-1"),
    });
    const ahead = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint", "?seqCovered=9"), {
      method: "POST",
      headers: { "x-chat2-frontier": Buffer.from([1]).toString("base64") },
      body: Buffer.from("snapshot"),
    });
    assert.equal(ahead.status, 409);
    assert.deepEqual(await ahead.json(), { error: "ahead_of_head" });

    const empty = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint", "?seqCovered=1"), {
      method: "POST",
      headers: { "x-chat2-frontier": "" },
      body: Buffer.from("snapshot"),
    });
    assert.equal(empty.status, 400);
    assert.equal((await empty.json()).error, "bad_frontier");

    const first = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint", "?seqCovered=1"), {
      method: "POST",
      headers: { "x-chat2-frontier": Buffer.from([1]).toString("base64") },
      body: Buffer.from("snapshot"),
    });
    assert.equal(first.status, 200);
    const regression = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint", "?seqCovered=0"), {
      method: "POST",
      headers: { "x-chat2-frontier": Buffer.from([1]).toString("base64") },
      body: Buffer.from("older"),
    });
    assert.equal(regression.status, 409);
    assert.deepEqual(await regression.json(), { error: "floor_regression" });
  });

  it("accepts a checkpoint sent in parts and commits it whole by its size", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const chatId = "chat-1";
    const part1 = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint-part", "?offset=0"), {
      method: "POST",
      body: Buffer.from("abcdef"),
    });
    assert.equal(part1.status, 200);
    assert.deepEqual(await part1.json(), { ok: true, staged: 6 });

    const wrongOffset = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint-part", "?offset=3"), {
      method: "POST",
      body: Buffer.from("zz"),
    });
    assert.equal(wrongOffset.status, 409);

    const part2 = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint-part", "?offset=6"), {
      method: "POST",
      body: Buffer.from("ghij"),
    });
    assert.deepEqual(await part2.json(), { ok: true, staged: 10 });

    const commit = await fetchJson(
      ctx,
      ctx.a,
      httpUrl(ctx, chatId, "/checkpoint", "?seqCovered=0&staged=10"),
      {
        method: "POST",
        headers: { "x-chat2-frontier": Buffer.from([7]).toString("base64") },
      },
    );
    assert.equal(commit.status, 200);
    assert.deepEqual(await commit.json(), { ok: true, seqFloor: 0, pruned: 0 });

    const got = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/checkpoint"));
    assert.equal(Buffer.from(await got.arrayBuffer()).toString(), "abcdefghij");
  });
});

describe("chat2 sidecars and reset", () => {
  it("stores and serves the host-published tail and diff verbatim", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const chatId = "chat-1";
    const tail = Buffer.from(JSON.stringify({ messages: [1, 2] }));
    const put = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/tail"), {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: tail,
    });
    assert.equal(put.status, 200);
    assert.deepEqual(await put.json(), { ok: true, bytes: tail.length });

    const get = await fetchJson(ctx, ctx.b, httpUrl(ctx, chatId, "/tail"));
    assert.equal(get.status, 200);
    assert.equal(get.headers.get("content-type"), "application/json");
    assert.equal(Buffer.from(await get.arrayBuffer()).toString(), tail.toString());

    const diff = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/diff"), {
      method: "PUT",
      body: Buffer.from("diff --git a b"),
    });
    assert.equal(diff.status, 200);
    const diffGet = await fetchJson(ctx, ctx.b, httpUrl(ctx, chatId, "/diff"));
    assert.equal(Buffer.from(await diffGet.arrayBuffer()).toString(), "diff --git a b");

    const stranger = await fetchJson(ctx, ctx.c, httpUrl(ctx, chatId, "/tail"));
    assert.equal(stranger.status, 403);
  });

  it("resets a room and reports its stats", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const chatId = "chat-1";
    await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/rows", "?batchId=b-1"), {
      method: "POST",
      body: Buffer.from("op-1"),
    });
    const stats = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/stats"));
    const statsBody = await stats.json();
    assert.equal(statsBody.headSeq, 1);
    assert.equal(statsBody.rowCount, 1);
    assert.equal(statsBody.connectedSockets, 0);

    const reset = await fetchJson(ctx, ctx.a, httpUrl(ctx, chatId, "/reset"), { method: "POST" });
    assert.equal(reset.status, 200);
    assert.deepEqual(await reset.json(), { ok: true });
    assert.equal(roomRow(ctx.relay.db, chatId), undefined);
  });
});
