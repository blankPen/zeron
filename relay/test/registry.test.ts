// The registry room over the pairing identity: group-scoped rows, device-JWT
// authorization, and the unchanged Workers wire protocol.

import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import { openDatabase } from "../src/db.ts";
import { handlePairRequest, resetClaimLimiter, type PairContext } from "../src/pair-routes.ts";
import { createRelay, type Relay } from "../src/server.ts";
import { mintCode, newDevice, relayJwt, type TestDevice } from "./device.ts";

const RELAY = "relay";
const GROUP = "ab".repeat(16);
const OTHER_GROUP = "cd".repeat(16);
const NOW = 1_700_000_000;

interface Paired {
  relay: Relay;
  base: string;
  now: { value: number };
  a: TestDevice;
  b: TestDevice;
}

let current: Paired | undefined;

async function paired(): Promise<Paired> {
  const db = openDatabase(":memory:");
  resetClaimLimiter(db);
  const now = { value: NOW };
  const ctx: PairContext = { db, now: () => now.value };
  const a = newDevice();
  const b = newDevice();
  const code = mintCode(a, { groupId: GROUP, now: now.value });
  const claimed = handlePairRequest(ctx, {
    method: "POST",
    path: "/pair/claim",
    headers: {},
    body: {
      code,
      device_id: b.deviceId,
      sign_pub: b.signPub,
      kex_pub: b.kexPub,
    },
  });
  assert.equal(claimed.status, 202);
  const { claimId } = claimed.body as { claimId: string };
  const approved = handlePairRequest(ctx, {
    method: "POST",
    path: "/pair/approve",
    headers: { authorization: `Bearer ${relayJwt(a, RELAY, now.value)}` },
    body: { claim_id: claimId, group_id: GROUP },
  });
  assert.equal(approved.status, 200);

  const relay = createRelay({ db, now: () => now.value });
  const base = await relay.listen();
  return { relay, base, now, a, b };
}

before(async () => {
  current = await paired();
});

after(async () => {
  await current?.relay.close();
});

function token(device: TestDevice): string {
  return relayJwt(device, RELAY, current!.now.value);
}

function hlc(ms: number, counter: number, device: string): string {
  return `${String(ms).padStart(13, "0")}-${String(counter).padStart(6, "0")}-${device.slice(0, 8)}`;
}

function deviceUrl(device: TestDevice, group = GROUP): string {
  const base = current!.base.replace(/^http/, "ws");
  return `${base}/registry/${group}/ws?token=${encodeURIComponent(token(device))}`;
}

