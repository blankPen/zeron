# Deploying the relay

The relay is one Node process and one SQLite file. It carries pairing and the
sync rooms; it stores ciphertext and public keys only, never a private key or a
group key (`README.md` has the API).

## What you need

- **Node ≥ 22.18** (native TypeScript type stripping and `node:sqlite`).
  Debian/Ubuntu's `nodejs` package is often too old; NodeSource or nvm is the
  reliable way to get a current one.
- A host every device can reach — a VPS, a home server, or the same machine as
  the desktop app while you try it.
- For devices that are not on the same machine: a **domain name and TLS**. The
  client turns `https://…` into `wss://…` for sockets, and devices authenticate
  with a signed JWT in the `Authorization` header (or `?token=` on sockets), so
  plain HTTP over the internet would leak the token. Terminate TLS at a reverse
  proxy and keep the relay itself on loopback.

## Quick start (one machine)

From npm — this is the short path:

```sh
npm i -g zeron-relay            # no dependencies; Node ≥ 22.18
zeron-relay                     # [relay] listening on http://127.0.0.1:27641
zeron-relay --help
```

`zeron-relay` defaults to `~/.zeron/relay.sqlite`; `--host`, `--port`,
`--data-dir`, and `--db` override that, and the old `ZERON_RELAY_*` variables
still work. Without installing: `npx zeron-relay`.

From a checkout (development, or if you prefer sources):

```sh
cd relay
npm test                 # no dependencies to install
npm start                # db ./zeron-relay.sqlite
```

Then point the app at it (the default already is that address):

```sh
ZERON_RELAY_URL=http://127.0.0.1:27641 zeron        # CLI / headless
ZERON_RELAY_URL=http://127.0.0.1:27641 zeron-zgx    # desktop app
```

The pairing code is generated **on the device**, never by the relay: open
Settings → Devices on one device, show its code, and enter it on the other. Both
devices must use the same relay URL.

## Production (systemd + reverse proxy)

### 1. Install the package and the data directory

```sh
sudo npm i -g zeron-relay
sudo install -d -o zeron -g zeron /var/lib/zeron
```

That is the whole install: no source copy, no `npm install` per host. (Upgrade
with `sudo npm i -g zeron-relay@latest`.)

### 2. Run it as a service

The CLI prints a unit already pinned to this machine's Node and package paths:

```sh
zeron-relay systemd-unit --user zeron --data-dir /var/lib/zeron \
  | sudo tee /etc/systemd/system/zeron-relay.service
sudo systemctl daemon-reload
sudo systemctl enable --now zeron-relay
curl -s http://127.0.0.1:27641/health   # {"ok":true,"service":"zeron-relay"}
journalctl -u zeron-relay -f            # logs
```

The generated unit is the one below (`User`, `ExecStart`, and
`ReadWritePaths=/var/lib/zeron` filled in). Edit it if your layout differs —
but keep the hardening it carries:

```ini
[Unit]
Description=Zeron relay
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=zeron
Group=zeron
WorkingDirectory=/var/lib/zeron
ExecStart=/usr/bin/node /usr/local/lib/node_modules/zeron-relay/dist/bin/zeron-relay.js --host 127.0.0.1 --port 27641 --db /var/lib/zeron/relay.sqlite
Restart=on-failure
RestartSec=3
# The relay keeps ciphertext only, but it is still the one place devices trust:
# give it nothing else to reach.
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
ReadWritePaths=/var/lib/zeron

[Install]
WantedBy=multi-user.target
```

The published package ships the compiled `dist/` tree, so `ExecStart` points at
`dist/bin/zeron-relay.js`. In a source checkout the same command is
`node relay/bin/zeron-relay.ts` — Node runs the TypeScript directly.

### With pm2 instead of systemd

The relay is an ordinary long-running Node process, so pm2 runs it too:

```sh
pm2 start "$(which zeron-relay)" --name zeron-relay -- \
  --host 127.0.0.1 --port 27641 --db /var/lib/zeron/relay.sqlite
pm2 save && pm2 startup      # start it again after a reboot
```

