# Configuration keys

Keys without a default are required.

## `[database]`

| Key | Default | Meaning |
|---|---|---|
| `file` | | Path of the SQLite database. Created with its directory if missing. |

## `[admin]`

| Key | Default | Meaning |
|---|---|---|
| `bind` | `"0.0.0.0:5000"` | Address of the HTTP API. |
| `token` | none | Admin token. Without one, admin routes refuse everything. |

## `[logging]`

| Key | Default | Meaning |
|---|---|---|
| `level` | | Default level: `error`, `warn`, `info`, `debug`, `trace`. |
| `overrides` | `{}` | Table of target = level. |
| `console.enabled` | | Log to stdout. The `[logging.console]` table is optional, its keys are not. |
| `console.ansi` | | Colours. |
| `console.compact` | | The shorter line format. |
| `loki.enabled` | | Send logs to Loki. The `[logging.loki]` table is optional, its keys are not. |
| `loki.endpoint` | | Loki's URL. |
| `loki.labels` | | Labels for every stream. |

## `[servers.<key>]`

| Key | Default | Meaning |
|---|---|---|
| `name` | | Display name. |
| `api.token` | | Secret the game server and Robust.Cdn authenticate with. |
| `api.port` | none | The game server's status port, for graceful shutdowns, updates and round-end restarts. |
| `update.type` | | `"manifest"`. |
| `update.manifest_url` | | The build manifest. |
| `update.authentication.username` | | Basic auth for a private CDN. |
| `update.authentication.password` | | |
| `update.authentication.hosts` | `[]` | Other hosts that get the credentials. |
| `update.pin` | none | Hold the server on this version. |
| `update.auto_rollback_after` | none | Roll a fresh build back after this many failures in a row. |
| `update.check_every_mins` | `0` | Check for a new build every this many minutes. 0 turns it off. |
| `run_command` | `"bin/Robust.Server"` | Program to run, relative to `instances/<key>/` or absolute. |
| `arguments` | `[]` | Extra arguments after cerberus's own. |
| `environment` | `{}` | Extra environment variables. |
| `cpus` | all | CPU list such as `"0-2,16-18"`. Linux only. |
| `heartbeat_timeout` | `60` | Seconds without a heartbeat before the server is killed. 0 turns it off. |
| `restart_min_secs` | `1` | Backoff after the first failure. |
| `restart_max_secs` | `60` | Longest backoff. |
| `healthy_after_secs` | `30` | Uptime after which failures start counting from zero. |
| `silent` | `false` | Keep the server's output out of the logs. |
| `autostart` | `true` | Start the server when cerberus starts. |
| `crash_output_lines` | `50` | Output lines kept with each crash. 0 turns it off. |
| `restart_schedule` | none | Cron expression for restarts at the end of the round, in local time. Needs `api.port`. |
| `dumps.enabled` | `true` | With the `dumps` table present: dump a hung server before killing it. Without the table, dumps are off. |
| `dumps.type` | `"heap"` | `"heap"`, `"full"`, `"mini"` or `"triage"`. |
| `dumps.keep` | `3` | Dumps kept per server. |

## `[notifications.<name>]`

| Key | Default | Meaning |
|---|---|---|
| `type` | | `"discord"` or `"telegram"`. |
| `webhook` | | Discord: the webhook URL. |
| `bot_token` | | Telegram: the bot token. |
| `chat_id` | | Telegram: a chat id or `"@channelname"`. |
| `api_url` | `"https://api.telegram.org"` | Telegram: the Bot API to use. |
| `proxy` | none | `http://`, `https://`, `socks5://` or `socks5h://` proxy for this notifier. |
| `events` | all | Only these [events](../monitoring/notifications.md#events). |
| `servers` | all | Only these servers. |

## The CLI config

`~/.config/cerberus/cli.toml`, or `$XDG_CONFIG_HOME/cerberus/cli.toml`:

| Key | Meaning |
|---|---|
| `default` | The daemon a bare server key goes to. |
| `daemons.<name>.api` | That daemon's API URL. |
| `daemons.<name>.token` | Its admin token. |
