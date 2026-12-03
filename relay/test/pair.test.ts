// Phase 1 protocol tests for the self-hosted relay: device auth and /pair/*.

import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import { openDatabase } from "../src/db.ts";
import {
  handlePairRequest,
  resetClaimLimiter,
  type PairContext,
  type Request,
  type Response,
} from "../src/pair-routes.ts";
import { createRelay } from "../src/server.ts";
import { mintCode, newDevice, relayJwt, type TestDevice } from "./device.ts";

const RELAY = "relay";
const G1 = "11".repeat(16);
const G2 = "22".repeat(16);
const G3 = "33".repeat(16);

interface Fixture {
  ctx: PairContext;
  now: { value: number };
  call(method: string, path: string, options?: { body?: unknown; token?: string; remote?: string }): Response;
  token(device: TestDevice): string;
}

function fixture(overrides: Partial<PairContext> = {}): Fixture {
  const db = openDatabase(":memory:");
  resetClaimLimiter(db);
  const now = { value: 1_700_000_000 };
  const ctx: PairContext = { db, now: () => now.value, ...overrides };
  const token = (device: TestDevice) => relayJwt(device, RELAY, now.value);
  return {
    ctx,
    now,
    token,
    call(method, path, options = {}) {
      const headers: Record<string, string | undefined> = {};
      if (options.token !== undefined) headers.authorization = `Bearer ${options.token}`;
      const request: Request = {
        method,
        path,
        headers,
        body: options.body,
        remote: options.remote,
      };
      return handlePairRequest(ctx, request);
    },
  };
}

/** A device's claim against `code`, as the client sends it. */
function claimBody(device: TestDevice, code: string, wrappedKey: unknown = { epk: "00", nonce: "00", ciphertext: "00" }) {
  return {
    code,
    device_id: device.deviceId,
    sign_pub: device.signPub,
    kex_pub: device.kexPub,
    name: `device-${device.deviceId.slice(0, 4)}`,
    wrapped_key: wrappedKey,
  };
}

function approveBody(claimId: string, groupId: string) {
  return { claim_id: claimId, group_id: groupId };
}

/** A pairs with B: A mints, B claims, A approves. Returns the group id. */
function pair(f: Fixture, a: TestDevice, b: TestDevice, groupId: string): string {
  const code = mintCode(a, { groupId, now: f.now.value });
  const claimed = f.call("POST", "/pair/claim", { body: claimBody(b, code) });
  assert.equal(claimed.status, 202, JSON.stringify(claimed.body));
  const claimId = (claimed.body as { claimId: string }).claimId;
  const approved = f.call("POST", "/pair/approve", {
    token: f.token(a),
    body: approveBody(claimId, groupId),
  });
  assert.equal(approved.status, 200, JSON.stringify(approved.body));
  return (approved.body as { groupId: string }).groupId;
}

describe("relay health", () => {
  it("answers over HTTP", async () => {
    const relay = createRelay();
    const base = await relay.listen();
    try {
      const response = await fetch(`${base}/health`);
      assert.equal(response.status, 200);
      assert.deepEqual(await response.json(), { ok: true, service: "zeron-relay" });
      assert.equal((await fetch(`${base}/nope`)).status, 404);
    } finally {
      await relay.close();
    }
  });
});

