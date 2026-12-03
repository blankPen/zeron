// The npm bin's argument surface: defaults, overrides, and the service-unit
// renderers. Starting the server is covered by the protocol tests.

import assert from "node:assert/strict";
import { test } from "node:test";
import {
  DEFAULT_HOST,
  DEFAULT_PORT,
  UsageError,
  launchdPlist,
  parseArgs,
  systemdUnit,
} from "../src/cli.ts";

test("with no arguments the relay binds loopback on its port and a data-dir DB", () => {
  const command = parseArgs([], {});
  assert.equal(command.kind, "serve");
  if (command.kind !== "serve") return;
  assert.equal(command.options.host, DEFAULT_HOST);
  assert.equal(command.options.port, DEFAULT_PORT);
  assert.match(command.options.database, /\.zeron\/relay\.sqlite$/);
});

test("the environment names the same three things as the server always did", () => {
  const command = parseArgs([], {
    ZERON_RELAY_HOST: "0.0.0.0",
    ZERON_RELAY_PORT: "3000",
    ZERON_RELAY_DB: "/srv/relay.sqlite",
  });
  assert.deepEqual(command, {
    kind: "serve",
    options: { host: "0.0.0.0", port: 3000, database: "/srv/relay.sqlite" },
  });
});

test("flags win over the environment; --data-dir names the DB", () => {
  const command = parseArgs(
    ["--host", "127.0.0.2", "--port", "0", "--data-dir", "/var/lib/zeron"],
    { ZERON_RELAY_HOST: "1.2.3.4", ZERON_RELAY_PORT: "9" },
  );
  assert.equal(command.kind, "serve");
  if (command.kind !== "serve") return;
  assert.equal(command.options.host, "127.0.0.2");
  assert.equal(command.options.port, 0);
  assert.equal(command.options.database, "/var/lib/zeron/relay.sqlite");

  const explicit = parseArgs(["--data-dir", "/var/lib/zeron", "--db", "/srv/exact.sqlite"], {});
  assert.equal(
    explicit.kind === "serve" ? explicit.options.database : undefined,
    "/srv/exact.sqlite",
  );
});

test("bad input is a UsageError, not a stack trace", () => {
  assert.throws(() => parseArgs(["--port", "70000"], {}), UsageError);
  assert.throws(() => parseArgs(["--port", "nope"], {}), UsageError);
  assert.throws(() => parseArgs(["--wat"], {}), UsageError);
  assert.throws(() => parseArgs(["serve-all"], {}), UsageError);
});

test("help and version short-circuit before any socket work", () => {
  assert.equal(parseArgs(["--help"], {}).kind, "help");
  assert.equal(parseArgs(["help"], {}).kind, "help");
  assert.equal(parseArgs(["-V"], {}).kind, "version");
});

test("systemd-unit prints the service DEPLOY.md describes, with the data dir writable", () => {
  const command = parseArgs(["systemd-unit", "--data-dir", "/var/lib/zeron", "--port", "27641"], {});
  assert.equal(command.kind, "systemd-unit");
  if (command.kind !== "systemd-unit") return;
  const unit = systemdUnit({ ...command, node: "/usr/bin/node", entry: "/opt/zeron-relay/bin/zeron-relay.ts" });
  assert.match(unit, /^\[Unit\]/);
  assert.match(unit, /User=zeron/);
  assert.match(
    unit,
    /ExecStart="?\/usr\/bin\/node"? /,
  );
  assert.match(unit, /--db \/var\/lib\/zeron\/relay\.sqlite/);
  assert.match(unit, /ReadWritePaths=\/var\/lib\/zeron/);
  assert.match(unit, /WantedBy=multi-user\.target/);
});

test("launchd-plist quotes paths and keeps the agent alive", () => {
  const command = parseArgs(["launchd-plist"], {});
  assert.equal(command.kind, "launchd-plist");
  if (command.kind !== "launchd-plist") return;
  const plist = launchdPlist({
    ...command,
    node: "/Users/a/node",
    entry: "/Users/a/Library/packages/zeron-relay/bin/zeron-relay.ts",
    dataDir: "/Users/a/.zeron",
  });
  assert.match(plist, /<string>sh\.zeron\.relay<\/string>/);
  assert.match(plist, /<key>KeepAlive<\/key>/);
  assert.match(plist, /<string>\/Users\/a\/node<\/string>/);
  assert.match(plist, /<string>\/Users\/a\/\.zeron\/relay\.log<\/string>/);
});
