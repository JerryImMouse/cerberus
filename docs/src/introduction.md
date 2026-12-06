# Introduction

<p align="center"><img src="images/wordmark.svg" alt="cerberus" width="420"></p>

Cerberus is a watchdog for [Space Station 14](https://spacestation14.com) servers. It starts your game servers, keeps them running, updates them from a build manifest, and gives you a CLI and an HTTP API to control them.

It does the same job as the official [SS14.Watchdog](https://github.com/space-wizards/SS14.Watchdog) and talks to game servers the same way, so an existing SS14 server config works unchanged. What it adds:

- **It doesn't leave a crashed server dead.** A server that exits is started again. One that keeps crashing backs off instead of hammering the CDN, and one that hangs without crashing is noticed by its missing heartbeats and killed.
- **Docker first.** Cerberus ships as an image with the .NET runtime inside, plus a compose file with Prometheus, Loki and Grafana.
- **A CLI that reaches every host.** The same binary is the daemon and the CLI. A CLI-only build on your laptop can talk to several cerberus hosts at once.
- **Bad builds are one command away from undone.** An update keeps the previous build; `cerberus rollback` goes back to it, or cerberus does it on its own when a fresh build keeps crashing.
- **You find out what happened.** Every start, crash and command is kept in a history with the last lines the server printed before it died. Crashes can go to Discord or Telegram, and metrics come with ready-made Grafana dashboards and alert rules.

## How this book is organised

[Getting started](getting-started/docker.md) gets a server running, with Docker or without, and sets up the CLI on your own machine.

[Running servers](configuration/overview.md) covers the config file and what cerberus does with your servers: how it restarts them, how updates and rollbacks work, and how to reload or shut down.

[Keeping an eye on it](monitoring/history.md) is about knowing what your servers are doing: history, notifications, metrics and dashboards.

The [reference](reference/cli.md) lists every CLI command, HTTP route and config key.

## Getting help

Cerberus lives at [github.com/JerryImMouse/cerberus](https://github.com/JerryImMouse/cerberus). Report bugs and ask questions in its issues. Every page here has an edit button in the top right if something is wrong or unclear.