`pm2 restart` and `pm2 stop` send SIGINT, which the relay handles as a
graceful shutdown (it closes the WebSockets and the SQLite file before
exiting), so the database stays consistent. The user pm2 runs as must be able
to write the `--db` path, and its logs land in `~/.pm2/logs/zeron-relay-*.log`.

`ProtectHome=true` keeps `/home` out of reach; keep Node and the installed
package outside `/home` (a system NodeSource/nvm-free install is simplest).
`ExecStart` uses absolute paths, so it is safe under the service user.

### 3. Put TLS in front of it

**Caddy** (gets and renews certificates by itself; WebSockets work unchanged):

```caddyfile
relay.example.com {
    reverse_proxy 127.0.0.1:27641
}
```

**nginx** — WebSockets need the upgrade headers, and long-lived sockets need a
long read timeout:

```nginx
server {
    listen 443 ssl http2;
    server_name relay.example.com;

    ssl_certificate     /etc/letsencrypt/live/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/relay.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:27641;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_read_timeout 1h;
        proxy_send_timeout 1h;
    }
}
```

Then every device uses:

```sh
ZERON_RELAY_URL=https://relay.example.com
```

A desktop app launched from Finder has no shell environment: write the URL to
`<data dir>/relay-url` instead (one line, e.g. `~/.zeron/relay-url`). The
environment, when set, still wins over the file. `ZERON_EDGE_URL` and, for the
desktop app, `ZERON_ZGX_EDGE` are accepted as legacy names for the same thing.

Firewall: expose **443 only**; the relay stays bound to `127.0.0.1`.

## Data and backup

Everything is in the SQLite file (`ZERON_RELAY_DB`), in WAL mode. Public keys,
membership, ciphertext, and timing — no private key, group key, or plaintext
chat. Back it up with SQLite's own tool so a running relay stays consistent:

```sh
sudo -u zeron sqlite3 /var/lib/zeron/relay.sqlite ".backup '/var/lib/zeron/relay-$(date +%F).sqlite'"
```

Copying the `.sqlite`, `-wal` and `-shm` files together works too, but stop the
service first. Losing this file loses group membership; devices keep their own
local data, so they can pair again.

## Upgrading

```sh
sudo npm i -g zeron-relay@latest
sudo systemctl restart zeron-relay     # launchd: launchctl kickstart -k gui/$(id -u)/sh.zeron.relay
```

The package version is independent of the app; devices do not need to match it
(the wire protocol is versioned). The schema is created with
`CREATE TABLE IF NOT EXISTS` at startup, so a restart on an existing database is
safe. Back up first anyway — there is no down-migration if a future change
rewrites a table.

Rolling back is the same command with `zeron-relay@<previous>`.

## Publishing the npm package (maintainers)

The package is `zeron-relay` (zero runtime dependencies). Node refuses to strip
TypeScript under `node_modules`, so published artifacts are compiled:

```sh
cd relay
npm install         # devDependencies: typescript + @types/node
npm test
npm publish         # prepublishOnly runs the tests, prepack builds dist/
```

`npm pack --dry-run` shows the tarball: `dist/` (compiled JavaScript),
`package.json`, `README.md`, `DEPLOY.md`. `npm start` and `npm test` in a
checkout still run the TypeScript sources directly.

To automate it, add a `publish` job to the release workflow with an `NPM_TOKEN`
secret and `npm publish --provenance --access public` in `relay/`; the package
has its own version, independent of the app's.

## What the relay can and cannot see

- Sees: device ids, public keys, group membership, connection timing, the
  ciphertext of chat rows/pushes/checkpoints.
- Does not see: private keys, group keys, message content, file content.
- Still plaintext: the **registry room's metadata** (chat titles, pins, device
  lists) — that room is merged by the relay, so sealing it means changing the
  protocol (`docs/plans/2026-12-02-device-pairing.md`, "What 'ciphertext only'
  covers").

One relay can serve several groups and devices; there is no per-user account.
Anyone who can reach it can *ask* to pair, but a claim only becomes membership
when a device already in the group approves it.
