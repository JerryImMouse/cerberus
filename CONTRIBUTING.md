# Contributing to cerberus

Thanks for wanting to help. Bugs and questions go to the [issues](https://github.com/centcom/cerberus/issues). For anything bigger than a small fix, open an issue first so we can agree on the shape before you write the code.

## Building

You need Rust 1.94 or newer.

```bash
cargo build                          # the daemon and the CLI
cargo build --no-default-features    # the CLI alone, for operators' machines
```

Both are the same crate. The daemon's dependencies (axum, sqlx, the process and update code) sit behind the `daemon` feature, so the CLI-only build stays small. Keep it that way: code the CLI uses must not need them.

No database is needed to build. The SQL checked at compile time is cached in `.sqlx/`, which is committed.

To try a change for real, `cerberus.toml` in the repo root is a working sample, and `docker compose up -d --build` runs it with Prometheus, Loki and Grafana. Without a game server build at hand, a manifest served from a local folder and a small script as `run_command` are enough to watch cerberus start, stop and update things.

## Before you open a pull request

CI runs these, so run them first:

```bash
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

and check the CLI-only build still builds and passes its tests:

```bash
cargo clippy --no-default-features --all-targets -- -D warnings
cargo test --no-default-features
```

A fix comes with a test that fails without it. Supervisor behaviour is tested in `src/supervisor/tests.rs` with fake processes and a fake updater; there's a fake game server API there too.

## Things that are easy to miss

- **1.x never breaks.** People run `ghcr.io/centcom/cerberus:1` and get every 1.x release automatically. Config keys, the HTTP API, the CLI's output, metric names, the database and the game server protocol only ever gain things. [RELEASING.md](RELEASING.md) lists what counts as breaking, and `tests/compat_v1.rs` checks it: if that test fails, the change is breaking. Prefer a design that adds something next to what's there.
- **Migrations only add.** A new table, index or nullable column, never a rename or a drop, and never an edit to a released migration. The rules are in [RELEASING.md](RELEASING.md#migrations).
- **Changing a `query!` or `query_as!` macro** means regenerating `.sqlx/`:

  ```bash
  cargo install sqlx-cli --no-default-features --features sqlite
  export DATABASE_URL=sqlite://./db.sqlite
  sqlx database create && sqlx migrate run
  cargo sqlx prepare -- --all-features
  ```

  and committing the result. Queries built at runtime with `sqlx::query` don't need it.
- **The book is tested too.** Its complete config examples have to parse (`tests/docs.rs`), and the Grafana dashboards and alert rules have to match the metrics cerberus exports (`tests/observability.rs`). A new config key or metric usually means a docs change in the same pull request.
- **Talking to the game server** follows SS14.Watchdog, down to the auth scheme and JSON field names, so a server built for it needs no changes. [docs/src/reference/protocol.md](docs/src/reference/protocol.md) has the details; don't "fix" it.

## Where things are

| Path | What it does |
|---|---|
| `src/cli.rs` | The CLI: commands, talking to one or more daemons |
| `src/config/` | `cerberus.toml` and its validation |
| `src/supervisor/` | One state machine per server: starting, restarts and backoff, heartbeats, round-end actions, updates and rollbacks. `watchdog.rs` holds all of them |
| `src/instances/` | Spawning and signalling game server processes, their output |
| `src/updates/` | Fetching a manifest, downloading, verifying and installing builds |
| `src/api/` | The HTTP API, for the CLI, game servers and Prometheus |
| `src/notify/` | Discord and Telegram notifications |
| `src/db/` | SQLite: installed versions and the event history |
| `docs/` | The book (mdBook) and its translations |

## Documentation

The book in `docs/src/` is written for people running servers, in English. Preview it with:

```bash
mdbook serve docs
```

A change that operators would notice, like a new key, command, route or behaviour, belongs in the book in the same pull request.

The Russian translation lives in `docs/po/ru.po`. You don't have to update it with your change: a paragraph without a current translation shows in English until someone translates it. If you do want to, or want to improve the translation, [docs/po/README.md](docs/po/README.md) explains how.

## Commits and pull requests

- Everything in the repository is in English, except the translation of the book.
- Commit messages start with a type: `feat:`, `fix:`, `docs:`, `chore:`, optionally with a scope like `fix(api):`. Say what changed and why in the body.
- Pull requests are squash-merged, so their title becomes the commit on master. Keep one pull request about one thing.
