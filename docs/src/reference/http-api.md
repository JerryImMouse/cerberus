# HTTP API

Everything is served on `[admin] bind`. Responses are JSON unless noted.

## Authentication

- **Admin routes** take `Authorization: Bearer <admin token>`. Without a configured admin token, they refuse every request.
- **Game server routes** take HTTP Basic auth with the server's key as the username and its `api.token` as the password, as SS14.Watchdog does.
- `/health` and `/metrics` take none.

## Routes

| Method and path | Auth | What it does |
|---|---|---|
| `GET /health` | none | `ok`. For health checks. |
| `GET /metrics` | none | [Prometheus metrics](../monitoring/metrics.md). |
| `GET /instances` | admin | Every server: `key`, `name`, `state` and the state's fields, `builds`. |
| `GET /instances/{key}/status` | admin | One server, the same shape. |
| `POST /instances/{key}/start` | admin | Start it. 204. |
| `POST /instances/{key}/stop` | admin | Stop it gracefully. 204. |
| `POST /instances/{key}/restart` | admin | Restart gracefully. Optional body `{"reason": "..."}`. 204. |
| `POST /instances/{key}/restart-at-round-end` | admin | Restart once the round is over. Optional body `{"reason": "..."}`. 204, or 409 without `api.port`. |
| `POST /instances/{key}/cancel-restart` | admin | Drop a pending round-end restart. 204, or 409 if none is pending. |
| `POST /instances/{key}/stop-at-round-end` | admin | Stop once the round is over and keep it stopped. Optional body `{"reason": "...", "timeout_secs": 7200}`. 204, or 409 without `api.port`. |
| `POST /instances/{key}/cancel-stop` | admin | Drop a pending round-end stop. 204, or 409 if none is pending. |
| `POST /instances/{key}/force-restart` | admin | Kill and start again. 204. |
| `POST /instances/{key}/update` | admin or game server | Update; see below. |
| `POST /instances/{key}/rollback` | admin | `{"from": "...", "to": "..."}`, or 409 with the reason it can't. |
| `POST /instances/{key}/silence` | admin | 204. |
| `POST /instances/{key}/unsilence` | admin | 204. |
| `GET /instances/{key}/history?limit=50` | admin | Recent events, newest first. `limit` is 1 to 1000. |
| `GET /instances/{key}/logs` | admin | The server's output as Server-Sent Events, one line per event. |
| `POST /reload` | admin | Re-read the config; see [Reloading the config](../operating/reload.md). |
| `POST /shutdown` | admin | Stop every server and exit, as SIGTERM does. 202. |
| `POST /shutdown-at-round-end` | admin | Stop each server at the end of its round, then exit. Optional body `{"reason": "...", "timeout_secs": 7200}`. 202, or 409 if one is already under way. |
| `POST /stop-all-at-round-end` | admin | Stop each server at the end of its round and keep them stopped. Optional body `{"reason": "...", "timeout_secs": 7200}`. 202, or 409 if a group stop is already under way. |
| `POST /cancel-stop-all` | admin | Call off a stop of every server. 204, or 409 if none is under way. |
| `POST /cancel-shutdown` | admin | Call off a shutdown at the end of the round. 204, or 409 if none is under way. |
| `POST /notifications/test` | admin | `{"<notifier>": {"ok": true}}` or `{"ok": false, "error": "..."}` for each notifier. |
| `POST /server_api/{key}/ping` | game server | A heartbeat. |

An unknown key is a 404.

## Status

```json
{
  "key": "mymain",
  "name": "My Main Server",
  "state": "running",
  "pid": 48211,
  "version": "4f2a91c",
  "uptime_secs": 5402,
  "last_ping_secs_ago": 3,
  "restart_at_round_end": null,
  "game": { "players": 42, "round_id": 1873, "round": "in_round" },
  "builds": { "current": "4f2a91c", "previous": "3b07e15", "skipped": null, "pinned": null }
}
```

`state` decides the other fields:

| `state` | Fields |
|---|---|
| `running` | `pid`, `version`, `uptime_secs`, `last_ping_secs_ago`, `restart_at_round_end`, `game` |
| `backoff` | `wait_secs`, `failures` |
| `failed` | `reason`, `retry_in_secs`, `failures` |
| `stopped`, `starting`, `stopping`, `updating` | none |

`game` is what the server's own `/status` said, polled every 5 seconds: `players`, `round_id` and `round`, which is `lobby`, `in_round` or `post_round`. It's `null` without `api.port`, before the server first answers and while it doesn't.

While a stop waits for the round to end, `stop_at_round_end` gives its reason.

With a `restart_schedule`, `next_scheduled_restart` gives the time of the next scheduled restart in cerberus's time zone, like `"2026-12-09T06:00:00+03:00"`.

## Update

```json
{"outcome": "no_update"}
{"outcome": "notified", "notification_sent": true}
{"outcome": "applied"}
{"outcome": "failed", "reason": "..."}
```

`notified` means the server was running and the update is queued for its next exit; `notification_sent` says whether the server got the request to wind down. `applied` means it was installed right away.

## History entry

```json
{"id": 812, "instance_key": "mymain", "ts": 1796612561, "kind": "crashed",
 "detail": "status=exit status: 134 uptime_s=5402", "output": "Unhandled exception..."}
```

`ts` is Unix time. `output` is set for crashes and lost heartbeats that still keep their output, and `null` otherwise.