describe("device auth", () => {
  it("rejects requests without a token", () => {
    const f = fixture();
    assert.equal(f.call("GET", "/pair/pending").status, 401);
    assert.equal(f.call("GET", "/pair/peers").status, 401);
  });

  it("rejects a token from an unregistered device", () => {
    const f = fixture();
    const stranger = newDevice();
    assert.equal(f.call("GET", "/pair/peers", { token: f.token(stranger) }).status, 401);
  });

  it("rejects a token signed for another audience or past its expiry", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    pair(f, a, b, G1);

    assert.equal(f.call("GET", "/pair/peers", { token: relayJwt(a, "someone", f.now.value) }).status, 401);
    assert.equal(f.call("GET", "/pair/peers", { token: relayJwt(a, RELAY, f.now.value, 1) }).status, 200);
    // A device cannot mint a long-lived token.
    assert.equal(
      f.call("GET", "/pair/peers", { token: relayJwt(a, RELAY, f.now.value, 3_600) }).status,
      401,
    );

    const token = f.token(a);
    f.now.value += 10_000;
    assert.equal(f.call("GET", "/pair/peers", { token }).status, 401);
  });

  it("rejects a token whose signature does not cover its claims", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    pair(f, a, b, G1);

    const token = f.token(a);
    const [header, , signature] = token.split(".");
    const forged = Buffer.from(
      JSON.stringify({ sub: "f".repeat(32), aud: RELAY, exp: f.now.value + 60 }),
    )
      .toString("base64")
      .replace(/\+/g, "-")
      .replace(/\//g, "_")
      .replace(/=+$/, "");
    assert.equal(
      f.call("GET", "/pair/peers", { token: `${header}.${forged}.${signature}` }).status,
      401,
    );
  });
});

describe("pairing a second device", () => {
  it("walks claim → pending → approve → peers", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });

    const claimed = f.call("POST", "/pair/claim", { body: claimBody(b, code) });
    assert.equal(claimed.status, 202);
    const { claimId } = claimed.body as { claimId: string };
    assert.match(claimId, /^[0-9a-f]{16}$/);

    // B is not a member yet.
    assert.equal((f.call("GET", "/pair/peers", { token: f.token(b) }).body as { peers: unknown[] }).peers.length, 0);

    const pending = f.call("GET", "/pair/pending", { token: f.token(a) });
    assert.equal(pending.status, 200);
    const claims = (pending.body as { claims: Record<string, unknown>[] }).claims;
    assert.equal(claims.length, 1);
    assert.equal(claims[0]!.claimId, claimId);
    assert.equal(claims[0]!.deviceId, b.deviceId);
    assert.equal(claims[0]!.kexPub, b.kexPub);
    assert.equal(claims[0]!.groupId, G1);
    assert.deepEqual(claims[0]!.wrappedKey, { epk: "00", nonce: "00", ciphertext: "00" });
    // The claim is addressed to its owner only.
    assert.equal((f.call("GET", "/pair/pending", { token: f.token(b) }).body as { claims: unknown[] }).claims.length, 0);

    const approved = f.call("POST", "/pair/approve", {
      token: f.token(a),
      body: approveBody(claimId, G1),
    });
    assert.equal(approved.status, 200);
    const approval = approved.body as { groupId: string; members: { deviceId: string }[] };
    assert.equal(approval.groupId, G1);
    assert.deepEqual(approval.members.map((m) => m.deviceId).sort(), [a.deviceId, b.deviceId].sort());

    const peers = f.call("GET", "/pair/peers", { token: f.token(a) }).body as {
      groups: string[];
      peers: { deviceId: string }[];
    };
    assert.deepEqual(peers.groups, [G1]);
    assert.deepEqual(peers.peers.map((p) => p.deviceId), [b.deviceId]);

    // The code is spent.
    assert.equal(f.call("POST", "/pair/claim", { body: claimBody(newDevice(), code) }).status, 409);
    assert.equal((f.call("GET", "/pair/pending", { token: f.token(a) }).body as { claims: unknown[] }).claims.length, 0);
  });

  it("is idempotent for the same claimer and exclusive to them", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const c = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });

    const first = f.call("POST", "/pair/claim", { body: claimBody(b, code) });
    const repeat = f.call("POST", "/pair/claim", { body: claimBody(b, code) });
    assert.equal(first.status, 202);
    assert.equal(repeat.status, 200);
    assert.equal((repeat.body as { claimId: string }).claimId, (first.body as { claimId: string }).claimId);

    // A third device cannot hijack the pending claim.
    assert.equal(f.call("POST", "/pair/claim", { body: claimBody(c, code) }).status, 409);
  });

  it("keeps the name each device goes by", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });

    const claimed = f.call("POST", "/pair/claim", {
      body: { ...claimBody(b, code), name: "B's phone" },
    });
    assert.equal(claimed.status, 202);
    const { claimId } = claimed.body as { claimId: string };

    // The owner answers with the name it goes by.
    const approved = f.call("POST", "/pair/approve", {
      token: f.token(a),
      body: { ...approveBody(claimId, G1), name: "A's laptop" },
    });
    assert.equal(approved.status, 200);

    const aPeers = f.call("GET", "/pair/peers", { token: f.token(a) }).body as {
      peers: { deviceId: string; name: string | null }[];
    };
    const bPeers = f.call("GET", "/pair/peers", { token: f.token(b) }).body as {
      peers: { deviceId: string; name: string | null }[];
    };
    assert.equal(aPeers.peers.find((p) => p.deviceId === b.deviceId)?.name, "B's phone");
    assert.equal(bPeers.peers.find((p) => p.deviceId === a.deviceId)?.name, "A's laptop");
  });

  it("renames a device the group sees", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });

    const claimed = f.call("POST", "/pair/claim", {
      body: { ...claimBody(b, code), name: "B's phone" },
    });
    assert.equal(claimed.status, 202);
    const { claimId } = claimed.body as { claimId: string };
    assert.equal(
      f.call("POST", "/pair/approve", {
        token: f.token(a),
        body: { ...approveBody(claimId, G1), name: "A's laptop" },
      }).status,
      200,
    );

    // B renames itself: the relay keeps the name the group reads.
    const renamed = f.call("POST", "/pair/name", {
      token: f.token(b),
      body: { name: "B's tablet" },
    });
    assert.equal(renamed.status, 200);
    const aPeers = f.call("GET", "/pair/peers", { token: f.token(a) }).body as {
      peers: { deviceId: string; name: string | null }[];
    };
    assert.equal(aPeers.peers.find((p) => p.deviceId === b.deviceId)?.name, "B's tablet");
  });

  it("refuses a device pairing with itself", () => {
    const f = fixture();
    const a = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    assert.equal(f.call("POST", "/pair/claim", { body: claimBody(a, code) }).status, 409);
  });

  it("refuses a claim whose device_id does not match its key", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    const body = { ...claimBody(b, code), device_id: newDevice().deviceId };
    assert.equal(f.call("POST", "/pair/claim", { body }).status, 400);
  });
});