async function push(base: string, device: TestDevice, ops: unknown[], group = GROUP) {
  return fetch(`${base}/registry/${group}/push`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${token(device)}`,
    },
    body: JSON.stringify({ batch: `b-${Math.random().toString(36).slice(2)}`, ops }),
  });
}

interface Client {
  socket: WebSocket;
  next(predicate?: (frame: Record<string, unknown>) => boolean): Promise<Record<string, unknown>>;
  send(frame: unknown): void;
  close(): void;
}

function open(url: string): Promise<Client> {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(url);
    const queue: Record<string, unknown>[] = [];
    const waiters: { predicate: (f: Record<string, unknown>) => boolean; resolve: (f: Record<string, unknown>) => void }[] = [];
    const state = { opened: false };

    const flush = () => {
      for (let i = 0; i < queue.length; i += 1) {
        const frame = queue[i]!;
        const index = waiters.findIndex((w) => w.predicate(frame));
        if (index >= 0) {
          queue.splice(i, 1);
          i -= 1;
          waiters.splice(index, 1)[0]!.resolve(frame);
        }
      }
    };

    socket.addEventListener("message", (event: MessageEvent) => {
      queue.push(JSON.parse(String(event.data)) as Record<string, unknown>);
      flush();
    });
    socket.addEventListener("open", () => {
      state.opened = true;
      resolve({
        socket,
        next(predicate = () => true) {
          const existing = queue.find(predicate);
          if (existing !== undefined) {
            queue.splice(queue.indexOf(existing), 1);
            return Promise.resolve(existing);
          }
          return new Promise<Record<string, unknown>>((res, rej) => {
            waiters.push({ predicate, resolve: res });
            setTimeout(() => rej(new Error("timed out waiting for a frame")), 3_000);
          });
        },
        send(frame) {
          socket.send(JSON.stringify(frame));
        },
        close() {
          socket.close();
        },
      });
    });
    socket.addEventListener("error", () => {
      if (!state.opened) reject(new Error("websocket did not open"));
    });
  });
}

describe("registry room authorization", () => {
  it("refuses rows without a device token", async () => {
    const response = await fetch(`${current!.base}/registry/${GROUP}/rows`);
    assert.equal(response.status, 401);
  });

  it("refuses a device that is not a member of the group", async () => {
    const stranger = newDevice();
    // Registered nowhere — authentication fails outright.
    const response = await fetch(`${current!.base}/registry/${GROUP}/rows`, {
      headers: { authorization: `Bearer ${token(stranger)}` },
    });
    assert.equal(response.status, 401);

    // A paired device asking about somebody else's group gets a 403.
    const outsider = await fetch(`${current!.base}/registry/${OTHER_GROUP}/rows`, {
      headers: { authorization: `Bearer ${token(current!.a)}` },
    });
    assert.equal(outsider.status, 403);
  });

  it("refuses a malformed group id", async () => {
    const response = await fetch(`${current!.base}/registry/not-a-group/rows`, {
      headers: { authorization: `Bearer ${token(current!.a)}` },
    });
    assert.equal(response.status, 404);
  });

  it("refuses a socket when the device left the group", async () => {
    const a = newDevice();
    const b = newDevice();
    const db = openDatabase(":memory:");
    resetClaimLimiter(db);
    const now = { value: NOW };
    const ctx: PairContext = { db, now: () => now.value };
    const code = mintCode(a, { groupId: OTHER_GROUP, now: now.value });
    const claimed = handlePairRequest(ctx, {
      method: "POST",
      path: "/pair/claim",
      headers: {},
      body: { code, device_id: b.deviceId, sign_pub: b.signPub, kex_pub: b.kexPub },
    }) as { body: { claimId: string } };
    handlePairRequest(ctx, {
      method: "POST",
      path: "/pair/approve",
      headers: { authorization: `Bearer ${relayJwt(a, RELAY, now.value)}` },
      body: { claim_id: claimed.body.claimId, group_id: OTHER_GROUP },
    });
    // A revokes B.
    handlePairRequest(ctx, {
      method: "POST",
      path: "/pair/revoke",
      headers: { authorization: `Bearer ${relayJwt(a, RELAY, now.value)}` },
      body: { device_id: b.deviceId },
    });

    const relay = createRelay({ db, now: () => now.value });
    const base = await relay.listen();
    try {
      const url = `${base.replace(/^http/, "ws")}/registry/${OTHER_GROUP}/ws?token=${encodeURIComponent(
        relayJwt(b, RELAY, now.value),
      )}`;
      await assert.rejects(open(url), /did not open/);
    } finally {
      await relay.close();
    }
  });
});

describe("registry room protocol", () => {
  it("greets a member with its current state", async () => {
    const client = await open(deviceUrl(current!.a));
    client.send({ t: "hello", cursor: null, device: current!.a.deviceId });
    const state = await client.next((f) => f.t === "state");
    assert.equal(state.t, "state");
    assert.equal(state.full, true);
    assert.equal(state.seq, 0);
    assert.deepEqual(state.rows, []);
    assert.deepEqual(state.presence, {});
    client.close();
  });

  it("broadcasts merged rows to every member", async () => {
    const watcher = await open(deviceUrl(current!.a));
    watcher.send({ t: "hello", cursor: null });
    await watcher.next((f) => f.t === "state");

    const op = {
      kind: "chats",
      id: "c1",
      op: "upsert",
      hlc: hlc(NOW * 1000, 0, current!.b.deviceId),
      set: { title: "First chat", deviceId: current!.b.deviceId },
    };
    const response = await push(current!.base, current!.b, [op]);
    assert.equal(response.status, 200);
    const ack = (await response.json()) as { applied: number; seq: number };
    assert.equal(ack.applied, 1);
    assert.equal(ack.seq, 1);

    const rows = await watcher.next((f) => f.t === "rows");
    assert.equal(rows.seq, 1);
    const row = (rows.rows as { id: string; fields: Record<string, unknown> }[])[0]!;
    assert.equal(row.id, "c1");
    assert.equal(row.fields.title, "First chat");
    watcher.close();
  });

  it("keeps the newest field write (last-writer-wins)", async () => {
    const old = {
      kind: "chats",
      id: "c2",
      op: "upsert",
      hlc: hlc(NOW * 1000, 0, current!.a.deviceId),
      set: { title: "old" },
    };
    const fresh = {
      kind: "chats",
      id: "c2",
      op: "upsert",
      hlc: hlc(NOW * 1000 + 1, 0, current!.b.deviceId),
      set: { title: "new" },
    };
    assert.equal((await push(current!.base, current!.a, [old])).status, 200);
    assert.equal((await push(current!.base, current!.b, [fresh])).status, 200);

    // Replaying the older op changes nothing.
    const replay = await push(current!.base, current!.a, [old]);
    const ack = (await replay.json()) as { applied: number };
    assert.equal(ack.applied, 0, "a stale write is a no-op");

    const rows = (await (
      await fetch(`${current!.base}/registry/${GROUP}/rows`, {
        headers: { authorization: `Bearer ${token(current!.a)}` },
      })
    ).json()) as { seq: number; rows: { id: string; fields: { title: string } }[] };
    const row = rows.rows.find((r) => r.id === "c2")!;
    assert.equal(row.fields.title, "new");
  });

  it("rejects an invalid op without changing the room", async () => {
    const before = (
      (await (
        await fetch(`${current!.base}/registry/${GROUP}/rows`, {
          headers: { authorization: `Bearer ${token(current!.a)}` },
        })
      ).json()) as { seq: number }
    ).seq;

    const response = await push(current!.base, current!.a, [
      { kind: "chats", id: "bad id with spaces", op: "upsert", hlc: hlc(1, 0, "x"), set: { a: 1 } },
    ]);
    assert.equal(response.status, 400);
    const body = (await response.json()) as { code: string };
    assert.equal(body.code, "invalid_op");

    const after = (
      (await (
        await fetch(`${current!.base}/registry/${GROUP}/rows`, {
          headers: { authorization: `Bearer ${token(current!.a)}` },
        })
      ).json()) as { seq: number }
    ).seq;
    assert.equal(after, before, "a rejected batch is transactional");
  });

  it("resumes from a cursor without a full resync", async () => {
    const client = await open(deviceUrl(current!.b));
    const seqBefore = 2;
    client.send({ t: "hello", cursor: seqBefore });
    const state = await client.next((f) => f.t === "state");
    assert.equal(state.full, false);
    const rows = state.rows as { id: string; seq: number }[];
    assert.ok(rows.every((row) => row.seq > seqBefore), "only rows past the cursor");
    client.close();
  });

  it("answers a probe with the current head", async () => {
    const client = await open(deviceUrl(current!.a));
    client.send({ t: "probe" });
    const probe = await client.next((f) => f.t === "probe-ok");
    assert.equal(typeof probe.seq, "number");
    client.close();
  });

  it("reports an unknown frame instead of dropping the socket", async () => {
    const client = await open(deviceUrl(current!.a));
    client.send({ t: "hello", cursor: null });
    await client.next((f) => f.t === "state");
    client.send({ t: "nonsense" });
    const error = await client.next((f) => f.t === "error");
    assert.equal(error.code, "bad_frame");
    client.close();
  });

  it("relays presence between members", async () => {
    const first = await open(deviceUrl(current!.a));
    const second = await open(deviceUrl(current!.b));
    first.send({ t: "hello", cursor: null });
    await first.next((f) => f.t === "state");
    second.send({ t: "hello", cursor: null });
    await second.next((f) => f.t === "state");

    second.send({ t: "presence", at: 42 });
    const frame = await first.next((f) => f.t === "presence");
    assert.equal(frame.device, current!.b.deviceId);
    assert.equal(frame.at, 42);
    first.close();
    second.close();
  });
});
