use serde::Deserialize;

use super::Inner;

impl Inner {
    pub(super) async fn send_shutdown_notification(&self, reason: &str) -> bool {
        // PascalCase field is what ss14 expects
        let body = serde_json::json!({ "Reason": reason });
        self.post_to_game("shutdown", Some(body)).await
    }

    pub(super) async fn send_update_notification(&self) -> bool {
        self.post_to_game("update", None).await
    }

    async fn post_to_game(&self, endpoint: &str, body: Option<serde_json::Value>) -> bool {
        let cfg = self.server();
        let Some(port) = cfg.api.port else {
            tracing::debug!(instance = %self.key, "no api.port; skipping /{endpoint}");
            return false;
        };
        let mut req = self
            .game_client
            .post(format!("http://127.0.0.1:{port}/{endpoint}"))
            .header("WatchdogToken", cfg.api.token.clone());
        if let Some(body) = body {
            req = req.json(&body);
        }
        match req.send().await {
            Ok(res) if res.status().is_success() => true,
            Ok(res) => {
                tracing::warn!(instance = %self.key, status = %res.status(), "server rejected /{endpoint}");
                false
            }
            Err(e) => {
                tracing::debug!(instance = %self.key, error = %e, "/{endpoint} POST failed");
                false
            }
        }
    }

    pub(super) async fn round_over(&self) -> bool {
        let Some(port) = self.server().api.port else {
            return false;
        };
        match fetch_game_status(&self.game_client, port).await {
            Ok(status) => status.round_over(),
            Err(e) => {
                tracing::debug!(instance = %self.key, error = %e, "/status poll failed");
                false
            }
        }
    }
}

#[derive(Deserialize)]
struct GameStatus {
    players: u64,
    run_level: u64,
}

impl GameStatus {
    // run_level 0 is the pre-round lobby
    fn round_over(&self) -> bool {
        self.run_level == 0 || self.players == 0
    }
}

async fn fetch_game_status(
    client: &reqwest::Client,
    port: u16,
) -> Result<GameStatus, reqwest::Error> {
    client
        .get(format!("http://127.0.0.1:{port}/status"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn round_over_in_lobby_or_when_empty() {
        let over = |players, run_level| GameStatus { players, run_level }.round_over();
        assert!(over(30, 0));
        assert!(over(0, 1));
        assert!(over(0, 2));
        assert!(!over(30, 1));
        assert!(!over(30, 2));
    }

    #[tokio::test]
    async fn reads_game_status() {
        let client = reqwest::Client::new();
        let in_round = stub_game_server(r#"{"name":"x","players":12,"run_level":1}"#).await;
        assert!(
            !fetch_game_status(&client, in_round)
                .await
                .unwrap()
                .round_over()
        );
        let lobby = stub_game_server(r#"{"name":"x","players":12,"run_level":0}"#).await;
        assert!(
            fetch_game_status(&client, lobby)
                .await
                .unwrap()
                .round_over()
        );
        let garbage = stub_game_server("not json").await;
        assert!(fetch_game_status(&client, garbage).await.is_err());
    }

    async fn stub_game_server(body: &'static str) -> u16 {
        let app =
            axum::Router::new().route("/status", axum::routing::get(move || async move { body }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    }
}
