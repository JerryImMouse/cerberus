use std::time::Duration;

use reqwest::{Client, StatusCode, header::RETRY_AFTER};
use url::Url;

use super::{Event, render};
use crate::config::{NotifierConfig, NotifyTarget};

const ATTEMPTS: u32 = 3;
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);
const RETRY_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(2)
};

pub(super) struct Target {
    client: Client,
    kind: Kind,
}

enum Kind {
    Discord { webhook: Url },
    Telegram { send_message: Url, chat_id: String },
}

enum Failure {
    Retry { reason: String, wait: Duration },
    Fatal(String),
}

impl Target {
    pub(super) fn build(cfg: &NotifierConfig) -> Result<Self, String> {
        let mut client = Client::builder()
            .user_agent("cerberus")
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15));
        if let Some(proxy) = &cfg.proxy {
            let proxy = reqwest::Proxy::all(proxy.as_str()).map_err(redact)?;
            client = client.proxy(proxy);
        }
        let client = client.build().map_err(redact)?;
        let kind = match &cfg.target {
            NotifyTarget::Discord { webhook } => Kind::Discord {
                webhook: webhook.clone(),
            },
            NotifyTarget::Telegram {
                bot_token,
                chat_id,
                api_url,
            } => {
                let base = api_url.as_str().trim_end_matches('/');
                let send_message = format!("{base}/bot{bot_token}/sendMessage")
                    .parse()
                    .map_err(|_| "telegram api_url and bot_token don't make a valid url")?;
                Kind::Telegram {
                    send_message,
                    chat_id: chat_id.to_string(),
                }
            }
        };
        Ok(Self { client, kind })
    }

    pub(super) async fn deliver(&self, event: &Event) -> Result<(), String> {
        let mut attempt = 1;
        loop {
            match self.post(event).await {
                Ok(()) => return Ok(()),
                Err(Failure::Fatal(reason)) => return Err(reason),
                Err(Failure::Retry { reason, .. }) if attempt == ATTEMPTS => return Err(reason),
                Err(Failure::Retry { wait, .. }) => tokio::time::sleep(wait).await,
            }
            attempt += 1;
        }
    }

    async fn post(&self, event: &Event) -> Result<(), Failure> {
        let request = match &self.kind {
            Kind::Discord { webhook } => {
                self.client.post(webhook.clone()).json(&serde_json::json!({
                    "username": "cerberus",
                    "content": render::discord(event),
                    // mentions in a server's output must not ping anyone
                    "allowed_mentions": { "parse": [] },
                }))
            }
            Kind::Telegram {
                send_message,
                chat_id,
            } => self
                .client
                .post(send_message.clone())
                .json(&serde_json::json!({
                    "chat_id": chat_id,
                    "text": render::telegram(event),
                    "parse_mode": "HTML",
                    "link_preview_options": { "is_disabled": true },
                })),
        };
        let res = request.send().await.map_err(|e| Failure::Retry {
            reason: redact(e),
            wait: RETRY_WAIT,
        })?;
        let status = res.status();
        if status.is_success() {
            return Ok(());
        }
        let wait = res
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse::<f64>().ok())
            .map(|s| Duration::from_secs_f64(s.max(0.0)).min(MAX_RETRY_WAIT))
            .unwrap_or(RETRY_WAIT);
        let body: String = res
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        let reason = format!("{status}: {body}");
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            Err(Failure::Retry { reason, wait })
        } else {
            Err(Failure::Fatal(reason))
        }
    }
}

