// The device room over the pairing identity: one live host socket per device,
// client multiplexing by connId, binary frames, relay control errors, durable
// nudges, sidecars — authorized by group membership.

import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { addMember, deviceRow, ensureGroup, openDatabase, upsertDevice } from "../src/db.ts";
import {
  decodeDeviceFrame,
  encodeDeviceFrame,
  enqueueNudge,
  pendingNudges,
  RELAY_KIND,
  type DeviceFrameHeader,
  NUDGE_CAP,
  NUDGE_KIND,
} from "../src/device-room.ts";
import { createRelay, type Relay } from "../src/server.ts";
import { newDevice, relayJwt, type TestDevice } from "./device.ts";

const RELAY = "relay";
const GROUP = "ab".repeat(16);
const NOW = 1_700_000_000;

interface Ctx {
  relay: Relay;
  base: string;
  now: { value: number };
  a: TestDevice; // the room's own device (host)
  b: TestDevice; // paired client
  c: TestDevice; // unpaired outsider
}

async function context(): Promise<Ctx> {
  const db = openDatabase(":memory:");
  const now = { value: NOW };
  const a = newDevice();
  const b = newDevice();
  const c = newDevice();
  for (const device of [a, b, c]) {
    upsertDevice(
      db,
      { id: device.deviceId, signPub: device.signPub, kexPub: device.kexPub },
      now.value,
    );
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

function roomUrl(ctx: Ctx, caller: TestDevice, target: TestDevice, role: string, connId?: string, nudgeAck = false): string {
  const base = ctx.base.replace(/^http/, "ws");
  const conn = connId === undefined ? "" : `&connId=${encodeURIComponent(connId)}`;
  const ack = nudgeAck ? "&nudgeAck=1" : "";
  return `${base}/device/${target.deviceId}/ws?role=${role}${conn}${ack}&token=${encodeURIComponent(token(ctx, caller))}`;
}

interface Frame {
  header: DeviceFrameHeader;
  payload: string;
}

interface Client {
  send(header: DeviceFrameHeader, payload?: string): void;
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
      reject: (error: Error) => void;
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
      const bytes = Buffer.from(event.data as ArrayBuffer);
      const { header, payload } = decodeDeviceFrame(bytes);
      queue.push({ header, payload: payload.toString("utf8") });
      flush();
    });
    socket.addEventListener("open", () => {
      resolve({
        send(header, payload = "") {
          socket.send(encodeDeviceFrame(header, Buffer.from(payload, "utf8")));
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
              rej(new Error("timed out waiting for a frame"));
            }, timeoutMs);
            waiters.push({ predicate, resolve: res, reject: rej, timer });
          });
        },
        close() {
          socket.close();
        },
      });
    });
    socket.addEventListener("error", () => reject(new Error("socket failed to open")));
  });
}

/** The upgrade the relay must refuse (wrong role, unknown device, outsider). */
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

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** No frame arriving within `ms`; used to prove a control frame was NOT sent. */
async function quiet(client: Client, ms = 250): Promise<boolean> {
  try {
    await client.next(() => true, ms);
    return false;
  } catch {
    return true;
  }
}

function relayError(frame: Frame): string {
  return (JSON.parse(frame.payload) as { error: string }).error;
}

describe("device room authorization", () => {
  it("requires the room's own device for the host role", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    await refused(roomUrl(ctx, ctx.b, ctx.a, "host"));
  });

  it("refuses a client that shares no group with the room", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    await refused(roomUrl(ctx, ctx.c, ctx.a, "client", "c-1"));
  });

  it("refuses an unknown device room and an unauthenticated dial", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const base = ctx.base.replace(/^http/, "ws");
    const ghost = newDevice();
    await refused(`${base}/device/${ghost.deviceId}/ws?role=host&token=${encodeURIComponent(token(ctx, ctx.a))}`);
    await refused(`${base}/device/${ctx.a.deviceId}/ws?role=client&connId=c-1`);
  });
});

