# Updates

Cerberus installs builds from the server's manifest: the newest one there, or the pinned one if [`update.pin`](rollback.md#pinning-a-version) is set.

## Asking for an update

```bash
cerberus update mymain
```

What happens depends on the server:

- **No newer build:** nothing. `no update available`.
- **The server is running:** cerberus doesn't interrupt it. It queues the update and asks the server to wind down by itself, the way SS14.Watchdog does, so it restarts at the end of the round. The build is installed when the server next exits, for whatever reason. `update queued; server notified`.
- **The server is stopped or backing off:** the build is installed right away. A stopped server stays stopped; a backing-off one tries the new build on its next attempt.

If the download fails, the update stays queued and is tried again on the next exit, so a CDN hiccup doesn't lose it.

## Checking on a schedule

```toml
[servers.main.update]
check_every_mins = 10
```

Cerberus then does what `cerberus update` does every 10 minutes: a running server gets the update queued and is asked to wind down at the end of its round, a stopped one gets the build installed and stays stopped. A server already told about an update isn't told again. The checks don't show up in the history; an installed build does, and it's [notified](../monitoring/notifications.md) as usual.

Without it, or with `0`, cerberus only checks when asked. A new value applies on `reload`. If Robust.Cdn already [tells cerberus](#updates-from-robustcdn) about new builds, you don't need it.

## Updates from Robust.Cdn

Robust.Cdn can tell cerberus when it publishes a build, the same way it tells SS14.Watchdog. Point it at:

```text
POST http://<cerberus>/instances/<key>/update
```

with HTTP Basic auth, the server's key as the username and its `api.token` as the password. It does exactly what `cerberus update` does.

## What gets installed

A build is downloaded, checked against the sha256 in the manifest, and unpacked next to the current one. Only then does it replace `bin/`, and the build it replaced is kept as `bin.prev/` so you can [roll back](rollback.md). A failed download or a bad archive never touches the installed build.

Every instance keeps two builds on disk, the current and the previous one.

## Private CDNs

See [Servers](../configuration/servers.md#builds) for Basic auth on the manifest and where the credentials are sent.
