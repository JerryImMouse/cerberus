<p align="center">
  <img src="docs/src/images/wordmark.svg" alt="cerberus" width="480">
</p>

<p align="center">
  <a href="https://github.com/centcom/cerberus/releases"><img alt="Latest release" src="https://img.shields.io/github/v/release/centcom/cerberus?sort=semver&color=8B5CF6"></a>
  <a href="https://github.com/centcom/cerberus/pkgs/container/cerberus"><img alt="Docker image" src="https://github.com/centcom/cerberus/actions/workflows/publish.yml/badge.svg?branch=master"></a>
  <a href="https://centcom.github.io/cerberus/"><img alt="Documentation" src="https://img.shields.io/badge/docs-read%20the%20book-8B5CF6"></a>
  <a href="https://github.com/centcom/cerberus/actions/workflows/audit.yml"><img alt="Security audit" src="https://github.com/centcom/cerberus/actions/workflows/audit.yml/badge.svg?branch=master"></a>
  <img alt="Rust 1.94+" src="https://img.shields.io/badge/rust-1.94%2B-8B5CF6">
  <a href="LICENSE.TXT"><img alt="MIT license" src="https://img.shields.io/github/license/centcom/cerberus?color=8B5CF6"></a>
</p>

A watchdog and CLI for Space Station 14 servers.

Does the same job as [SS14.Watchdog](https://github.com/space-wizards/SS14.Watchdog), but written in Rust, ships as a Docker image, and keeps retrying a server that fails to start instead of giving up on it. [Why cerberus and not SS14.Watchdog?](https://centcom.github.io/cerberus/#why-cerberus-and-not-ss14watchdog)

**[Read the documentation](https://centcom.github.io/cerberus/)**

## What you get

- Restarts servers when they die. If one keeps crashing, it backs off instead of hammering the CDN; if one hangs, its missing heartbeats give it away.
- An HTTP API and a CLI. The CLI is the same binary as the daemon, or a smaller CLI-only build for your laptop that talks to all your cerberus hosts at once.
- Updates from your build manifest without interrupting a round, and a one-command rollback when a build turns out bad. Cerberus can roll back on its own when a fresh build keeps crashing, or hold a server on a pinned version.
- A history of every start, crash and command, with the last lines a server printed before it died.
- Discord and Telegram notifications, through a proxy if you need one.
- Prometheus metrics, with Grafana dashboards and alert rules ready to use.
- A live log tail, silencing for noisy servers, and config reloads that never disturb a running server.
- Talks to SS14 game servers exactly like the C# watchdog does, so existing SS14 configs drop in unchanged.

## Quick start

```bash
git clone https://github.com/centcom/cerberus
cd cerberus
vim cerberus.toml        # set your tokens and manifest URL
docker compose up -d --build
docker compose exec cerberus cerberus list
```

That runs cerberus on port 5000 with Prometheus, Loki and Grafana next to it, and starts the server from the sample config. The [documentation](https://centcom.github.io/cerberus/) covers the rest: configuration, running without Docker, the CLI on your own machine, updates and rollbacks, notifications and dashboards.

Published images are at `ghcr.io/centcom/cerberus`; use `:1` for the latest 1.x. See [Versions and upgrading](https://centcom.github.io/cerberus/appendix/versions.html).

## Building

```bash
cargo build --release                         # daemon and CLI
cargo build --release --no-default-features   # CLI only
```

Needs Rust 1.94+. The documentation is an [mdBook](https://rust-lang.github.io/mdBook/) in `docs/`: `mdbook serve docs` previews it.

## Not done yet

- One container per instance. Right now all game servers are subprocesses of the cerberus container.
- Other update methods. Only manifests for now, because that's the most capable one.

## License

MIT.
