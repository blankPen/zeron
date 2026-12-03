// Running the relay from the CLI: one long-lived process, with a clean
// SIGINT/SIGTERM shutdown. Kept apart from `cli.ts` so printing help or a
// service unit never opens the database.

import { mkdirSync } from "node:fs";
import { dirname } from "node:path";
import type { ServeOptions } from "./cli.ts";
import { createRelay } from "./server.ts";

export async function runRelay(options: ServeOptions): Promise<void> {
  mkdirSync(dirname(options.database), { recursive: true });
  const relay = createRelay({ database: options.database });
  const url = await relay.listen(options.port, options.host);
  console.log(`[relay] listening on ${url} (db: ${options.database})`);

  let closing = false;
  const shutdown = (signal: string): void => {
    if (closing) return;
    closing = true;
    console.log(`[relay] ${signal}: closing`);
    // Long-lived sockets can hold `server.close()` open; let them drain
    // briefly, then leave anyway (SQLite is WAL, so an exit is safe).
    const exit = setTimeout(() => process.exit(0), 3000);
    exit.unref();
    relay
      .close()
      .catch(() => {})
      .finally(() => {
        try {
          relay.db.close();
        } catch {
          // already closed
        }
        process.exit(0);
      });
  };
  process.once("SIGINT", () => shutdown("SIGINT"));
  process.once("SIGTERM", () => shutdown("SIGTERM"));
}
