use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::Inner;

const WATCH_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(5)
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Game {
    pub players: u64,
    pub round_id: Option<u64>,
    pub round: &'static str,
}

pub(super) type GameSlot = Arc<Mutex<Option<Game>>>;

pub(super) struct GameWatch {
    stop: CancellationToken,
    slot: GameSlot,
}

impl Drop for GameWatch {
    fn drop(&mut self) {
        self.stop.cancel();
        *self.slot.lock().expect("game lock poisoned") = None;
    }
}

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
        let Some(port) = self.game_port() else {
            tracing::debug!(instance = %self.key, "no api.port; skipping /{endpoint}");
            return false;
        };
        let mut req = self
            .game_client
            .post(format!("http://127.0.0.1:{port}/{endpoint}"))
            .header("WatchdogToken", self.game_token());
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

    // polls /status off the supervisor's loop, so a hung server can't hold it up
    pub(super) fn watch_game(&self) -> Option<GameWatch> {
        let slot = self.game.clone();
        *slot.lock().expect("game lock poisoned") = None;
        let port = self.game_port()?;
        let client = self.game_client.clone();
        let stop = CancellationToken::new();
        let (stopped, writes) = (stop.clone(), slot.clone());
        tokio::spawn(async move {
            loop {
                let game = tokio::select! {
                    _ = stopped.cancelled() => break,
                    res = fetch_game_status(&client, port) => res.ok().map(|s| s.game()),
                };
                // checked under the lock the drop takes, so nothing lands after it
                let written = {
                    let mut slot = writes.lock().expect("game lock poisoned");
                    let live = !stopped.is_cancelled();
                    if live {
                        *slot = game;
                    }
                    live
                };
                if !written {
                    break;
                }
                tokio::select! {
                    _ = stopped.cancelled() => break,
                    _ = tokio::time::sleep(WATCH_EVERY) => {}
                }
            }
        });
        Some(GameWatch { stop, slot })
    }

    pub(super) async fn round_over(&self) -> bool {
        let Some(port) = self.game_port() else {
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
    #[serde(default)]
    round_id: Option<u64>,
}

impl GameStatus {
    fn game(&self) -> Game {
        let round = match self.run_level {
            0 => "lobby",
            1 => "in_round",
            _ => "post_round",
        };
        Game {
            players: self.players,
            round_id: self.round_id,
            round,
        }
    }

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
        let over = |players, run_level| {
            GameStatus {
                players,
                run_level,
                round_id: None,
            }
            .round_over()
        };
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
        let with_round =
            stub_game_server(r#"{"name":"x","players":7,"run_level":2,"round_id":41}"#).await;
        let game = fetch_game_status(&client, with_round).await.unwrap().game();
        assert_eq!(
            game,
            Game {
                players: 7,
                round_id: Some(41),
                round: "post_round"
            }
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
