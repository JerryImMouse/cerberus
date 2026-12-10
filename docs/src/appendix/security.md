# Security

## The admin API

The API is plain HTTP, and the admin token travels in every request. Anyone who can see that traffic can control every server.

- Bind it to `127.0.0.1` when only local game servers and a local CLI use it.
- Put it behind a TLS reverse proxy when a remote CLI or Robust.Cdn on another host needs it.
- Use a long random token: `openssl rand -hex 32`.

Cerberus warns at startup about a non-loopback bind and about weak or example tokens.

`/health` and `/metrics` need no token. Metrics reveal your server keys, names, versions, states and player counts; keep them off the public internet too.

## The monitoring stack

The compose file's Prometheus, Loki and Grafana have no authentication, and Grafana lets anyone in as an admin, so they listen on `127.0.0.1` only. Reach them over an SSH tunnel, or set up Grafana logins before publishing its port; see [What's running](../getting-started/docker.md#whats-running).

## Game server tokens

Each server's `api.token` lets whoever has it send heartbeats for that server, which can hide a hang, and trigger its update. It reaches the server through its environment rather than its command line, so other users on the host can't read it from `ps`. Cerberus warns about short tokens and the examples from these docs.

## Builds

A build is code cerberus will run, so where it comes from matters:

- Use `https://` for `manifest_url`. The sha256 that verifies a build comes from the manifest, so over plain http someone on the network path could replace both. Cerberus warns about plain-http manifests that aren't on localhost.
- CDN credentials are sent only to the manifest's own host, plus any you list in `hosts`, never to wherever a manifest points.
- Archives are unpacked so that nothing ends up outside the build's directory.

## Dumps

A [dump of a hung server](../operating/supervision.md#dumps-of-hung-servers) holds its memory: its `api.token`, database passwords, players' IP addresses and chat. Only cerberus's user can read the files or list the `dumps/` directory. Treat a `heap` or `full` dump like the server's secrets, and hand others a `triage` dump instead.

## Server output

A game server's output can contain anything, including text from players. Cerberus treats it as untrusted wherever it reaches a terminal: `cerberus logs`, `cerberus history -o` and the console log escape control characters instead of passing them on.

## Notifications

Webhook URLs and bot tokens are secrets. Errors are logged without them, and Discord messages can't mention anyone.
