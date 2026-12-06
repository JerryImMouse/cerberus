# The CLI on your own machine

The cerberus binary is both the daemon and the CLI. On the host that runs the daemon, `cerberus list` works without any setup: it reads `cerberus.toml` for the API address and admin token.

To control cerberus from somewhere else, build a CLI-only binary. It leaves out the daemon and everything it needs, and comes out at about 6 MiB:

```bash
cargo build --release --no-default-features
```

Put `target/release/cerberus` somewhere on your `PATH`.

## Pointing it at your daemons

Create `~/.config/cerberus/cli.toml` (or `$XDG_CONFIG_HOME/cerberus/cli.toml`):

```toml
default = "prod"

[daemons.prod]
api = "https://cerberus.example.com"
token = "..."

[daemons.staging]
api = "https://staging.example.com"
token = "..."
```

Each daemon has the URL of its admin API and its admin token. The API is plain HTTP, so reach a remote daemon through a TLS reverse proxy; see [Security](../appendix/security.md).

Now:

```bash
cerberus list                       # every server on every daemon, as prod/mymain, staging/mymain
cerberus --daemon staging list      # just staging, keys without the prefix
cerberus restart prod/mymain        # a server on a named daemon
cerberus restart mymain             # on the default daemon
```

A target is `key` or `daemon/key`. A bare key goes to `default`; if there's no `default` and more than one daemon, you have to name one.

## One-off overrides

`--api` and `--token` together point a single command at any daemon and ignore `cli.toml`:

```bash
cerberus --api https://cerberus.example.com --token "$TOKEN" status mymain
```

They only work as a pair. Giving just one is an error, so a half-typed override never goes to your default daemon instead.

## Shell completion

```bash
cerberus completions bash > ~/.local/share/bash-completion/completions/cerberus
cerberus completions zsh  > "${fpath[1]}/_cerberus"
cerberus completions fish > ~/.config/fish/completions/cerberus.fish
```
