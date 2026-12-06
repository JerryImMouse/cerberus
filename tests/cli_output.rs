#![cfg(feature = "daemon")]

use std::process::Command;

use axum::{
    Json, Router,
    response::sse::{Event, Sse},
    routing::get,
};

// what a game server might print: a clipboard write and a screen clear
const HOSTILE: &str = "player: \x1b]52;c;ZXZpbA==\x07\x1b[2J hi";

fn stub() -> u16 {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let port = rt.block_on(async {
        let app = Router::new()
            .route(
                "/instances/x/logs",
                get(|| async {
                    let line = Ok::<_, std::convert::Infallible>(Event::default().data(HOSTILE));
                    Sse::new(futures_util::stream::iter([line]))
                }),
            )
            .route(
                "/instances/x/history",
                get(|| async {
                    Json(serde_json::json!([{
                        "id": 1, "instance_key": "x", "ts": 0, "kind": "crashed",
                        "detail": "status=1", "output": HOSTILE,
                    }]))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    });
    // keep serving after this returns
    std::mem::forget(rt);
    port
}

fn cerberus(port: u16, args: &[&str]) -> String {
    let api = format!("http://127.0.0.1:{port}");
    let out = Command::new(env!("CARGO_BIN_EXE_cerberus"))
        .args(["--api", &api, "--token", "t"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "cerberus {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn server_output_cannot_drive_the_operators_terminal() {
    let port = stub();
    for args in [&["logs", "x"][..], &["history", "x", "-o"]] {
        let out = cerberus(port, args);
        assert!(!out.contains('\x1b'), "{args:?} printed {out:?}");
        assert!(!out.contains('\x07'), "{args:?} printed {out:?}");
        // still readable
        assert!(out.contains("player: ") && out.contains(" hi"), "{out:?}");
    }
}
