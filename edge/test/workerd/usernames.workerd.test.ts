/**
 * Usernames: a handle, not a page. It says who signed a plugin ("Made by
 * @name") and who a teammate is — no profile behind it, no picture, no
 * badges, no public page.
 */
import { SELF, env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { UserDirectory, signWorkOsPayload } from "../../src/user-directory";

const SECRET = "workos_whsec_test";
const JOINED = "2026-10-01T10:00:00.000Z";

const user = (id: string, overrides: Record<string, unknown> = {}) => ({
  object: "user",
  id,
  email: `${id}@example.com`,
  first_name: "Ada",
  last_name: "Lovelace",
  profile_picture_url: "https://workoscdn.com/images/v1/abc",
  email_verified: true,
  created_at: JOINED,
  updated_at: JOINED,
  ...overrides
});

const webhook = async (event: string, data: Record<string, unknown>) => {
  const payload = JSON.stringify({ id: `event_${crypto.randomUUID()}`, event, data, created_at: new Date().toISOString() });
  const t = Date.now();
  const v1 = await signWorkOsPayload(SECRET, t, payload);
  return SELF.fetch("https://edge.test/workos/webhook", {
    method: "POST",
    headers: { "content-type": "application/json", "workos-signature": `t=${t}, v1=${v1}` },
    body: payload
  });
};

const signUp = async (...ids: string[]) => {
  for (const id of ids) await webhook("user.created", user(id));
};

/** Dev auth: the bearer is the user id. */
const claim = (userId: string, username: unknown, extra: Record<string, unknown> = {}) =>
  SELF.fetch("https://edge.test/username", {
    method: "POST",
    headers: { authorization: `Bearer ${userId}`, "content-type": "application/json" },
    body: JSON.stringify({ username, ...extra })
  });

const check = async (userId: string, username: string) =>
  (await (
    await SELF.fetch(`https://edge.test/username/check?username=${encodeURIComponent(username)}`, {
      headers: { authorization: `Bearer ${userId}` }
    })
  ).json()) as { available: boolean; reason?: string };

const admin = (path: string, body?: unknown, token = "test-admin-token") =>
  SELF.fetch(`https://edge.test${path}`, {
    method: body === undefined ? "GET" : "POST",
    headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body)
  });

const directory = () => env.USER_DIRECTORY!.get(env.USER_DIRECTORY!.idFromName("users1"));

