#!/usr/bin/env node
// `zeron-relay` — the self-hosted Zeron relay (zero dependencies).
//
//   zeron-relay                         run it (127.0.0.1:27641, ~/.zeron/relay.sqlite)
//   zeron-relay systemd-unit            print a unit for a Linux server
//   zeron-relay launchd-plist           print a LaunchAgent for macOS
//
// Node ≥ 22.18 runs this TypeScript directly (type stripping + node:sqlite).

import { main } from "../src/cli.ts";

await main(process.argv.slice(2));
