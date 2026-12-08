# CLI

```text
cerberus [global options] <command> [arguments]
```

A `<target>` is a server key, or `daemon/key` to name the daemon from your CLI config; see [The CLI on your own machine](../getting-started/remote-cli.md).

## Global options

| Option | Meaning |
|---|---|
| `-c, --config <path>` | The daemon's config file. Default `./cerberus.toml`. The CLI also reads it to find a local daemon when it has no CLI config. |
| `--cli-config <path>` | The CLI config. Default `$XDG_CONFIG_HOME/cerberus/cli.toml` or `~/.config/cerberus/cli.toml`. |
| `-d, --daemon <name>` | Use this daemon from the CLI config. |
| `--api <url>` and `--token <token>` | Talk to this daemon and ignore the CLI config. Only together. |

## Commands

| Command | What it does |
|---|---|
| `daemon` | Run the daemon. The default command of the full build. |
| `list` | Every server on every configured daemon, as JSON. The default of the CLI-only build. |
| `status <target>` | One server's state, version and builds, as JSON. |
| `start <target>` | Start a stopped or backing-off server. Leaves a running one alone. |
| `stop <target> \| --all [--at-round-end [--reason <text>] [--timeout <time>] [--wait]]` | Stop gracefully and keep it stopped, now or at the end of the round. |
| `cancel-stop <target> \| --all` | Drop a pending `--at-round-end` stop. |
| `restart <target> [--reason <text>] [--at-round-end]` | Restart gracefully, now or at the end of the round. |
| `cancel-restart <target>` | Drop a pending `--at-round-end` restart. |
| `force-restart <target>` | Kill and start again. |
| `update <target>` | Install the newest build, or queue it for the next exit if the server is running. |
| `rollback <target>` | Switch to the previous build and skip the current one. |
| `silence <target>` / `unsilence <target>` | Keep the server's output out of the logs, or stop doing so. |
| `history <target> [-n <count>] [-o]` | Recent events, 50 by default; `-o` adds the output before each crash. |
| `logs <target>` | Stream the server's output. `-f` is accepted and is the default. |
| `reload` | Re-read the daemon's config file. |
| `shutdown [--at-round-end [--reason <text>] [--timeout <time>]] [--wait]` | Stop every server and exit the daemon, now or once every round is over. |
| `shutdown --cancel` | Call off a shutdown at the end of the round. |
| `test-notify` | Send a test message through every notifier. |
| `completions <shell>` | Print a completion script for `bash`, `zsh`, `fish`, `elvish` or `powershell`. |

Commands that change something print `ok` when done; `update`, `rollback` and `test-notify` print what happened. A failed request exits with a non-zero status and the daemon's error.