describe("claiming a username", () => {
  it("gives a signed-in user a name", async () => {
    await signUp("user_claim1");
    expect(await check("user_claim1", "firstclaim")).toEqual({ available: true });
    const res = await claim("user_claim1", "FirstClaim");
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ username: "firstclaim" });
    const mine = await SELF.fetch("https://edge.test/username", { headers: { authorization: "Bearer user_claim1" } });
    expect(await mine.json()).toEqual({ username: "firstclaim" });
    expect(await check("user_claim1", "firstclaim")).toEqual({ available: false, reason: "taken" });
  });

  it("requires a bearer", async () => {
    const res = await SELF.fetch("https://edge.test/username", { method: "POST", body: '{"username":"nobearer"}' });
    expect(res.status).toBe(401);
    expect((await SELF.fetch("https://edge.test/username/check?username=nobearer")).status).toBe(401);
  });

  it("claims for the token's user whatever the body says", async () => {
    await signUp("user_self", "user_victim");
    await claim("user_self", "selfclaim", { userId: "user_victim", user_id: "user_victim" });
    const username = async (id: string) =>
      (await (
        await SELF.fetch("https://edge.test/username", { headers: { authorization: `Bearer ${id}` } })
      ).json()) as { username: string | null };
    expect(await username("user_self")).toEqual({ username: "selfclaim" });
    expect(await username("user_victim")).toEqual({ username: null });
  });

  it("is one claim: the same again succeeds, another is refused", async () => {
    await signUp("user_once");
    expect((await claim("user_once", "onceonly")).status).toBe(200);
    expect((await claim("user_once", "ONCEONLY")).status).toBe(200);
    const again = await claim("user_once", "secondname");
    expect(again.status).toBe(409);
    expect(await again.json()).toMatchObject({ error: "already_claimed" });
  });

  it("treats names differing in case as one", async () => {
    await signUp("user_case1", "user_case2");
    expect((await claim("user_case1", "CaseFold")).status).toBe(200);
    const res = await claim("user_case2", "cAsEfOlD");
    expect(res.status).toBe(409);
    expect(await res.json()).toMatchObject({ error: "username_taken" });
    expect(await check("user_case2", "CASEFOLD")).toEqual({ available: false, reason: "taken" });
  });

  it("refuses bad and reserved names", async () => {
    await signUp("user_rules");
    expect((await claim("user_rules", "no")).status).toBe(400);
    expect((await claim("user_rules", "has space")).status).toBe(400);
    expect((await claim("user_rules", 7)).status).toBe(400);
    for (const reserved of ["admin", "API", "support", "zeron", "zeron-team"]) {
      const res = await claim("user_rules", reserved);
      expect(res.status).toBe(403);
      expect(await res.json()).toMatchObject({ error: "reserved_username" });
    }
    expect(await check("user_rules", "no")).toEqual({ available: false, reason: "invalid" });
    expect(await check("user_rules", "admin")).toEqual({ available: false, reason: "reserved" });
  });

  it("waits for the directory, and refuses a deleted account", async () => {
    const early = await claim("user_nowebhook", "toosoon");
    expect(early.status).toBe(409);
    expect(await early.json()).toMatchObject({ error: "not_ready" });

    await signUp("user_deleted_claim");
    await webhook("user.deleted", user("user_deleted_claim"));
    expect((await claim("user_deleted_claim", "ghostclaim")).status).toBe(403);
  });

  it("lets one of two simultaneous claims win", async () => {
    const ids = Array.from({ length: 8 }, (_, i) => `user_race${i}`);
    await signUp(...ids);
    const results = await Promise.all(ids.map((id) => claim(id, "racedname")));
    expect(results.map((r) => r.status).sort()).toEqual([200, ...ids.slice(1).map(() => 409)]);
    const held = (await (await admin("/admin/users")).json()) as { users: { username: string | null }[] };
    expect(held.users.filter((u) => u.username === "racedname")).toHaveLength(1);
  });

  it("gives one user one name however their claims race", async () => {
    await signUp("user_race_self");
    const names = ["racea", "raceb", "racec", "raced"];
    const results = await Promise.all(names.map((name) => claim("user_race_self", name)));
    expect(results.filter((r) => r.status === 200)).toHaveLength(1);
    expect(results.filter((r) => r.status === 409)).toHaveLength(3);
  });

  it("holds uniqueness in the database itself", async () => {
    await signUp("user_db1", "user_db2");
    await claim("user_db1", "dbheld");
    await runInDurableObject(directory(), (_instance: UserDirectory, state) => {
      const insert = (username: string, userId: string) =>
        state.storage.sql.exec("INSERT INTO usernames (username, user_id, claimed_at) VALUES (?, ?, 1)", username, userId);
      expect(() => insert("dbheld", "user_db2")).toThrow(/UNIQUE/);
      // A user's second live name, and names outside the rules.
      expect(() => insert("dbsecond", "user_db1")).toThrow(/UNIQUE/);
      expect(() => insert("DBHELD", "user_db2")).toThrow(/CHECK/);
      expect(() => insert("-dash", "user_db2")).toThrow(/CHECK/);
      expect(() => insert("no", "user_db2")).toThrow(/CHECK/);
      expect(() => insert("has space", "user_db2")).toThrow(/CHECK/);
    });
  });

  it("limits attempts per user", async () => {
    await signUp("user_limited", "user_unlimited");
    const answers = [];
    for (let i = 0; i < 61; i++) answers.push(await check("user_limited", "limitedname"));
    expect(answers[59]).toEqual({ available: true });
    const res = await SELF.fetch("https://edge.test/username/check?username=limitedname", {
      headers: { authorization: "Bearer user_limited" }
    });
    expect(res.status).toBe(429);
    expect(res.headers.get("retry-after")).toBe("60");
    const blocked = await claim("user_limited", "limitedname");
    expect(blocked.status).toBe(429);
    // Nobody else is held up.
    expect((await claim("user_unlimited", "limitedname")).status).toBe(200);
  });
});

