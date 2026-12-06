# Game server protocol

Cerberus talks to game servers the way SS14.Watchdog does, so a server built for SS14 needs no changes.

## Starting a server

The server runs in `instances/<key>/` with:

```text
--cvar watchdog.key=<key>
--cvar watchdog.baseUrl=<cerberus API, e.g. http://127.0.0.1:5000>
--config-file config.toml
--data-dir data
```

and its token in the environment as `ROBUST_CVAR_watchdog__token`, which Robust reads as the `watchdog.token` cvar. With those, the server knows where cerberus is and how to authenticate to it.

## From the server to cerberus

`POST /server_api/<key>/ping`, with HTTP Basic auth `<key>:<token>`, is the heartbeat Robust sends every few seconds. A wrong token is a 401, a key that doesn't match the URL a 403.

## From cerberus to the server

These go to `http://127.0.0.1:<api.port>`, the server's own status API, with the header `WatchdogToken: <api.token>`:

- `POST /shutdown` with `{"Reason": "..."}` asks the server to shut down, showing the reason to players. Used by `stop`, `restart` and daemon shutdown.
- `POST /update` tells the server an update is waiting, so it can restart when the round ends. Used by `update`.
- `GET /status` reads `players` and `run_level`, for `restart --at-round-end`.

Without `api.port`, cerberus stops servers with signals instead, and round-end restarts aren't available.

## Exit status

Status 0 means a clean exit, the way an in-game `shutdown` ends, and the server is started again at once. Anything else is a crash.

## Robust.Cdn

Robust.Cdn notifies a watchdog of new builds with `POST /instances/<key>/update` and Basic auth `<key>:<token>`. Cerberus accepts that as is.
