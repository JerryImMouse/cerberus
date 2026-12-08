# Reloading the config

```bash
cerberus reload
```

Cerberus reads `cerberus.toml` again and applies what it can without disturbing anything that runs.

```json
{
  "applied": ["mymain", "sandbox"],
  "added_ignored": ["newserver"],
  "removed_ignored": [],
  "silenced": []
}
```

## What changes

- **Server settings** are swapped in at once, without touching a running server. What shapes the process itself (`run_command`, `arguments`, `environment`, `cpus`, `heartbeat_timeout`, `healthy_after_secs`, `update.pin`) takes effect at its next start, and so does `api.port`, since the running server listens where it did when it started. The rest applies right away: `name`, backoff limits, `restart_schedule`, and the manifest URL and credentials.
- **A new `api.token`** is used from the server's next start. Until then the running server still sends the token it was started with, and cerberus accepts both, so rotating a token never gets a server killed for missing heartbeats.
- **Silencing** is rebuilt from `silent` in the config, undoing `cerberus silence` and `unsilence`.
- **Notifications** are replaced by the new `[notifications]`.
- **Warnings** for risky server settings are logged again.

## What needs a daemon restart

- **Adding or removing a server.** They're listed under `added_ignored` and `removed_ignored`; a removed server keeps running until the daemon restarts.
- **`[admin]`, `[logging]` and `[database]`.**

A file that doesn't parse is rejected with the error, and the running config stays as it was.
