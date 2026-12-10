# Grafana dashboards and alerts

## Dashboards

The repository ships two dashboards in `grafana/dashboards/`. The compose stack loads them into a **Cerberus** folder at `http://localhost:3000`.

**Cerberus overview** shows every server: how many run, are down or stopped; crashes, lost heartbeats and rollbacks over the last day; a table with each server's state, players, version, uptime and last heartbeat; a timeline of states; and failures and starts over time. Rollbacks appear as annotations. Click a server in the table to open it.

**Cerberus instance** shows one server: its state, version and uptime, the same timeline and charts, its players over time with a mark at each new round, and its logs from Loki. The logs need [`[logging.loki]`](../configuration/logging.md#loki) enabled.

Both pick their datasources from variables at the top, so they also work in your own Grafana: Dashboards → New → Import, then choose the JSON file and your Prometheus and Loki datasources.

The copies the compose stack loads are read-only and follow the files in the repository. To change one, save it as a copy.

## Alerts

`prometheus/alerts.yml` has alert rules, loaded by the compose Prometheus:

| Alert | Fires when | Severity |
|---|---|---|
| `CerberusDown` | Prometheus can't scrape cerberus for a minute. | critical |
| `CerberusServerNotRunning` | A server has been backing off or failing for 10 minutes. | critical |
| `CerberusServerCrashLooping` | A server crashed or lost its heartbeat 3 times in 15 minutes. | warning |
| `CerberusHeartbeatLost` | A server was killed for missing heartbeats. | warning |
| `CerberusRolledBack` | A server was rolled back. | info |

The compose stack has no Alertmanager. Firing alerts show up in Prometheus at `http://localhost:9090/alerts`; to get them somewhere, point an Alertmanager at Prometheus, or recreate them in Grafana alerting. For Discord or Telegram without either, cerberus's own [notifications](notifications.md) cover the same events.

`prometheus/alerts_test.yml` tests the rules:

```bash
promtool test rules prometheus/alerts_test.yml
```