describe("device room frames", () => {
  it("routes a client frame to the host, stamping from and fromDevice", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const host = await open(roomUrl(ctx, ctx.a, ctx.a, "host"));
    const guest = await open(roomUrl(ctx, ctx.b, ctx.a, "client", "conn-1"));
    guest.send({ s: "stream-1", k: "rpc" }, JSON.stringify({ hello: 1 }));
    const frame = await host.next((f) => f.header.s === "stream-1");
    assert.equal(frame.header.k, "rpc");
    assert.equal(frame.header.from, "conn-1");
    assert.equal(frame.header.fromDevice, ctx.b.deviceId);
    assert.equal(frame.header.to, undefined);
    assert.deepEqual(JSON.parse(frame.payload), { hello: 1 });
    guest.close();
    host.close();
  });

  it("routes host frames by `to` and strips the routing keys", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const host = await open(roomUrl(ctx, ctx.a, ctx.a, "host"));
    const guest = await open(roomUrl(ctx, ctx.b, ctx.a, "client", "conn-1"));
    host.send({ s: "stream-1", k: "rpc", to: "conn-1" }, JSON.stringify({ reply: true }));
    const frame = await guest.next((f) => f.header.s === "stream-1");
    assert.equal(frame.header.k, "rpc");
    assert.equal(frame.header.to, undefined);
    assert.equal(frame.header.from, undefined);
    assert.deepEqual(JSON.parse(frame.payload), { reply: true });

    host.send({ s: "stream-2", k: "rpc", to: "no-such-client" }, "{}");
    const gone = await host.next((f) => f.header.k === RELAY_KIND && f.header.to === "no-such-client");
    assert.equal(relayError(gone), "client_gone");

    guest.close();
    host.close();
  });

  it("bounces host_offline to a client while no host is connected", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const guest = await open(roomUrl(ctx, ctx.b, ctx.a, "client", "conn-1"));
    guest.send({ s: "stream-1", k: "rpc" }, "{}");
    const frame = await guest.next((f) => f.header.k === RELAY_KIND);
    assert.equal(frame.header.s, "stream-1");
    assert.equal(relayError(frame), "host_offline");
    guest.close();
  });

  it("tells the host when a client goes away, and clients when the host closes", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const host = await open(roomUrl(ctx, ctx.a, ctx.a, "host"));
    const guest = await open(roomUrl(ctx, ctx.b, ctx.a, "client", "conn-1"));
    guest.close();
    const closed = await host.next((f) => f.header.k === RELAY_KIND && f.header.from === "conn-1");
    assert.equal(relayError(closed), "client_closed");

    const second = await open(roomUrl(ctx, ctx.b, ctx.a, "client", "conn-2"));
    host.close();
    const hostClosed = await second.next((f) => f.header.k === RELAY_KIND);
    assert.equal(relayError(hostClosed), "host_closed");
    second.close();
  });

  it("lets a new host supersede its predecessor without dropping clients", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const first = await open(roomUrl(ctx, ctx.a, ctx.a, "host"));
    const guest = await open(roomUrl(ctx, ctx.b, ctx.a, "client", "conn-1"));
    const second = await open(roomUrl(ctx, ctx.a, ctx.a, "host"));
    // The predecessor was closed as superseded; the client was not told the host went away.
    assert.equal(await quiet(guest), true, "a supersede must not reach clients as host_closed");
    guest.send({ s: "stream-1", k: "rpc" }, "after-supersede");
    const frame = await second.next((f) => f.header.s === "stream-1");
    assert.equal(frame.payload, "after-supersede");
    void first;
    guest.close();
    second.close();
  });
});

