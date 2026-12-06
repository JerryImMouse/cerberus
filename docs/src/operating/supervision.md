# How supervision works

Cerberus runs one supervisor per server. It starts the server, watches it, and decides what to do when it stops. `cerberus status <key>` shows where a server is:

| State | Meaning |
|---|---|
| `stopped` | Not running, and not supposed to: stopped by you, or `autostart = false`. |
| `updating` | Installing a build before starting: the first install, a queued update or a pinned version. |
| `starting` | Being started. |
| `running` | Up. Status also shows its pid, version, uptime and seconds since the last heartbeat. |
| `stopping` | Being stopped or restarted. |
| `backoff` | Crashed or lost its heartbeat; waiting before the next start. |
| `failed` | Couldn't be installed or started; waiting before trying again. |

## When a server exits

How a server ends decides what happens next:

- **Clean exit**, status 0, which is how an in-game `shutdown` or a round-end restart ends: it's started again right away, with no backoff and no failure counted.
- **Crash**, any other exit or a signal: it counts as a failure and waits out a backoff before the next start.
- **Lost heartbeat**, see below: it's killed, counts as a failure, and backs off the same way.
- **Couldn't start**, for example the binary is missing or a download failed: also a failure and a backoff, shown as `failed` with the reason.

Stops, restarts and kills you ask for are never counted as failures.

## Backoff

Each failure in a row doubles the wait before the next start, from `restart_min_secs` up to `restart_max_secs`. With the defaults, 1 and 60, that's 1, 2, 4, 8, 16, 32, 60, 60, ... seconds. A server that stays up for `healthy_after_secs` (30 by default) starts over at the bottom the next time it fails.

Commands still work while a server backs off. `start` and `restart` start it right away; `stop` keeps it down; `update` checks for a build without cutting the wait short.

## Heartbeats

A running server pings cerberus every few seconds. If no ping comes for `heartbeat_timeout` seconds (60 by default), cerberus decides the server has hung, kills it and backs off. A fresh server gets at least 30 seconds, or `heartbeat_timeout` if that's longer, to send its first ping. `heartbeat_timeout = 0` turns the check off.

Heartbeats are checked every 5 seconds, and the timeout in effect is the one from when the server started: changing it with `reload` applies from the next start.

## Installing builds

Before a start, cerberus makes sure the server has a build:

- with no build installed yet, it downloads the newest from the manifest;
- if the database remembers a build but its files are gone, it downloads one again;
- with an update queued by `cerberus update`, it installs it now;
- with `update.pin` set to another version, it installs the pinned one.

Meanwhile the server is `updating`, and you can still stop it: `stop` and a daemon shutdown cancel the download right away. Once files are being unpacked and swapped the install finishes first, which takes moments, so the files on disk and the version cerberus has recorded never disagree.
