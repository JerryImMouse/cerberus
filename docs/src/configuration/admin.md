# Admin API

```toml
[admin]
bind = "0.0.0.0:5000"
token = "replace-with: openssl rand -hex 32"
```

`bind` is the address the HTTP API listens on. Everything goes through it: the CLI, heartbeats from your game servers, update notifications from Robust.Cdn, Prometheus scrapes.

If cerberus can't listen there, because the port is taken or `bind` isn't an `ip:port`, it exits with the error before starting any server. Without the API, game servers couldn't send their heartbeats and would be killed for it.

`token` is the admin token. Every admin request needs it as `Authorization: Bearer <token>`. Without a token the admin API refuses everything; heartbeats and metrics still work.

## Choosing the address

Game servers send heartbeats to the address in `bind`, with `0.0.0.0` and `[::]` replaced by `127.0.0.1`, so game servers always reach cerberus on the same machine.

- **On a bare host** where only local game servers and the CLI on that host use the API, bind `127.0.0.1:5000`.
- **In Docker**, bind `0.0.0.0:5000` so the published port reaches it, and publish it only where it needs to go (for example `127.0.0.1:5000:5000`).
- **For a CLI on another machine, or Robust.Cdn on another host**, put the API behind a TLS reverse proxy. It is plain HTTP, and the admin token would otherwise cross the network in the clear.

The default is `0.0.0.0:5000`, and cerberus warns at startup whenever it listens on a non-loopback address.

## Choosing a token

```bash
openssl rand -hex 32
```

Cerberus warns when the token is one of the examples from these docs or shorter than 16 characters.
