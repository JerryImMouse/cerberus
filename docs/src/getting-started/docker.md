# Running with Docker Compose

The repository has a `docker-compose.yml` that runs cerberus next to Prometheus, Loki and Grafana. It's the quickest way to a supervised server with dashboards.

## Start the stack

```bash
git clone https://github.com/centcom/cerberus
cd cerberus
```

Open `cerberus.toml` and describe your server. The sample has one called `syndicate`; at the least, change its tokens and point `update.manifest_url` at your build manifest:

```toml
[admin]
bind = "0.0.0.0:5000"
token = "<output of: openssl rand -hex 32>"

[servers.syndicate]
name = "Syndicate Mothership"
api.token = "<another random string>"
api.port = 1212
update.type = "manifest"
update.manifest_url = "https://wizards.cdn.spacestation14.com/fork/wizards/manifest"
```

[Configuration](../configuration/overview.md) explains every part of this file.

Then bring everything up:

```bash
docker compose up -d --build
```

That builds cerberus from source. To use the published image instead, replace `build:` under the `cerberus` service with:

```yaml
    image: ghcr.io/centcom/cerberus:1
```

[Versions and upgrading](../appendix/versions.md) explains the tags.

On its first start cerberus downloads the newest build from the manifest and starts the server. Check on it:

```bash
docker compose exec cerberus cerberus list
```

## What's running

| Service | Port | What it is |
|---|---|---|
| `cerberus` | 5000 | the watchdog and its HTTP API |
| `cerberus` | 1212 (TCP and UDP) | the game server, which runs inside the cerberus container |
| `prometheus` | 9090, this host only | scrapes cerberus's metrics and evaluates the alert rules |
| `loki` | 3100, this host only | stores logs, if you enable `[logging.loki]` |
| `grafana` | 3000, this host only | dashboards; anonymous admin, no login |

Prometheus, Loki and Grafana listen on `127.0.0.1` only: Grafana lets anyone in as an admin, and with it read every server's logs. To open them from your own machine, tunnel the ports over SSH:

```bash
ssh -L 3000:localhost:3000 -L 9090:localhost:9090 you@your-server
```

and browse to `http://localhost:3000`. To put Grafana on the network instead, give it real logins first: drop the `GF_AUTH_ANONYMOUS_*` and `GF_AUTH_DISABLE_LOGIN_FORM` settings and set an admin password.

Game servers run as processes inside the cerberus container, so their ports are published on the `cerberus` service. Add a port mapping there for every server you configure.

## Where things are kept

Two volumes hold everything that should survive a restart:

- `cerberus-instances` at `/app/instances`: one directory per server with its build (`bin/`), the previous build (`bin.prev/`) and whatever the server keeps in its working directory, such as its `config.toml` and `data/`.
- `cerberus-db` at `/app/data`: the SQLite database with installed versions and history.

`cerberus.toml` is mounted read-only from the repository. Edit it on the host and run `cerberus reload` to apply what can be applied without a restart; see [Reloading the config](../operating/reload.md).

## Stopping

```bash
docker compose down
```

Cerberus asks every server to shut down, waits for them, and exits. The compose file gives it 45 seconds to do that before Docker kills the container. If you run the image yourself with `docker run`, pass `--stop-timeout 45`, since Docker's default of 10 seconds is shorter than a graceful server shutdown can take.
