# Shutting down

SIGTERM or Ctrl-C stops cerberus gracefully:

1. every server is stopped the way `cerberus stop` stops it: asked to shut down over its API with a 15 second grace, or sent SIGTERM with 30 seconds when that's not possible, and killed if it's still running after that;
2. open `cerberus logs -f` streams are closed;
3. pending logs are sent to Loki, and cerberus exits.

Servers stop in parallel, so the whole shutdown takes about as long as the slowest server. A server being installed has its download cancelled.

**A second SIGTERM or Ctrl-C** kills every game server cerberus started and exits at once, for when a graceful shutdown takes too long.

## Under Docker

`docker stop` sends SIGTERM, waits for the container's stop timeout and then kills it. Give cerberus enough time to stop your servers: the compose file sets `stop_grace_period: 45s`. Docker's default is 10 seconds.

## Under systemd

`systemctl stop` sends SIGTERM and waits `TimeoutStopSec`, 90 seconds by default, which is enough.
