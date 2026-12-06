# Configuration

Cerberus reads one TOML file, `cerberus.toml` in the working directory unless you pass `--config`. The repository's `cerberus.toml` is a commented example to start from.

A complete, minimal file:

```toml
[database]
file = "./data/db.sqlite"

[admin]
bind = "0.0.0.0:5000"
token = "replace-with: openssl rand -hex 32"

[logging]
level = "info"

[logging.overrides]

[logging.console]
enabled = true
ansi = true
compact = true

[servers.mymain]
name = "My Main Server"
api.token = "another-random-string"
api.port = 1212
update.type = "manifest"
update.manifest_url = "https://wizards.cdn.spacestation14.com/fork/wizards/manifest"
```

The file has a few sections:

- `[database]`: where the SQLite database lives. Cerberus creates the file and its directory.
- `[admin]`: the HTTP API that the CLI, game servers and Robust.Cdn talk to. See [Admin API](admin.md).
- `[logging]`: what cerberus logs and where to. See [Logging](logging.md).
- `[servers.<key>]`: one table per game server. The key names the server everywhere: in the CLI, the API, metrics and on disk. See [Servers](servers.md).
- `[notifications.<name>]`: optional Discord and Telegram notifiers. See [Notifications](../monitoring/notifications.md).

[Configuration keys](../reference/config.md) lists every key with its default.

A file that doesn't parse, or has a bad value such as a malformed CPU list, stops the daemon from starting and makes `cerberus reload` fail with the error, leaving the running config alone.

## Warnings at startup

Some settings work but are risky. Cerberus logs a warning for each at startup, and for server settings also on `reload`:

- the admin API listens on a non-loopback address, so the admin token crosses the network in plain text;
- the admin token is an example value from the docs, or shorter than 16 characters;
- a server's `manifest_url` is plain `http://` on anything but localhost.

[Security](../appendix/security.md) explains why each matters.
