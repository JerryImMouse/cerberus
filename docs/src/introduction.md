# Introduction

<p align="center"><img src="images/wordmark.svg" alt="cerberus" width="420"></p>

Cerberus is a watchdog for [Space Station 14](https://spacestation14.com) servers. It starts your game servers, keeps them running, updates them from a build manifest, and gives you a CLI and an HTTP API to control them.

It does the same job as the official [SS14.Watchdog](https://github.com/space-wizards/SS14.Watchdog) and talks to game servers the same way, so your servers need no changes. Its own settings live in `cerberus.toml` rather than `appsettings.yml`.

## Why cerberus and not SS14.Watchdog?

Both restart a server that crashes or stops sending heartbeats, install builds from a Robust.Cdn manifest, and tell Discord when something goes wrong. Cerberus is for you if you also want:

- **Docker.** Cerberus ships as an image with the .NET runtime inside, plus a compose file with Prometheus, Loki and Grafana. SS14.Watchdog is built from source with the .NET SDK.
- **A server that keeps trying.** A server that keeps crashing backs off and is retried for as long as it takes. SS14.Watchdog restarts a crashed server at once, and after three failed starts in a row it waits for a new build.
- **A CLI.** `cerberus restart main` instead of curl with Basic auth, on the host or from your laptop, and across several hosts at once.
- **Rollbacks without a download.** The previous build stays on disk, so `cerberus rollback` is instant, and cerberus rolls back on its own when a fresh build keeps crashing, then skips that build. A server can also be pinned to a version.
- **Maintenance between rounds.** Restarts on a schedule, and stopping every server, or cerberus itself, once their rounds are over, with players told when you'll be back.
- **History and metrics.** Every start, crash and command is kept with the last lines the server printed before it died. Notifications go to Discord and Telegram, and Prometheus metrics come with ready-made Grafana dashboards and alert rules.

Stay with SS14.Watchdog if you need:

- updates from Git, Jenkins, a local folder or the Dummy provider: cerberus installs from a manifest only;
- game servers that keep running while the watchdog itself restarts (`PersistServers`): cerberus stops its servers when it stops, and waits for the end of the round instead;
- a memory dump of a server that hangs (`DumpOnTimeout`);
- Windows: cerberus is built and tested on Linux;
- the watchdog the Space Wizards maintain and document.

## How this book is organised

[Getting started](getting-started/docker.md) gets a server running, with Docker or without, and sets up the CLI on your own machine.

[Running servers](configuration/overview.md) covers the config file and what cerberus does with your servers: how it restarts them, how updates and rollbacks work, and how to reload or shut down.

[Keeping an eye on it](monitoring/history.md) is about knowing what your servers are doing: history, notifications, metrics and dashboards.

The [reference](reference/cli.md) lists every CLI command, HTTP route and config key.

## Getting help

Cerberus lives at [github.com/centcom/cerberus](https://github.com/centcom/cerberus). Report bugs and ask questions in its issues. Every page here has an edit button in the top right if something is wrong or unclear.

Want to help with the code or the translation? [CONTRIBUTING.md](https://github.com/centcom/cerberus/blob/master/CONTRIBUTING.md) has what you need to get started.
