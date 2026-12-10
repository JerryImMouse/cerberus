# Metrics

`GET /metrics` serves Prometheus metrics, without authentication. Every per-server metric has a `key` label with the server's key.

| Metric | Type | Meaning |
|---|---|---|
| `cerberus_instance_up` | gauge | 1 while running, 0 otherwise. |
| `cerberus_instance_state` | gauge | 1 for the server's current state, 0 for the others, by `state`: `running`, `starting`, `updating`, `stopping`, `stopped`, `backoff`, `failed`. |
| `cerberus_instance_info` | gauge | Always 1, with `name` and `version` (the installed build) labels. |
| `cerberus_instance_uptime_seconds` | gauge | Seconds since the current process started; 0 if not running. |
| `cerberus_instance_last_ping_seconds` | gauge | Seconds since the last heartbeat; -1 if it isn't running or hasn't pinged since it started. |
| `cerberus_instance_backoff_seconds` | gauge | Seconds until the next start after a failure; 0 otherwise. |
| `cerberus_instance_failures` | gauge | Failures in a row, while backing off or failed. |
| `cerberus_instance_silenced` | gauge | 1 if the server's output is kept out of the logs. |
| `cerberus_instance_players` | gauge | Players on the server, from its own `/status`. Missing while it isn't running or doesn't answer, and without `api.port`. |
| `cerberus_instance_round_id` | gauge | The current round's id, from the same place. |
| `cerberus_instance_starts_total` | counter | Process starts. |
| `cerberus_instance_crashes_total` | counter | Exits with an error or a signal. |
| `cerberus_instance_clean_exits_total` | counter | Exits with status 0, such as an in-game `shutdown`. |
| `cerberus_instance_heartbeat_lost_total` | counter | Times a server was killed for missing heartbeats. |
| `cerberus_instance_rollbacks_total` | counter | Rollbacks, by an operator or automatic. |
| `cerberus_build_info` | gauge | Always 1, with cerberus's own `version`. |

The counters come from the history in the database, so they keep counting across daemon restarts.

`cerberus_instance_up` can't tell a server you stopped from one that keeps crashing; `cerberus_instance_state` can. To count servers that should be running but aren't:

```promql
sum(cerberus_instance_state{state=~"backoff|failed"})
```

everyone playing across your servers:

```promql
sum(cerberus_instance_players)
```

and the current version of each:

```promql
cerberus_instance_info
```
