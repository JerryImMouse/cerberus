# History and crash output

Cerberus records everything that happens to a server in its database: every start, exit, crash, lost heartbeat, failed start, rollback and command.

```bash
cerberus history mymain -n 20
```

```text
TIMESTAMP            KIND             DETAIL
2026-12-07 03:12:44  start            pid=48211 version=4f2a91c
2026-12-07 03:12:41  crashed          status=exit status: 134 uptime_s=5402
2026-12-07 01:42:39  start            pid=47790 version=4f2a91c
2026-12-07 01:40:02  admin            restart
```

Newest first, 50 entries by default, at most 1000. Times are UTC.

| Kind | When |
|---|---|
| `start` | The server was started. |
| `clean_exit` | It exited with status 0, for example after an in-game `shutdown`. |
| `crashed` | It exited with any other status or a signal. |
| `heartbeat_lost` | It stopped pinging and was killed. With [hang dumps](../operating/supervision.md#dumps-of-hung-servers) on, `dump=` holds the dump's path, or `dump_failed=` why there is none. |
| `spawn_failed` | It couldn't be started. |
| `rollback` | It was rolled back, `by=operator` or `by=auto`. |
| `admin` | A command: `start`, `stop`, `restart`, `update` and so on. |

## What it printed before it died

A crash or a lost heartbeat is kept with the last lines the server printed, usually the exception that killed it:

```bash
cerberus history mymain -o
```

```text
2026-12-07 03:12:41  crashed          status=exit status: 134 uptime_s=5402
    Unhandled exception. System.NullReferenceException: Object reference not set to an instance of an object.
       at Content.Server.GameTicking.GameTicker.StartRound(Boolean force)
```

How many lines are kept is `crash_output_lines`, 50 by default; 0 turns it off. Output is kept even for silenced servers. Only the newest 20 crashes of each server keep their output, so a crash loop doesn't grow the database; the entries themselves stay.

The HTTP API returns the same as `output` on each entry: `GET /instances/{key}/history?limit=50`.

## Live output

```bash
cerberus logs -f mymain
```

Streams the server's output as it comes, silenced or not. A slow connection gets `[lagged N]` where it missed lines rather than holding the server up. Control characters in the output are shown escaped, so a server can't drive your terminal.