describe("pairing code verification", () => {
  it("refuses a tampered code", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    const chars = [...code.replace(/-/g, "")];
    // Flip one base32 digit in the signed body.
    chars[10] = chars[10] === "a" ? "b" : "a";
    const tampered = chars.join("").match(/.{1,5}/g)!.join("-");
    assert.equal(f.call("POST", "/pair/claim", { body: claimBody(b, tampered) }).status, 400);
  });

  it("refuses an expired code", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    f.now.value += 601;
    assert.equal(f.call("POST", "/pair/claim", { body: claimBody(b, code) }).status, 410);
  });

  it("refuses a code that is not a code", () => {
    const f = fixture();
    const b = newDevice();
    for (const code of ["", "hello", "mzxw6-yyyyy"]) {
      assert.equal(f.call("POST", "/pair/claim", { body: claimBody(b, code) }).status, 400, code);
    }
  });
});

describe("approval", () => {
  it("only the code owner may approve or reject", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const c = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    const { claimId } = f.call("POST", "/pair/claim", { body: claimBody(b, code) }).body as {
      claimId: string;
    };

    assert.equal(
      f.call("POST", "/pair/approve", { token: f.token(b), body: approveBody(claimId, G1) }).status,
      404,
    );
    // An unregistered device cannot even authenticate.
    assert.equal(
      f.call("POST", "/pair/reject", { token: f.token(c), body: { claim_id: claimId } }).status,
      401,
    );
    // A paired device that is not the addressee gets a 404, not membership.
    pair(f, a, c, G1);
    assert.equal(
      f.call("POST", "/pair/reject", { token: f.token(c), body: { claim_id: claimId } }).status,
      404,
    );
    assert.equal(
      f.call("POST", "/pair/approve", { token: f.token(a), body: approveBody(claimId, "nope") }).status,
      400,
    );
  });

  it("reject consumes the claim without granting membership", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    const { claimId } = f.call("POST", "/pair/claim", { body: claimBody(b, code) }).body as {
      claimId: string;
    };

    const rejected = f.call("POST", "/pair/reject", { token: f.token(a), body: { claim_id: claimId } });
    assert.equal(rejected.status, 204);
    assert.equal((f.call("GET", "/pair/pending", { token: f.token(a) }).body as { claims: unknown[] }).claims.length, 0);
    assert.equal(
      f.call("POST", "/pair/approve", { token: f.token(a), body: approveBody(claimId, G1) }).status,
      404,
    );
    assert.equal((f.call("GET", "/pair/peers", { token: f.token(a) }).body as { peers: unknown[] }).peers.length, 0);
  });

  it("a claim cannot be approved after its code expires", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    const { claimId } = f.call("POST", "/pair/claim", { body: claimBody(b, code) }).body as {
      claimId: string;
    };
    f.now.value += 601;
    assert.equal(
      f.call("POST", "/pair/approve", { token: f.token(a), body: approveBody(claimId, G1) }).status,
      410,
    );
  });
});

