# cerberus

A watchdog and CLI for Space Station 14 servers.

Does the same job as [SS14.Watchdog](https://github.com/space-wizards/SS14.Watchdog), but written in Rust, ships as a Docker image, and doesn't leave your server dead when it crashes.

## What you get

- Restarts servers when they die. If one keeps crashing, it backs off instead of hammering the CDN.
- HTTP API and CLI. The CLI is the same binary as the daemon, or you can build a CLI-only binary and put it on your laptop.
- One CLI can talk to multiple daemons at once. `cerberus list` aggregates all your servers across all cerberus hosts you configured.
- Prometheus metrics at `/metrics`, with Grafana dashboards and alert rules ready to use.
- Live log tail: `cerberus logs -f <server>`.
- Discord and Telegram notifications when a server crashes, recovers, updates or rolls back, through a proxy if you need one.
- History of every start, exit, crash and admin command in SQLite. `cerberus history <server>` shows what happened at 3am, and `-o` shows what the server printed right before it crashed.
- Silence noisy servers without touching the process: `cerberus silence <server>`.
- Roll back a bad build in one command, or automatically when a fresh build keeps crashing. Pin a server to a version.
- Reload the config without restarting the daemon. Running servers keep going; new config kicks in when they next stop.
- Talks to SS14 game servers exactly like the C# watchdog does (same `watchdog.token` cvar, same `/server_api/{key}/ping`, same `/shutdown` and `/update` on the game server), so existing SS14 configs drop in unchanged.

## Quick start with docker compose

```bash
git clone <this repo>
cd cerberus
vim cerberus.toml # configure
docker compose up -d --build
```

That brings up cerberus on port 5000, loki on 3100, prometheus on 9090 and grafana on 3000.

Then:

```bash
docker compose exec cerberus cerberus list
```

## Versions

Images are published to `ghcr.io/jerryimmouse/cerberus`. Cerberus follows [semver](https://semver.org): a breaking change (config keys, HTTP API or status JSON, CLI, metric names, database schema) only ever ships in a new major version.

| Tag | What you get |
|---|---|
| `:1` | Latest 1.x. Fixes and features, never a breaking change. **Use this one.** |
| `:1.2` | Latest 1.2.x. Fixes only. |
| `:1.2.3` | Exactly that release. |
| `:latest` | Latest release, including a new major version. Avoid in production. |
| `:edge` | Current `master`, unreleased. For testing. |

To use the published image instead of building, replace `build:` in `docker-compose.yml` with `image: ghcr.io/jerryimmouse/cerberus:1`.

Game servers run on the .NET runtime inside the image. The tags above ship .NET 10 (LTS). For .NET 11, add `-dotnet11` to any of them: `:1-dotnet11`, `:1.2.3-dotnet11`, `:latest-dotnet11`, `:edge-dotnet11`. Pick the runtime your server build targets.

Before moving to a new major version, read the "Breaking changes" section of its [release notes](https://github.com/JerryImMouse/cerberus/releases). Within a major version you can go back to an earlier release (as far back as 1.1): database changes inside a major only ever add things. Going back to an older major isn't supported once the newer one has migrated the database, so keep a copy of `data/db.sqlite` before a major upgrade.

## Configuration

Full example is `cerberus.toml` in the repo. Minimal:

```toml
[database]
file = "./data/db.sqlite"

[admin]
bind = "0.0.0.0:5000"
token = "some-random-string"

[logging]
level = "info"
[logging.overrides]
cerberus = "debug"
[logging.console]
enabled = true
compact = true
ansi = true

[servers.mymain]
name = "My Main Server"
api.token = "another-random-string"
api.port = 1212
update.type = "manifest"
update.manifest_url = "https://wizards.cdn.spacestation14.com/fork/wizards/manifest"
```

`api.token` is what the game server proves its identity with. `api.port` is the game server's own status port (must match its `config.toml`) - cerberus uses it to send `/shutdown` and `/update`.

Use `https://` for `manifest_url`. The build's sha256 comes from the same manifest, so over plain http anyone on the path can hand cerberus their own build. Cerberus warns at startup and on `reload` when a manifest is plain http on anything but localhost.

For a private CDN with Basic auth:

```toml
[servers.mymain.update.authentication]
username = "myuser"
password = "mypass"
```

The credentials go to the manifest's own host (same scheme, host and port), and to builds served from it. If your builds live on another host that needs them too, list it:

```toml
[servers.mymain.update.authentication]
username = "myuser"
password = "mypass"
hosts = ["files.example.com"]
```

To pin a server to some CPUs (Linux only):

```toml
[servers.mymain]
cpus = "0-2,16-18"
```

The affinity is set in the child before exec, so the .NET runtime sees only those CPUs when it sizes its GC heaps and thread pool, and `DOTNET_PROCESSOR_COUNT` is not needed. The CPUs must be inside the container's cpuset. A malformed list fails config load and `reload`. On other platforms the option is ignored with a warning.

Per-server knobs you'll probably want at some point:

```toml
heartbeat_timeout = 60      # seconds of no ping before we kill and restart
restart_min_secs = 1        # backoff floor
restart_max_secs = 60       # backoff ceiling
healthy_after_secs = 30     # up this long, failure counter resets
silent = false              # true = drop the server's stdout/stderr from logs
autostart = true            # false = stay stopped until `cerberus start`
crash_output_lines = 50     # last output lines kept with each crash, 0 = off
```

A crash or lost heartbeat is stored with the last `crash_output_lines` lines the server printed, stdout and stderr, silenced or not. `cerberus history -o` prints them, the history API returns them as `output`. Only the newest 20 crashes of each server keep their output, so a crash loop doesn't grow the database.

With `autostart = false` the server is not started when the daemon starts. It stays stopped until `cerberus start <key>`, then it is supervised as usual. Handy for sandbox and mapping servers you bring up on demand. An `update` on such a server while it is stopped installs the new build but does not start it.

## Rolling back a bad build

An update keeps the build it replaces in `instances/<key>/bin.prev`. When the new one misbehaves:

```bash
cerberus rollback mymain
```

That stops the server the normal way, switches to the previous build and starts it again (a stopped server stays stopped). The version you left is skipped from then on: `update` and Robust.Cdn notifications won't install it again, the next newer build installs as usual. Run `rollback` once more to go back to it.

To have cerberus do it for you:

```toml
[servers.mymain]
update.auto_rollback_after = 3   # failures in a row
```

A freshly installed build that crashes, loses its heartbeat or fails to start that many times in a row without ever staying up for `healthy_after_secs` is rolled back and started right away. Off unless set.

To hold a server on one version:

```toml
[servers.mymain]
update.pin = "1a2b3c4d"
```

The pinned build is installed on the next start if another one is running, updates never move away from it, and `rollback` refuses until you remove the pin. If the pinned version can't be installed, the current build starts anyway and the error is logged.

`cerberus status mymain` shows all of it under `builds`: `current`, `previous`, `skipped` and `pinned`.

## Notifications

Cerberus can tell Discord or Telegram when something happens:

```toml
[notifications.discord]
type = "discord"
webhook = "https://discord.com/api/webhooks/..."

[notifications.ops]
type = "telegram"
bot_token = "123456:ABC..."
chat_id = -1001234567890            # or "@channelname"
proxy = "socks5h://user:pass@127.0.0.1:1080"
events = ["crashed", "heartbeat_lost", "start_failed", "rolled_back"]
servers = ["mymain"]
```

Events: `crashed`, `heartbeat_lost` and `start_failed` (with the last lines the server printed), `recovered`, `rolled_back`, `update_installed`, `update_failed`. `events` and `servers` narrow what a notifier gets; without them it gets everything.

A server that keeps failing is reported three times, then muted until it stays up for `healthy_after_secs`, which sends `recovered`.

`proxy` takes `http://`, `https://`, `socks5://` or `socks5h://` (the proxy resolves the host, which is what you want when DNS is filtered too). It applies to that notifier only; manifest and build downloads don't go through it. For Telegram, `api_url` points at a Bot API mirror or a local Bot API server instead of `https://api.telegram.org`.

Delivery happens in the background and is retried on network errors, rate limits and server errors, so a dead Discord never holds up a restart. Errors are logged without the webhook URL or the bot token.

Check the setup, proxy included:

```bash
cerberus test-notify
```

`reload` picks up changes to `[notifications]`.

## CLI

Every command takes an instance target, either bare or `daemon/key` when you have multiple daemons:

```bash
cerberus list                     # all instances across all configured daemons
cerberus status mymain
cerberus start mymain             # start a stopped server
cerberus restart mymain           # graceful: POST /shutdown, wait, SIGKILL if it hangs
cerberus restart mymain --reason "Applying config, back in a minute"
cerberus restart mymain --at-round-end --reason "Applying config"   # wait for the lobby, then restart
cerberus cancel-restart mymain    # drop a pending --at-round-end restart
cerberus force-restart mymain     # SIGKILL now
cerberus stop mymain              # graceful stop, don't restart
cerberus rollback mymain          # back to the previous build, see "Rolling back a bad build"
cerberus update mymain            # checks the manifest; if there is an update, tells the server to shut down when it wants and applies on exit. If no update, does nothing.
cerberus silence mymain
cerberus unsilence mymain
cerberus history mymain -n 100
cerberus history mymain -o        # with the last output lines before each crash
cerberus logs -f mymain
cerberus reload                   # re-read the config file
cerberus test-notify              # send a test message to every notifier
```

`update` does not force-restart. It waits for the round to end on its own. Same as upstream.

`--reason` is what players see when the server shuts down. `restart --at-round-end` polls the game server's `/status` every 5 seconds and restarts it once it is back in the pre-round lobby (`run_level` 0) or has no players, right away if that is already the case. Until then `status` and `list` show the reason under `restart_at_round_end`. The request is dropped if the server stops or restarts for any other reason first. It needs `api.port`.

## CLI on your laptop, daemon on the server

Build a smaller CLI-only binary:

```bash
cargo build --release --no-default-features
```

That drops axum, sqlx and everything the daemon needs, leaves you with about 6 MiB.

Put the binary somewhere in your PATH, then create `~/.config/cerberus/cli.toml`:

```toml
default = "prod"

[daemons.prod]
api = "https://cerberus.example.com:5000"
token = "..."

[daemons.staging]
api = "https://staging.example.com:5000"
token = "..."
```

Now:

```bash
cerberus list                       # both daemons, keys prefixed like prod/mymain
cerberus --daemon staging list      # just staging
cerberus restart prod/mymain        # explicit
cerberus restart mymain             # uses default = "prod"
```

## HTTP API

Admin routes take `Authorization: Bearer <admin.token>`.

The API is plain HTTP. If it's reachable from the network, anyone who can see the traffic gets the admin token:

- On a bare host where only local game servers and the CLI use it, bind `127.0.0.1:5000`.
- For a remote CLI, or Robust.Cdn on another host, put it behind a TLS reverse proxy.
- Use a random token: `openssl rand -hex 32`.

Cerberus logs a warning at startup when the API listens on a non-loopback address, or when the admin token is an example value or shorter than 16 characters.

```
GET  /health                                    (no auth)
GET  /metrics                                   (no auth, Prometheus format)

GET  /instances
GET  /instances/{key}/status
POST /instances/{key}/start
POST /instances/{key}/stop
POST /instances/{key}/restart                   (optional body {"reason": "..."})
POST /instances/{key}/restart-at-round-end      (optional body {"reason": "..."})
POST /instances/{key}/cancel-restart            (409 if nothing is pending)
POST /instances/{key}/force-restart
POST /instances/{key}/update
POST /instances/{key}/rollback                  (409 if there is nothing to roll back to)
POST /instances/{key}/silence
POST /instances/{key}/unsilence
GET  /instances/{key}/history?limit=50
GET  /instances/{key}/logs                      (SSE)
POST /reload
POST /notifications/test                        (sends a test message, reports each notifier)
```

Game server routes take HTTP Basic auth with `user=<key>`, `pass=<api.token>`, matching upstream:

```
POST /server_api/{key}/ping
```

## Grafana and alerts

The compose stack comes with two dashboards, in a **Cerberus** folder at `http://localhost:3000` (anonymous admin is on):

- **Cerberus overview**: every server at a glance. How many run, are down or stopped, a table with state, version, uptime and last heartbeat, a timeline of states, and crashes, lost heartbeats and starts over time. Rollbacks show up as annotations. Click a server to open it.
- **Cerberus instance**: one server in detail, with its logs from Loki next to the numbers. The logs need `[logging.loki]` enabled in `cerberus.toml`.

They're plain JSON in `grafana/dashboards/` and pick their datasources from variables, so you can import them into your own Grafana too (Dashboards → New → Import). The provisioned copies are read-only; save a copy to change them.

`prometheus/alerts.yml` has alert rules, loaded by the compose Prometheus: cerberus unreachable, a server down for 10 minutes, a crash loop, a lost heartbeat, a rollback. Point an Alertmanager at Prometheus, or use them as a starting point for Grafana alerting. `prometheus/alerts_test.yml` tests them with `promtool test rules`.

Available metrics, all labelled with the server's `key`:

```
cerberus_instance_up                    1 while running
cerberus_instance_state                 1 for the current state, by state="running|starting|updating|stopping|stopped|backoff|failed"
cerberus_instance_info                  always 1, with name="..." and version="..." (the installed build)
cerberus_instance_uptime_seconds
cerberus_instance_last_ping_seconds     -1 if it never pinged
cerberus_instance_backoff_seconds
cerberus_instance_failures              failures in a row
cerberus_instance_silenced
cerberus_instance_starts_total
cerberus_instance_crashes_total
cerberus_instance_clean_exits_total
cerberus_instance_heartbeat_lost_total
cerberus_instance_rollbacks_total
cerberus_build_info                     always 1, with cerberus's own version="..."
```

Crash counter only bumps on non-zero exits and signal deaths. When someone shuts a server down cleanly in-game, that goes into `clean_exits_total` and does not spend backoff budget. `cerberus_instance_up` can't tell a server you stopped from one that keeps crashing; `cerberus_instance_state` can.

## .NET version

Published images cover .NET 10 (LTS, plain tags) and .NET 11 (STS, `-dotnet11` tags), see [Versions](#versions).

Building yourself, the Dockerfile defaults to .NET 10 on noble. For another runtime, pass any tag of `mcr.microsoft.com/dotnet/runtime`:

```bash
docker compose build --build-arg DOTNET_TAG=11.0-resolute
```

.NET 11 images are only built on Ubuntu 26.04 (`resolute`); there is no `11.0-noble`.

## Building without Docker

```bash
cargo build --release
./target/release/cerberus --config ./cerberus.toml daemon
```

Ctrl-C or SIGTERM stops every server gracefully before the daemon exits. A second one SIGKILLs the servers and exits right away.

Needs Rust 1.94+.

## Not done yet

- One container per instance. Right now all game servers are subprocesses of the cerberus container.
- Other supported update methods, only manifest for now. Because this method is the most powerful.

## License

MIT.
