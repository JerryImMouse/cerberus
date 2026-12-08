# Starting, stopping and restarting

```bash
cerberus start mymain
cerberus stop mymain
cerberus restart mymain
cerberus force-restart mymain
```

Each command waits until it has been carried out and prints `ok`.

## start

Starts a stopped server, or one waiting out a backoff. A server that is already running is left alone, so `start` is safe to run just to make sure something is up.

## stop

Stops the server and keeps it stopped until you start it again. That isn't remembered across a daemon restart: when cerberus starts, it starts every server with `autostart = true`.

A stop is graceful. With `api.port` set, cerberus asks the server to shut down over its API, the way an admin's `shutdown` command would, and gives it 15 seconds to exit. Without `api.port`, or when the server doesn't answer, it sends SIGTERM instead and waits up to 30 seconds. A server still running after that is killed.

`cerberus stop --all` stops every server on the daemon at once.

### Stopping at the end of the round

```bash
cerberus stop mymain --at-round-end --reason "Maintenance, back in an hour"
cerberus stop --all --at-round-end --timeout 2h --wait
cerberus cancel-stop mymain
```

The server plays out its round and stops when it's back in the pre-round lobby or has no players, the same check as `restart --at-round-end`. Once stopped, it stays stopped until you start it. If it goes down some other way first, an exit, a crash or a restart, it stays down too, since that ended the round anyway. A server that isn't running stops right away. Until then, `status` and `list` show the reason under `stop_at_round_end`.

`--timeout` stops it anyway once that much time has passed, round or not: `90s`, `45m`, `2h`, `1h30m`. The round is checked every 5 seconds, so the stop can come a few seconds after the timeout. `--wait` keeps the command running until the servers have stopped, printing each one as it does. Pressing Ctrl-C stops the waiting, not the stop.

It needs `api.port` to see the round. With `--all`, a server without it is stopped right away instead, and a server started while the others are still playing is asked to stop at the end of its round too.

Players see `--reason` as the shutdown message. Without it, `stop --all` tells them who is still playing, "Shutting down for maintenance. We'll be back once the round is over on Sandbox.", and the last server to stop says "We'll be back in a few minutes."

`cancel-stop` calls off a pending stop, and `cancel-stop --all` calls off `stop --all`, or every pending stop on the daemon. Servers that have already stopped stay stopped.

## restart

A graceful stop followed by a start. Players see the reason as the shutdown message:

```bash
cerberus restart mymain --reason "Applying config, back in a minute"
```

### At the end of the round

```bash
cerberus restart mymain --at-round-end --reason "Restarting for an update"
cerberus cancel-restart mymain
```

Instead of interrupting a round, cerberus waits for it to end. It checks the game server's status every 5 seconds and restarts it as soon as it is back in the pre-round lobby or has no players, right away if that's already so. Until then, `status` and `list` show the pending reason under `restart_at_round_end`.

The request is dropped if the server stops or restarts for any other reason first. `cancel-restart` drops it on purpose, and fails if nothing is pending. It needs `api.port`.

To restart at the end of the round on a schedule, every morning for example, set [`restart_schedule`](../configuration/servers.md#scheduled-restarts).

## force-restart

Kills the server at once and starts it again. For a server that's hung and won't shut down by itself.

## silence and unsilence

```bash
cerberus silence mymain
cerberus unsilence mymain
```

Keep a noisy server's output out of cerberus's logs without touching the process. The setting lasts until the next `reload`, which goes back to `silent` from the config.
