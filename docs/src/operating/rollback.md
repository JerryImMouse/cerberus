# Rolling back and pinning

## Rolling back a bad build

Every update keeps the build it replaced in `instances/<key>/bin.prev`. When the new one misbehaves:

```bash
cerberus rollback mymain
```

```text
rolled back from 4f2a91c to 3b07e15; updates skip 4f2a91c from now on
```

A running server is stopped the normal way, switched to the previous build and started again; a stopped server stays stopped. The version you left is **skipped**: `cerberus update` and Robust.Cdn notifications won't install it again, but the next newer build installs as usual. Run `rollback` again to go back to the version you left.

`rollback` fails when there's no previous build, for example right after the first install, or when the server is pinned.

## Rolling back automatically

```toml
[servers.mymain]
update.auto_rollback_after = 3
```

A freshly installed build that fails that many times in a row (crashes, loses its heartbeat or fails to start) without ever staying up for `healthy_after_secs` is rolled back and started again right away. It's off unless set.

A build that has stayed up once is considered good and is never rolled back automatically. The count is kept in memory, so a daemon restart in the middle of it starts over.

## Pinning a version

```toml
[servers.mymain]
update.pin = "3b07e15"
```

The pinned version must be in the manifest. On the next start, a server running another version installs the pinned one; updates never move away from it; `rollback` refuses until you remove the pin. If the pinned version can't be installed, the current build starts anyway and the error is logged.

Remove the pin and `reload` to go back to following the newest build.

## Seeing where you are

```bash
cerberus status mymain
```

```json
"builds": {
  "current": "3b07e15",
  "previous": "4f2a91c",
  "skipped": "4f2a91c",
  "pinned": null
}
```

Rollbacks are recorded in history, sent as `rolled_back` [notifications](../monitoring/notifications.md) and counted in `cerberus_instance_rollbacks_total`.