// the url holds the webhook secret or the bot token
fn redact(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

#[cfg(test)]
mod test {
    use std::sync::{Arc, Mutex};

    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, StatusCode, Uri},
        response::IntoResponse,
    };

    use super::*;
    use crate::config::EventKind;

    #[derive(Debug, Clone)]
    struct Seen {
        uri: String,
        host: String,
        body: serde_json::Value,
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    // answers with `replies` in turn, then 204
    async fn stub(replies: Vec<(StatusCode, &'static str)>) -> (u16, Log) {
        let log: Log = Default::default();
        let replies = Arc::new(Mutex::new(replies.into_iter()));
        let record = log.clone();
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let (record, replies) = (record.clone(), replies.clone());
            async move {
                record.lock().unwrap().push(Seen {
                    uri: uri.to_string(),
                    host: headers["host"].to_str().unwrap().to_string(),
                    body: serde_json::from_slice(&body).unwrap(),
                });
                match replies.lock().unwrap().next() {
                    Some((status, retry_after)) => {
                        (status, [(RETRY_AFTER, retry_after)]).into_response()
                    }
                    None => StatusCode::NO_CONTENT.into_response(),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (port, log)
    }

    fn target(toml: &str) -> Target {
        Target::build(&toml::from_str(toml).unwrap()).unwrap()
    }

    fn event() -> Event {
        Event {
            kind: EventKind::Crashed,
            server: "main".into(),
            name: "main".into(),
            text: "exit status: 1".into(),
            output: Some("boom".into()),
        }
    }

    #[tokio::test]
    async fn discord_goes_through_the_proxy() {
        let (proxy, seen) = stub(vec![]).await;
        // the webhook host doesn't resolve, so only the proxy can deliver it
        let discord = target(&format!(
            "type = \"discord\"\nwebhook = \"http://discord.invalid/api/webhooks/1/secret\"\n\
             proxy = \"http://127.0.0.1:{proxy}\""
        ));
        discord.deliver(&event()).await.unwrap();
        let seen = seen.lock().unwrap()[0].clone();
        assert_eq!(seen.host, "discord.invalid");
        assert!(seen.uri.ends_with("/api/webhooks/1/secret"), "{}", seen.uri);
        assert!(
            seen.body["content"]
                .as_str()
                .unwrap()
                .contains("main crashed")
        );
        assert_eq!(
            seen.body["allowed_mentions"]["parse"],
            serde_json::json!([])
        );
    }

    #[tokio::test]
    async fn telegram_posts_to_send_message() {
        let (api, seen) = stub(vec![]).await;
        let telegram = target(&format!(
            "type = \"telegram\"\nbot_token = \"123:abc\"\nchat_id = -100\n\
             api_url = \"http://127.0.0.1:{api}/\""
        ));
        telegram.deliver(&event()).await.unwrap();
        let seen = seen.lock().unwrap()[0].clone();
        assert_eq!(seen.uri, "/bot123:abc/sendMessage");
        assert_eq!(seen.body["chat_id"], "-100");
        assert_eq!(seen.body["parse_mode"], "HTML");
    }

    #[tokio::test]
    async fn rate_limits_and_server_errors_are_retried() {
        let (api, seen) = stub(vec![
            (StatusCode::TOO_MANY_REQUESTS, "0"),
            (StatusCode::BAD_GATEWAY, "0"),
        ])
        .await;
        let discord = target(&format!(
            "type = \"discord\"\nwebhook = \"http://127.0.0.1:{api}/hook\""
        ));
        discord.deliver(&event()).await.unwrap();
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn rejected_message_is_not_retried() {
        let (api, seen) = stub(vec![(StatusCode::BAD_REQUEST, "0")]).await;
        let discord = target(&format!(
            "type = \"discord\"\nwebhook = \"http://127.0.0.1:{api}/hook\""
        ));
        let err = discord.deliver(&event()).await.unwrap_err();
        assert!(err.starts_with("400"), "{err}");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn errors_never_show_the_secret() {
        // nothing listens on port 1
        for toml in [
            "type = \"discord\"\nwebhook = \"http://127.0.0.1:1/api/webhooks/1/SECRET\"",
            "type = \"telegram\"\nbot_token = \"SECRET\"\nchat_id = 1\napi_url = \"http://127.0.0.1:1\"",
        ] {
            let err = target(toml).deliver(&event()).await.unwrap_err();
            assert!(!err.contains("SECRET"), "{err}");
        }
    }
}
