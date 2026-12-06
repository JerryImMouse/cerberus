# Logging

```toml
[logging]
level = "info"

[logging.overrides]
cerberus = "debug"

[logging.console]
enabled = true
ansi = true
compact = true

[logging.loki]
enabled = false
endpoint = "http://loki:3100"
labels = { service = "cerberus" }
```

`level` is the default level: `error`, `warn`, `info`, `debug` or `trace`. `[logging.overrides]` sets levels per target; `cerberus` is cerberus itself, `instance` is the output of your game servers. The table is required, even if it's empty.

## Console

`[logging.console]` writes to stdout, which is what `docker logs` and journald pick up.

- `ansi` turns colours on. Turn it off for log files and journald.
- `compact` uses a shorter line format that puts span fields after the message.

Whatever `ansi` is set to, control characters in a game server's output are escaped rather than passed to your terminal, so a server can't clear your screen or write to your clipboard by printing escape sequences.

## Loki

`[logging.loki]` sends logs to [Loki](https://grafana.com/oss/loki/), which is what the Logs panel of the Grafana instance dashboard reads. `labels` are added to every stream; Loki also gets a `level` label, and each line is JSON with the message and its fields, `instance` among them.

The game servers' output goes to Loki at the `instance` target, except for servers that are `silent` or silenced.

## A server's output

Every line a game server prints goes to:

1. the live tail, `cerberus logs -f <key>`, always;
2. the crash output buffer that's stored with crashes, always;
3. cerberus's own logs, console and Loki, unless the server is silenced.

Its stderr is logged at `warn`, its stdout at `info`.