describe("deleted users", () => {
  it("retires the name for good", async () => {
    await signUp("user_retired", "user_heir");
    await claim("user_retired", "retiredname");
    await webhook("user.deleted", user("user_retired"));

    expect(await check("user_heir", "retiredname")).toEqual({ available: false, reason: "taken" });
    expect((await claim("user_heir", "RetiredName")).status).toBe(409);
    const taken = await admin("/admin/usernames/set", { userId: "user_heir", username: "retiredname" });
    expect(taken.status).toBe(409);
    expect(await taken.json()).toMatchObject({ error: "username_retired" });

    // A late profile update changes nothing.
    await webhook("user.updated", user("user_retired", { updated_at: "2026-10-09T00:00:00.000Z" }));
    // Nor can an operator put a name on a deleted user.
    expect((await admin("/admin/usernames/set", { userId: "user_retired", username: "otherghost" })).status).toBe(409);
  });
});

describe("admin usernames", () => {
  it("needs the admin token", async () => {
    expect((await admin("/admin/usernames/set", { userId: "user_x", username: "whoever" }, "nope")).status).toBe(401);
    expect((await admin("/admin/usernames/clear", { userId: "user_x" }, "user_x")).status).toBe(401);
    expect((await admin("/admin/usernames/other", {})).status).toBe(404);
  });

  it("validates its input", async () => {
    expect((await admin("/admin/usernames/set", { userId: "nope", username: "fine" })).status).toBe(400);
    expect((await admin("/admin/usernames/set", { userId: "user_x", username: "x" })).status).toBe(400);
    expect((await admin("/admin/usernames/set", { userId: "user_nobody", username: "nobodyhere" })).status).toBe(404);
  });

  it("sets a name, reserved ones included, and shows it in the directory", async () => {
    await signUp("user_house");
    const res = await admin("/admin/usernames/set", { userId: "user_house", username: "Zeron" });
    expect(await res.json()).toEqual({ username: "zeron" });
    const listed = (await (await admin("/admin/users")).json()) as { users: { userId: string; username: string | null }[] };
    expect(listed.users.find((u) => u.userId === "user_house")?.username).toBe("zeron");
    const csv = await (await admin("/admin/users?format=csv")).text();
    expect(csv).toMatch(/\n\d+,user_house,.*,zeron,,\n/);
  });

  it("won't take a name from someone holding it", async () => {
    await signUp("user_holder", "user_taker");
    await claim("user_holder", "heldname");
    const res = await admin("/admin/usernames/set", { userId: "user_taker", username: "heldname" });
    expect(res.status).toBe(409);
    expect(await res.json()).toMatchObject({ error: "username_taken" });
  });

  it("renames a user: the old name stays retired, and theirs to get back", async () => {
    await signUp("user_rename", "user_other");
    await claim("user_rename", "typoname");
    expect((await admin("/admin/usernames/set", { userId: "user_rename", username: "goodname" })).status).toBe(200);
    expect((await claim("user_other", "typoname")).status).toBe(409);
    expect((await admin("/admin/usernames/set", { userId: "user_rename", username: "typoname" })).status).toBe(200);
  });

  it("clears a name: retired by default, freed on request, and the user can claim anew", async () => {
    await signUp("user_cleared", "user_next");
    await claim("user_cleared", "clearedname");
    expect(await (await admin("/admin/usernames/clear", { userId: "user_cleared" })).json()).toEqual({ cleared: "clearedname" });
    expect(await (await admin("/admin/usernames/clear", { userId: "user_cleared" })).json()).toEqual({ cleared: null });
    expect((await claim("user_next", "clearedname")).status).toBe(409);
    expect((await claim("user_cleared", "clearedname")).status).toBe(409);

    expect((await claim("user_cleared", "squatname")).status).toBe(200);
    await admin("/admin/usernames/clear", { userId: "user_cleared", release: true });
    expect((await claim("user_next", "squatname")).status).toBe(200);
  });
});