describe("auto-grouping (star membership)", () => {
  it("a later joiner lands in the introducer's group", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const c = newDevice();

    const group = pair(f, a, b, G2);
    // A introduces C with the same group id.
    const code = mintCode(a, { groupId: group, now: f.now.value });
    const { claimId } = f.call("POST", "/pair/claim", { body: claimBody(c, code) }).body as {
      claimId: string;
    };
    const approved = f.call("POST", "/pair/approve", {
      token: f.token(a),
      body: approveBody(claimId, group),
    });
    assert.equal(approved.status, 200);
    assert.equal((approved.body as { groupId: string }).groupId, group);

    const peers = f.call("GET", "/pair/peers", { token: f.token(a) }).body as {
      peers: { deviceId: string }[];
    };
    assert.deepEqual(peers.peers.map((p) => p.deviceId).sort(), [b.deviceId, c.deviceId].sort());
  });

  it("pairing across two groups merges them into the smaller id", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const c = newDevice();
    const d = newDevice();

    assert.equal(pair(f, a, b, G2), G2); // 2222…
    assert.equal(pair(f, c, d, G3), G3); // 3333…

    // B and C meet: B's group is 2222…, C's is 3333… — the union keeps 2222….
    const code = mintCode(c, { groupId: G3, now: f.now.value });
    const { claimId } = f.call("POST", "/pair/claim", { body: claimBody(b, code) }).body as {
      claimId: string;
    };
    const approved = f.call("POST", "/pair/approve", {
      token: f.token(c),
      body: approveBody(claimId, G3),
    });
    assert.equal(approved.status, 200);
    const merged = approved.body as { groupId: string; groupIds: string[]; members: { deviceId: string }[] };
    assert.equal(merged.groupId, G2, "the lexicographically smaller id survives");
    assert.deepEqual(merged.groupIds, [G2], "the merged-away group is gone");
    assert.deepEqual(
      merged.members.map((m) => m.deviceId).sort(),
      [a.deviceId, b.deviceId, c.deviceId, d.deviceId].sort(),
    );

    for (const device of [a, b, c, d]) {
      const peers = f.call("GET", "/pair/peers", { token: f.token(device) }).body as {
        groups: string[];
        peers: { deviceId: string }[];
      };
      assert.deepEqual(peers.groups, [G2]);
      assert.equal(peers.peers.length, 3);
    }
  });
});

