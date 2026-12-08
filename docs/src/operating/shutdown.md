# Shutting down

SIGTERM or Ctrl-C stops cerberus gracefully:

1. every server is stopped the way `cerberus stop` stops it: asked to shut down over its API with a 15 second grace, or sent SIGTERM with 30 seconds when that's not possible, and killed if it's still running after that;
2. open `cerberus logs -f` streams are closed;
3. pending logs are sent to Loki, and cerberus exits.

Servers stop in parallel, so the whole shutdown takes about as long as the slowest server. A server being installed has its download cancelled.

**A second SIGTERM or Ctrl-C** kills every game server cerberus started and exits at once, for when a graceful shutdown takes too long.

`cerberus shutdown` does the same as SIGTERM, from the CLI or another machine.

## At the end of the round

```bash
cerberus shutdown --at-round-end --reason "Updating, back in a few minutes" --timeout 2h
cerberus shutdown --cancel
```

Each server stops when its round is over, as with [`stop --at-round-end`](commands.md#stopping-at-the-end-of-the-round), and cerberus exits once they all have. Servers that aren't running, and those without `api.port`, stop right away. A server started or restarted in the meantime is asked to stop at the end of its round too. With `--timeout`, servers still playing by then are stopped anyway.

A server whose round ends early stays down until the last one finishes. Otherwise it would start a new round and the wait would start over. Without `--reason`, its players are told so, the same way as with `stop --all`: who is still playing, or that you'll be back in a few minutes once it's the last.

`--cancel` calls it off: pending stops are dropped and the servers it already stopped start again. `--wait` keeps the command running until cerberus has exited.

## Upgrading without cutting rounds short

Under systemd, replace the binary, then:

```bash
cerberus shutdown --at-round-end --timeout 2h
```

cerberus exits once every round is over, and systemd starts the new binary, given `Restart=always`.

Under Docker that doesn't work: the restart policy would start the same container on the old image again. Stop the servers at the end of their rounds instead, and let Compose replace the container once they're down:

```bash
nohup sh -c 'docker compose pull \
  && docker compose exec -T cerberus cerberus stop --all --at-round-end --timeout 2h --wait \
  && docker compose up -d' > upgrade.log 2>&1 &
```

This runs in the background, so you can log out; `upgrade.log` shows the servers as they stop. Once they're all down, `docker compose up -d` replaces a container with nothing left to interrupt.

## Under Docker

`docker stop` sends SIGTERM, waits for the container's stop timeout and then kills it. Give cerberus enough time to stop your servers: the compose file sets `stop_grace_period: 45s`. Docker's default is 10 seconds.

## Under systemd

`systemctl stop` sends SIGTERM and waits `TimeoutStopSec`, 90 seconds by default, which is enough.
