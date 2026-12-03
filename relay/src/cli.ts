// The `zeron-relay` command: run the relay, or print a service unit for it.
//
// The package is zero-dependency and ships the TypeScript sources; Node ≥ 22.18
// runs them natively (`node:sqlite`, type stripping). Everything here is a thin
// shell over `server.ts` so `node src/server.ts` keeps working unchanged.

import { readFileSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_HOST = "127.0.0.1";
export const DEFAULT_PORT = 27641;
/// Where a foreground `zeron-relay` keeps its database, next to the app's data.
export const DEFAULT_DATA_DIR = join(homedir(), ".zeron");
/// The systemd unit's data directory (`DEPLOY.md`'s production layout).
export const SYSTEMD_DATA_DIR = "/var/lib/zeron";

export interface ServeOptions {
  host: string;
  port: number;
  database: string;
}

export type Command =
  | { kind: "serve"; options: ServeOptions }
  | ({ kind: "systemd-unit"; user: string; dataDir: string } & ServeOptions)
  | ({ kind: "launchd-plist" } & ServeOptions)
  | { kind: "help" }
  | { kind: "version" };

export class UsageError extends Error {}

/** `~/.zeron/relay.sqlite`, the CLI's default (absolute: never the CWD). */
export function defaultDatabase(dataDir = DEFAULT_DATA_DIR): string {
  return join(dataDir, "relay.sqlite");
}

/** The version in the package this file belongs to (source or compiled). */
export function packageVersion(): string {
  try {
    let dir = dirname(fileURLToPath(import.meta.url));
    for (let depth = 0; depth < 4; depth += 1) {
      try {
        const manifest = JSON.parse(
          readFileSync(join(dir, "package.json"), "utf8"),
        ) as { name?: string; version?: string };
        if (manifest.name === "zeron-relay") return manifest.version ?? "0.0.0";
      } catch {
        // no manifest at this level
      }
      dir = dirname(dir);
    }
  } catch {
    // fall through to the placeholder
  }
  return "0.0.0";
}

/**
 * Parse the command line. `env` is a parameter so tests never touch the real
 * environment; it follows the relay's existing variables.
 */
export function parseArgs(
  argv: readonly string[],
  env: NodeJS.ProcessEnv = process.env,
): Command {
  const args = [...argv];
  let command: Command["kind"] = "serve";
  const first = args[0];
  if (first !== undefined && !first.startsWith("-")) {
    args.shift();
    if (first === "systemd-unit" || first === "launchd-plist") {
      command = first;
    } else if (first === "help") {
      return { kind: "help" };
    } else {
      throw new UsageError(`unknown command: ${first}`);
    }
  }

  let host = env.ZERON_RELAY_HOST ?? DEFAULT_HOST;
  let rawPort = env.ZERON_RELAY_PORT ?? String(DEFAULT_PORT);
  let database = env.ZERON_RELAY_DB;
  let dataDir: string | undefined;
  let user = env.ZERON_RELAY_USER ?? "zeron";

  const value = (flag: string, at: number): string => {
    const next = args[at + 1];
    if (next === undefined) throw new UsageError(`${flag} needs a value`);
    return next;
  };

  for (let i = 0; i < args.length; i += 1) {
    const arg = args[i]!;
    switch (arg) {
      case "--host":
        host = value(arg, i);
        i += 1;
        break;
      case "--port":
        rawPort = value(arg, i);
        i += 1;
        break;
      case "--db":
        database = value(arg, i);
        i += 1;
        break;
      case "--data-dir":
        dataDir = value(arg, i);
        i += 1;
        break;
      case "--user":
        user = value(arg, i);
        i += 1;
        break;
      case "--help":
      case "-h":
        return { kind: "help" };
      case "--version":
      case "-V":
        return { kind: "version" };
      default:
        throw new UsageError(`unknown option: ${arg}`);
    }
  }

  const port = Number(rawPort);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new UsageError(`invalid port: ${rawPort}`);
  }

  const directory =
    dataDir ??
    (command === "systemd-unit" ? SYSTEMD_DATA_DIR : DEFAULT_DATA_DIR);
  // `--data-dir` names the whole layout; `--db` and ZERON_RELAY_DB are exact.
  const resolved = database ?? defaultDatabase(directory);
  const options: ServeOptions = { host, port, database: resolved };
  if (command === "systemd-unit") {
    return { kind: "systemd-unit", user, dataDir: directory, ...options };
  }
  if (command === "launchd-plist") {
    return { kind: "launchd-plist", ...options };
  }
  return { kind: "serve", options };
}