describe("revocation", () => {
  it("removes a lost device and hands back the members to re-key", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const c = newDevice();
    pair(f, a, b, G1);
    pair(f, a, c, G1);

    const response = f.call("POST", "/pair/revoke", {
      token: f.token(a),
      body: { device_id: b.deviceId },
    });
    assert.equal(response.status, 200);
    const body = response.body as { groupIds: string[]; members: { deviceId: string; kexPub: string }[] };
    assert.deepEqual(body.groupIds, [G1]);
    assert.deepEqual(body.members.map((m) => m.deviceId).sort(), [a.deviceId, c.deviceId].sort());
    assert.deepEqual(new Set(body.members.map((m) => m.kexPub)), new Set([a.kexPub, c.kexPub]));

    const aPeers = f.call("GET", "/pair/peers", { token: f.token(a) }).body as {
      peers: { deviceId: string }[];
    };
    assert.deepEqual(aPeers.peers.map((p) => p.deviceId), [c.deviceId]);
    // The revoked device can no longer authenticate into the group either.
    const bPeers = f.call("GET", "/pair/peers", { token: f.token(b) }).body as {
      peers: unknown[];
    };
    assert.deepEqual(bPeers.peers, []);
  });

  it("drops pending claims addressed to the revoked device", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    pair(f, a, b, G1);
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    f.call("POST", "/pair/claim", { body: claimBody(b, code) });
    assert.equal((f.call("GET", "/pair/pending", { token: f.token(a) }).body as { claims: unknown[] }).claims.length, 1);

    f.call("POST", "/pair/revoke", { token: f.token(b), body: { device_id: a.deviceId } });
    assert.equal((f.call("GET", "/pair/pending", { token: f.token(a) }).body as { claims: unknown[] }).claims.length, 0);
  });

  it("refuses to revoke self or a stranger", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    pair(f, a, b, G1);
    assert.equal(
      f.call("POST", "/pair/revoke", { token: f.token(a), body: { device_id: a.deviceId } }).status,
      400,
    );
    assert.equal(
      f.call("POST", "/pair/revoke", { token: f.token(a), body: { device_id: "f".repeat(32) } }).status,
      404,
    );
  });
});

describe("key delivery", () => {
  it("hands a wrapped group key to its addressee exactly once", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    pair(f, a, b, G1);
    const wrapped = { epk: "aa".repeat(32), nonce: "bb".repeat(6), ciphertext: "cc".repeat(16) };

    const sent = f.call("POST", "/pair/key", {
      token: f.token(a),
      body: { group_id: G1, deliveries: [{ device_id: b.deviceId, wrapped_key: wrapped }] },
    });
    assert.equal(sent.status, 204, JSON.stringify(sent.body));

    const collected = f.call("GET", "/pair/keys", { token: f.token(b) });
    assert.equal(collected.status, 200);
    const deliveries = (collected.body as {
      deliveries: { groupId: string; wrappedKey: unknown }[];
    }).deliveries;
    assert.equal(deliveries.length, 1);
    assert.equal(deliveries[0].groupId, G1);
    assert.deepEqual(deliveries[0].wrappedKey, wrapped);

    // Consumed: the second fetch is empty, and the sender gets nothing.
    assert.deepEqual(
      (f.call("GET", "/pair/keys", { token: f.token(b) }).body as { deliveries: unknown[] }).deliveries,
      [],
    );
    assert.deepEqual(
      (f.call("GET", "/pair/keys", { token: f.token(a) }).body as { deliveries: unknown[] }).deliveries,
      [],
    );
  });

  it("only lets members send keys, to members, and never to themselves", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    const stranger = newDevice();
    pair(f, a, b, G1);
    const wrapped = { epk: "00", nonce: "00", ciphertext: "00" };
    const send = (token: string, deviceId: string, groupId = G1) =>
      f.call("POST", "/pair/key", {
        token,
        body: { group_id: groupId, deliveries: [{ device_id: deviceId, wrapped_key: wrapped }] },
      });

    // A device outside the group cannot deliver into it.
    assert.equal(send(f.token(stranger), b.deviceId).status, 401);
    assert.equal(send(f.token(b), stranger.deviceId).status, 404);
    assert.equal(send(f.token(a), a.deviceId).status, 400);
    assert.equal(send(f.token(a), b.deviceId, G2).status, 403);
    assert.equal(f.call("POST", "/pair/key", { token: f.token(a), body: { group_id: G1 } }).status, 400);
  });

  it("prunes deliveries older than an hour", () => {
    const f = fixture();
    const a = newDevice();
    const b = newDevice();
    pair(f, a, b, G1);
    const wrapped = { epk: "00", nonce: "00", ciphertext: "00" };
    f.call("POST", "/pair/key", {
      token: f.token(a),
      body: { group_id: G1, deliveries: [{ device_id: b.deviceId, wrapped_key: wrapped }] },
    });
    f.now.value += 2 * 60 * 60;
    assert.deepEqual(
      (f.call("GET", "/pair/keys", { token: f.token(b) }).body as { deliveries: unknown[] }).deliveries,
      [],
    );
  });
});

