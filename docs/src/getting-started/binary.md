# Running without Docker

Cerberus is a single binary. Build it with Rust 1.94 or newer:

```bash
cargo build --release
```

and start the daemon:

```bash
./target/release/cerberus --config ./cerberus.toml daemon
```

`daemon` is also what a plain `cerberus` does, and `--config` defaults to `./cerberus.toml`.

The game servers need the .NET runtime their builds target (.NET 10 for current SS14 builds), installed on the host.

## The working directory matters

Cerberus keeps each server in `instances/<key>/` **relative to the directory it was started from**: the build in `bin/`, the previous build in `bin.prev/`, and the server's own files next to them. The database path in `[database] file` is relative to the same directory.

Run it from the same place every time. Under systemd, set `WorkingDirectory=`:

```ini
[Unit]
Description=cerberus
After=network-online.target

[Service]
WorkingDirectory=/srv/cerberus
ExecStart=/usr/local/bin/cerberus --config /srv/cerberus/cerberus.toml daemon
User=ss14
TimeoutStopSec=60

[Install]
WantedBy=multi-user.target
```

If a server's recorded version is ever missing from disk, cerberus downloads it again rather than refusing to start, but it's easier not to get there.

## Stopping

Ctrl-C or SIGTERM stops every server gracefully before the daemon exits. A second Ctrl-C or SIGTERM kills the servers and exits at once. [Shutting down](../operating/shutdown.md) has the details.