/**
 * The entry script that is running (the TypeScript bin in a checkout, the
 * compiled one in an npm install). `realpath` resolves the npm bin symlink.
 */
export function entryScript(): string {
  const invoked = process.argv[1];
  if (invoked === undefined) {
    throw new Error("cannot locate the zeron-relay entry script");
  }
  return realpathSync(invoked);
}

export function systemdUnit(input: {
  user: string;
  dataDir: string;
  host: string;
  port: number;
  database: string;
  node?: string;
  entry?: string;
}): string {
  const node = input.node ?? process.execPath;
  const entry = input.entry ?? entryScript();
  const exec = [node, entry, "--host", input.host, "--port", String(input.port), "--db", input.database]
    .map(systemdQuote)
    .join(" ");
  return `[Unit]
Description=Zeron relay
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${input.user}
Group=${input.user}
WorkingDirectory=${input.dataDir}
ExecStart=${exec}
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=${systemdQuote(input.dataDir)}

[Install]
WantedBy=multi-user.target
`;
}

export function launchdPlist(input: {
  host: string;
  port: number;
  database: string;
  node?: string;
  entry?: string;
  dataDir?: string;
}): string {
  const node = input.node ?? process.execPath;
  const entry = input.entry ?? entryScript();
  const log = join(input.dataDir ?? DEFAULT_DATA_DIR, "relay.log");
  const argumentsXml = [node, entry, "--host", input.host, "--port", String(input.port), "--db", input.database]
    .map((argument) => `    <string>${xmlEscape(argument)}</string>`)
    .join("\n");
  return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>sh.zeron.relay</string>
  <key>ProgramArguments</key>
  <array>
${argumentsXml}
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>${xmlEscape(log)}</string>
  <key>StandardErrorPath</key>
  <string>${xmlEscape(log)}</string>
</dict>
</plist>
`;
}

export function helpText(): string {
  return `zeron-relay ${packageVersion()} — the self-hosted Zeron relay

Usage:
  zeron-relay [options]                 run the relay in the foreground
  zeron-relay systemd-unit [options]    print a systemd unit (Linux servers)
  zeron-relay launchd-plist [options]   print a LaunchAgent (macOS)

Options:
  --host <addr>       bind address              (default ${DEFAULT_HOST}; env ZERON_RELAY_HOST)
  --port <n>          TCP port                  (default ${DEFAULT_PORT}; env ZERON_RELAY_PORT)
  --data-dir <dir>    data directory            (default ${DEFAULT_DATA_DIR})
  --db <path>         SQLite file               (default <data-dir>/relay.sqlite; env ZERON_RELAY_DB)
  --user <name>       service user, systemd-unit only (default zeron)
  -h, --help          this help
  -V, --version       print the version

Install as a service:
  sudo zeron-relay systemd-unit --data-dir /var/lib/zeron > /etc/systemd/system/zeron-relay.service
  sudo systemctl enable --now zeron-relay

  zeron-relay launchd-plist > ~/Library/LaunchAgents/sh.zeron.relay.plist
  launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/sh.zeron.relay.plist
`;
}

/** Run the relay until SIGINT/SIGTERM. */
export async function serve(options: ServeOptions): Promise<void> {
  // Loaded lazily: `--help`, `--version`, and the unit printers must not open
  // `node:sqlite` (or trip its experimental warning) just to print text.
  const { runRelay } = await import("./serve.ts");
  await runRelay(options);
}

export async function main(
  argv: readonly string[],
  env: NodeJS.ProcessEnv = process.env,
): Promise<void> {
  let command: Command;
  try {
    command = parseArgs(argv, env);
  } catch (error) {
    if (error instanceof UsageError) {
      console.error(`zeron-relay: ${error.message}\n`);
      console.error(helpText());
      process.exitCode = 2;
      return;
    }
    throw error;
  }

  switch (command.kind) {
    case "help":
      console.log(helpText());
      return;
    case "version":
      console.log(packageVersion());
      return;
    case "systemd-unit":
      console.log(systemdUnit(command));
      return;
    case "launchd-plist":
      console.log(launchdPlist(command));
      return;
    case "serve":
      await serve(command.options);
      return;
  }
}

function systemdQuote(value: string): string {
  return /[\s"\\]/.test(value)
    ? `"${value.replaceAll("\\", "\\\\").replaceAll('"', '\\"')}"`
    : value;
}

function xmlEscape(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&apos;");
}