describe("device room status and sidecars", () => {
  it("reports host connectivity to paired devices only", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const url = (device: TestDevice) => `${ctx.base}/device/${ctx.a.deviceId}/status`;
    const before = await fetch(url(ctx.b), {
      headers: { authorization: `Bearer ${token(ctx, ctx.b)}` },
    });
    assert.equal(before.status, 200);
    assert.deepEqual(await before.json(), { hostConnected: false, hostSockets: 0 });

    const outsider = await fetch(url(ctx.c), {
      headers: { authorization: `Bearer ${token(ctx, ctx.c)}` },
    });
    assert.equal(outsider.status, 403);

    const host = await open(roomUrl(ctx, ctx.a, ctx.a, "host"));
    const live = await fetch(url(ctx.b), {
      headers: { authorization: `Bearer ${token(ctx, ctx.b)}` },
    });
    assert.deepEqual(await live.json(), { hostConnected: true, hostSockets: 1 });
    host.close();
  });

  it("stores host-published sidecars; only the device writes, members read", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const url = `${ctx.base}/device/${ctx.a.deviceId}/sidecar/repos`;
    const published = await fetch(url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token(ctx, ctx.a)}`,
      },
      body: JSON.stringify({ repos: [{ name: "zeron" }] }),
    });
    assert.equal(published.status, 200);

    const read = await fetch(url, {
      headers: { authorization: `Bearer ${token(ctx, ctx.b)}` },
    });
    assert.equal(read.status, 200);
    assert.deepEqual(await read.json(), { repos: [{ name: "zeron" }] });

    const foreign = await fetch(url, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token(ctx, ctx.b)}`,
      },
      body: JSON.stringify({ repos: [] }),
    });
    assert.equal(foreign.status, 403);

    const missing = await fetch(`${ctx.base}/device/${ctx.a.deviceId}/sidecar/absent`, {
      headers: { authorization: `Bearer ${token(ctx, ctx.b)}` },
    });
    assert.equal(missing.status, 404);
  });

  it("claims only the room's own device", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const url = `${ctx.base}/device/${ctx.a.deviceId}/claim`;
    const self = await fetch(url, {
      method: "POST",
      headers: { authorization: `Bearer ${token(ctx, ctx.a)}` },
    });
    assert.equal(self.status, 200);
    const other = await fetch(url, {
      method: "POST",
      headers: { authorization: `Bearer ${token(ctx, ctx.b)}` },
    });
    assert.equal(other.status, 403);
    assert.ok(deviceRow(ctx.relay.db, ctx.a.deviceId));
  });
});

describe("durable nudges", () => {
  it("queues while the host is offline and replays on join, ACKed once", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const nudge = `${ctx.base}/device/${ctx.a.deviceId}/nudge`;
    const post = await fetch(nudge, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token(ctx, ctx.b)}`,
      },
      body: JSON.stringify({ chatId: "chat-1" }),
    });
    assert.equal(post.status, 200);
    assert.deepEqual(await post.json(), { delivered: false, queued: true });

    const host = await open(roomUrl(ctx, ctx.a, ctx.a, "host", undefined, true));
    const frame = await host.next((f) => f.header.k === NUDGE_KIND);
    assert.equal(frame.header.s, "chat-1");
    const payload = JSON.parse(frame.payload) as { chatId: string; token: string };
    assert.equal(payload.chatId, "chat-1");
    host.send({ s: "chat-1", k: "nudgeAck" }, JSON.stringify({ chatId: payload.chatId, token: payload.token }));
    await sleep(50);
    assert.equal(pendingNudges(ctx.relay.db, ctx.a.deviceId).length, 0, "the ACK retired the receipt");

    // A second wake is delivered live.
    const again = await fetch(nudge, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token(ctx, ctx.b)}`,
      },
      body: JSON.stringify({ chatId: "chat-2" }),
    });
    assert.equal(again.status, 200);
    assert.deepEqual(await again.json(), { delivered: true, queued: true });
    const live = await host.next((f) => f.header.k === NUDGE_KIND && f.header.s === "chat-2");
    assert.equal(JSON.parse(live.payload).chatId, "chat-2");
    host.close();
  });

  it("rejects bad chat ids and refuses outsiders", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    const nudge = `${ctx.base}/device/${ctx.a.deviceId}/nudge`;
    const bad = await fetch(nudge, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token(ctx, ctx.b)}`,
      },
      body: JSON.stringify({ chatId: "../etc" }),
    });
    assert.equal(bad.status, 400);
    const outsider = await fetch(nudge, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${token(ctx, ctx.c)}`,
      },
      body: JSON.stringify({ chatId: "chat-1" }),
    });
    assert.equal(outsider.status, 403);
  });

  it("leaves a wildcard receipt when the queue is full instead of dropping silently", async (t) => {
    const ctx = await context();
    t.after(() => ctx.relay.close());
    for (let i = 0; i < NUDGE_CAP; i += 1) {
      assert.equal(enqueueNudge(ctx.relay.db, ctx.a.deviceId, `chat-${i}`), true);
    }
    assert.equal(enqueueNudge(ctx.relay.db, ctx.a.deviceId, "one-too-many"), false);
    const pending = pendingNudges(ctx.relay.db, ctx.a.deviceId);
    assert.equal(pending[0]!.chat_id, "*", "the wildcard receipt heads the page");
  });
});
