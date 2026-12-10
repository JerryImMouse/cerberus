# Notifications

Cerberus can post to Discord and Telegram when something happens to a server.

```toml
[notifications.discord]
type = "discord"
webhook = "https://discord.com/api/webhooks/..."

[notifications.ops]
type = "telegram"
bot_token = "123456:ABC..."
chat_id = -1001234567890
events = ["crashed", "heartbeat_lost", "start_failed", "rolled_back"]
servers = ["mymain"]
```

Each `[notifications.<name>]` is one notifier; the name only shows up in logs and `test-notify`.

## Events

| Event | When | Includes |
|---|---|---|
| `crashed` | A server exited with an error. | the last lines it printed |
| `heartbeat_lost` | A server stopped pinging and was killed. | the last lines it printed, and the path of its [dump](../operating/supervision.md#dumps-of-hung-servers) |
| `start_failed` | A server couldn't be installed or started. | the reason |
| `recovered` | A server that had been failing stayed up for `healthy_after_secs`. | |
| `rolled_back` | A build was rolled back, by you or automatically. | from and to |
| `update_installed` | A new build was installed. | from and to |
| `update_failed` | An update couldn't be installed. | the reason |

`events` and `servers` narrow what a notifier gets; without them it gets every event for every server.

A server that keeps failing is reported for its first three failures in a row; the third says so, and the rest are muted until it recovers, which sends `recovered`. A crash loop doesn't post every minute.

## Discord

`webhook` is the URL from Server Settings → Integrations → Webhooks. Messages never ping anyone, even if a server's output contains `@everyone`.

## Telegram

- `bot_token` is from [@BotFather](https://t.me/BotFather).
- `chat_id` is the chat to post to: a number, `-100...` for groups and channels, or `"@channelname"`. Add the bot to the chat first.
- `api_url` points at a Bot API mirror or [your own Bot API server](https://github.com/tdlib/telegram-bot-api) instead of `https://api.telegram.org`.

## Through a proxy

Where Discord or Telegram are blocked, send a notifier through a proxy:

```toml
proxy = "socks5h://user:pass@127.0.0.1:1080"
```

`http://`, `https://`, `socks5://` and `socks5h://` are supported. With `socks5h`, the proxy resolves host names too, which is what you want when DNS is filtered as well. A proxy applies to its notifier only; downloads from your CDN don't use it.

## Delivery

Notifications are sent in the background. Each notifier has its own queue, so a slow or blocked one never delays a restart or another notifier. Network errors, rate limits and server errors are retried a few times, honouring `Retry-After`. Failures are logged without the webhook URL or bot token.

## Checking the setup

```bash
cerberus test-notify
```

```text
discord: sent
ops: failed: error sending request
```

Sends a test message through every notifier, proxies included, and reports each one. It exits with an error if any failed. `reload` picks up changes to `[notifications]`.