describe("claim rate limiting", () => {
  it("throttles a device that spray-claims codes", () => {
    const f = fixture({ claimRateLimit: { max: 3, windowSecs: 60 } });
    const a = newDevice();
    const attacker = newDevice();
    const statuses: number[] = [];
    for (let i = 0; i < 4; i += 1) {
      const code = mintCode(a, { groupId: G1, now: f.now.value });
      statuses.push(f.call("POST", "/pair/claim", { body: claimBody(attacker, code) }).status);
    }
    assert.deepEqual(statuses.slice(0, 3), [202, 202, 202]);
    assert.equal(statuses[3], 429);
    // The window slides.
    f.now.value += 61;
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    assert.equal(f.call("POST", "/pair/claim", { body: claimBody(attacker, code) }).status, 202);
  });

  it("throttles a host that mints fresh device ids to spray codes", () => {
    const f = fixture({ claimRateLimit: { max: 3, windowSecs: 60 } });
    const a = newDevice();
    const statuses: number[] = [];
    for (let i = 0; i < 4; i += 1) {
      const code = mintCode(a, { groupId: G1, now: f.now.value });
      statuses.push(
        f.call("POST", "/pair/claim", {
          body: claimBody(newDevice(), code),
          remote: "203.0.113.7",
        }).status,
      );
    }
    assert.deepEqual(statuses, [202, 202, 202, 429]);
    // A different host is unaffected.
    const code = mintCode(a, { groupId: G1, now: f.now.value });
    assert.equal(
      f.call("POST", "/pair/claim", { body: claimBody(newDevice(), code), remote: "198.51.100.9" })
        .status,
      202,
    );
  });
});

describe("http adapter", () => {
  let relay: ReturnType<typeof createRelay>;
  let base: string;
  const now = { value: 1_700_000_000 };

  before(async () => {
    relay = createRelay({ now: () => now.value });
    base = await relay.listen();
  });

  after(async () => {
    await relay.close();
  });

  it("pairs two devices over the wire", async () => {
    const a = newDevice();
    const b = newDevice();
    const code = mintCode(a, { groupId: G1, now: now.value });

    const claimed = await fetch(`${base}/pair/claim`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(claimBody(b, code)),
    });
    assert.equal(claimed.status, 202);
    const { claimId } = (await claimed.json()) as { claimId: string };

    const pending = await fetch(`${base}/pair/pending`, {
      headers: { authorization: `Bearer ${relayJwt(a, RELAY, now.value)}` },
    });
    assert.equal(pending.status, 200);
    assert.equal(((await pending.json()) as { claims: unknown[] }).claims.length, 1);

    const approved = await fetch(`${base}/pair/approve`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${relayJwt(a, RELAY, now.value)}`,
      },
      body: JSON.stringify(approveBody(claimId, G1)),
    });
    assert.equal(approved.status, 200);

    const peers = await fetch(`${base}/pair/peers`, {
      headers: { authorization: `Bearer ${relayJwt(b, RELAY, now.value)}` },
    });
    const body = (await peers.json()) as { peers: { deviceId: string }[] };
    assert.deepEqual(body.peers.map((p) => p.deviceId), [a.deviceId]);
  });

  it("rejects a non-JSON body rather than crashing", async () => {
    const response = await fetch(`${base}/pair/claim`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "not json",
    });
    assert.equal(response.status, 400);
  });
});
