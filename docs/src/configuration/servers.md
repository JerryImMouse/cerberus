# Servers

Each `[servers.<key>]` table describes one game server. The key is its name everywhere: `cerberus restart mymain`, `/instances/mymain/status`, `key="mymain"` in metrics, and `instances/mymain/` on disk. Keep it short and use letters, digits, `-` and `_`.

```toml
[servers.mymain]
name = "My Main Server"
api.token = "another-random-string"
api.port = 1212
update.type = "manifest"
update.manifest_url = "https://wizards.cdn.spacestation14.com/fork/wizards/manifest"
```

## Identity and the game server's API

`name` is a display name shown by `list`, `status`, the dashboards and notifications.

`api.token` is the secret the game server proves itself with. Cerberus hands it to the server when it starts it, and the server sends it back with every heartbeat. Robust.Cdn uses it too, to tell cerberus a new build is out. Make it long and random.

`api.port` is the game server's own status port, the one in its `config.toml`. Cerberus uses it to ask the server to shut down or to update, and to watch for the end of a round. Without it, cerberus can still run the server but has to stop it with signals, and `restart --at-round-end` isn't available. [Game server protocol](../reference/protocol.md) has the details.

## Builds

```toml
update.type = "manifest"
update.manifest_url = "https://cdn.example.com/fork/myfork/manifest"
```

The manifest is the `builds` JSON that [Robust.Cdn](https://github.com/space-wizards/SS14.Robust.Cdn) publishes for a fork. Cerberus installs the newest build for its platform and verifies its sha256. Use `https://`: the hash comes from the same manifest, so over plain http anyone on the way could hand cerberus a different build along with a matching hash.

A private CDN with Basic auth:

```toml
[servers.mymain.update.authentication]
username = "myuser"
password = "mypass"
```

The credentials are sent to the manifest's own host (same scheme, host and port) and to builds served from it, never anywhere else the manifest points. If your builds are on another host that needs them too, list it:

```toml
hosts = ["files.example.com"]
```

`update.pin` and `update.auto_rollback_after` are covered in [Rolling back and pinning](../operating/rollback.md).

## How the server is started

By default cerberus runs `bin/Robust.Server` from the build, in the server's directory `instances/<key>/`, as:

```text
bin/Robust.Server --cvar watchdog.key=<key> --cvar watchdog.baseUrl=<admin API>
                  --config-file config.toml --data-dir data <arguments...>
```

with `ROBUST_CVAR_watchdog__token=<api.token>` in its environment, kept off the command line so it doesn't show up in `ps`. Put the server's `config.toml` in `instances/<key>/`.

To change that:

```toml
run_command = "bin/Robust.Server"     # relative to instances/<key>/, or absolute
arguments = ["--cvar", "log.enabled=true"]

[servers.mymain.environment]
DOTNET_gcServer = "1"
```

`arguments` are added after cerberus's own; `environment` adds variables.

The server runs in a process group of its own. Stopping or killing it reaches everything it started, so a wrapper script that runs the real server without `exec` doesn't leave it behind holding the port, and anything still left when the server exits is killed too.

## Pinning to CPUs

On Linux, a server can be limited to some CPUs:

```toml
cpus = "0-2,16-18"
```

The affinity is set in the child before it starts, so the .NET runtime sees only those CPUs when it sizes its GC heaps and thread pool; `DOTNET_PROCESSOR_COUNT` isn't needed. The CPUs must be available to cerberus (inside the container's cpuset, under Docker). On other platforms the option is ignored with a warning.

## Restarts and health

```toml
heartbeat_timeout = 60      # seconds without a ping before the server is killed; 0 = never
restart_min_secs = 1        # backoff after the first failure
restart_max_secs = 60       # longest backoff
healthy_after_secs = 30     # up this long and the failure count starts over
autostart = true            # false = stay stopped until `cerberus start`
silent = false              # true = keep the server's output out of the logs
crash_output_lines = 50     # output lines kept with each crash; 0 = none
```

[How supervision works](../operating/supervision.md) explains what these do.

`autostart = false` suits sandbox and mapping servers you bring up on demand: the server stays stopped until `cerberus start <key>` and is supervised as usual after that.

A hung server can be dumped before it's killed, so you can see later why it hung; see [Dumps of hung servers](../operating/supervision.md#dumps-of-hung-servers).

`silent` drops the server's stdout and stderr from cerberus's logs and Loki. The output is still kept for crash history and still available in `cerberus logs -f`. `cerberus silence` and `unsilence` toggle it at runtime until the next `reload`.

## Scheduled restarts

```toml
restart_schedule = "0 6 * * *"   # every day at 06:00
```

A cron expression: minute, hour, day of month, month, day of week. `"0 6,18 * * *"` restarts twice a day, `"30 5 * * MON"` on Monday mornings.

A scheduled restart doesn't cut a round short: cerberus waits for the round to end, the same as `restart --at-round-end`. A server that has been up for less than an hour, after a crash for example, skips that restart. `cancel-restart` drops one that's waiting, and `status` shows when the next one is due under `next_scheduled_restart`. A new schedule applies on `reload`.

It needs `api.port` to see when the round ends, and cerberus refuses a config that has `restart_schedule` without it.

The times are in cerberus's local time zone. A Docker container runs in UTC unless you set `TZ` on the `cerberus` service:

```yaml
    environment:
      TZ: Europe/Moscow
```
