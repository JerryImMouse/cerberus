# Versions and upgrading

Cerberus follows [semantic versioning](https://semver.org). A breaking change, anything that could stop a working setup after an upgrade, only ships in a new major version: config keys and their meaning, the HTTP API and status JSON, CLI commands and output scripts read, metric names, the database, and the game server protocol.

## Docker image tags

Images are published to `ghcr.io/centcom/cerberus`:

| Tag | What you get |
|---|---|
| `:1` | The latest 1.x: fixes and features, never a breaking change. **Use this one.** |
| `:1.2` | The latest 1.2.x: fixes only. |
| `:1.2.3` | Exactly that release. |
| `:latest` | The latest release, a new major version included. Avoid in production. |
| `:edge` | The current `master`, unreleased. For testing. |

Up to 1.2.0 the images were published to `ghcr.io/jerryimmouse/cerberus`. Those tags still pull, but nothing new goes there: change `image:` to `ghcr.io/centcom/cerberus` to keep getting updates. The tags are the same.

## .NET runtime

Game servers run on the .NET runtime inside the image. The tags above have .NET 10. For .NET 11, add `-dotnet11` to any tag: `:1-dotnet11`, `:1.2.3-dotnet11`, `:edge-dotnet11`. Pick the runtime your server builds target.

Building the image yourself, pass any tag of `mcr.microsoft.com/dotnet/runtime`:

```bash
docker compose build --build-arg DOTNET_TAG=11.0-resolute
```

.NET 11 images are only built on Ubuntu 26.04 (`resolute`); there is no `11.0-noble`.

## Upgrading

Within a major version, pull and restart. Database changes only ever add things, so you can also go back to an earlier release of the same major, as far back as 1.1.

To upgrade without interrupting a round, see [Upgrading without cutting rounds short](../operating/shutdown.md#upgrading-without-cutting-rounds-short).

Before a new major version, read the "Breaking changes" in its [release notes](https://github.com/centcom/cerberus/releases), and keep a copy of the database file: once a newer major has migrated it, an older one can't use it.
