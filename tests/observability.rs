//! The shipped Grafana dashboards and Prometheus alerts must only use metrics
//! cerberus actually exports, so renaming one can't silently blank a panel.
#![cfg(feature = "daemon")]

use std::{collections::BTreeSet, path::Path, sync::Arc};

use cerberus::{
    api::{AppState, router},
    config::WatchdogConfig,
    db,
    supervisor::Watchdog,
};
use serde_json::Value;

async fn exported_metrics() -> String {
    let dir = tempfile::tempdir().unwrap();
    let pool = db::setup(dir.path().join("db.sqlite")).await.unwrap();
    let cfg: WatchdogConfig = toml::from_str(
        r#"
        database.file = "unused"
        logging = { level = "info", overrides = {} }
        [servers.a]
        name = "a"
        api.token = "t"
        autostart = false
        update.type = "manifest"
        update.manifest_url = "https://example.com/manifest"
        "#,
    )
    .unwrap();
    let watchdog = Arc::new(Watchdog::new(
        Arc::new(cfg),
        pool,
        "http://127.0.0.1:5000".into(),
        "unused".into(),
    ));
    let app = router(AppState {
        watchdog,
        admin_token: None,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await });
    reqwest::get(format!("http://127.0.0.1:{port}/metrics"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

fn metric_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut rest = text;
    while let Some(at) = rest.find("cerberus_") {
        let tail = &rest[at..];
        let end = tail
            .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .unwrap_or(tail.len());
        names.insert(tail[..end].to_string());
        rest = &tail[end..];
    }
    names
}

// values after `state="` or `state=~"`, split on |
fn state_values(text: &str) -> BTreeSet<String> {
    let mut states = BTreeSet::new();
    for marker in ["state=\"", "state=~\""] {
        let mut rest = text;
        while let Some(at) = rest.find(marker) {
            let tail = &rest[at + marker.len()..];
            let end = tail.find('"').unwrap();
            states.extend(tail[..end].split('|').map(str::to_string));
            rest = &tail[end..];
        }
    }
    states
}

fn dashboards() -> Vec<(String, Value)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("grafana/dashboards");
    let mut out: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .map(|p| {
            let json = serde_json::from_str(&std::fs::read_to_string(&p).unwrap())
                .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            (p.file_name().unwrap().to_string_lossy().into_owned(), json)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(!out.is_empty(), "no dashboards shipped");
    out
}

fn visit<'v>(v: &'v Value, f: &mut impl FnMut(&str, &'v Value)) {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                f(k, child);
                visit(child, f);
            }
        }
        Value::Array(items) => items.iter().for_each(|i| visit(i, f)),
        _ => {}
    }
}

fn alerts() -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("prometheus");
    ["alerts.yml", "alerts_test.yml"]
        .iter()
        .map(|f| std::fs::read_to_string(dir.join(f)).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn dashboards_and_alerts_only_use_exported_metrics() {
    let exported_text = exported_metrics().await;
    let exported = metric_names(&exported_text);
    let exported_states = state_values(&exported_text);
    assert!(exported_states.contains("running"), "{exported_text}");

    let mut queries = alerts();
    for (_, dashboard) in dashboards() {
        visit(&dashboard, &mut |key, value| {
            if key == "expr"
                && let Some(expr) = value.as_str()
            {
                queries.push('\n');
                queries.push_str(expr);
            }
        });
    }

    let used = metric_names(&queries);
    assert!(
        used.len() > 5,
        "found too few metrics in the queries: {used:?}"
    );
    let missing: Vec<_> = used.difference(&exported).collect();
    assert!(missing.is_empty(), "not exported by /metrics: {missing:?}");

    let unknown: Vec<_> = state_values(&queries)
        .difference(&exported_states)
        .cloned()
        .collect();
    assert!(unknown.is_empty(), "no such state: {unknown:?}");
}

#[test]
fn dashboards_work_in_any_grafana() {
    let mut uids = BTreeSet::new();
    for (file, dashboard) in dashboards() {
        let uid = dashboard["uid"].as_str().unwrap().to_string();
        assert!(uids.insert(uid), "{file}: duplicate dashboard uid");

        // a fixed datasource uid only matches the Grafana it was made in
        visit(&dashboard, &mut |key, value| {
            if key == "datasource"
                && let Some(uid) = value.get("uid").and_then(Value::as_str)
            {
                assert!(
                    uid.starts_with("${") || uid == "-- Grafana --",
                    "{file}: datasource uid {uid:?} should be a variable"
                );
            }
        });

        // Grafana 12 silently skips a Prometheus annotation whose query is in `target`
        for anno in dashboard["annotations"]["list"].as_array().unwrap() {
            if anno["datasource"]["type"] == "prometheus" {
                assert!(
                    anno["expr"].is_string() && anno.get("target").is_none(),
                    "{file}: annotation {:?} needs its query in `expr`",
                    anno["name"]
                );
            }
        }

        let mut ids = BTreeSet::new();
        for panel in dashboard["panels"].as_array().unwrap() {
            let id = panel["id"].as_u64().unwrap();
            assert!(ids.insert(id), "{file}: duplicate panel id {id}");

            // merge only joins rows whose shared labels all match, and every
            // raw series has its own __name__, so each query must aggregate it away
            let merges = panel["transformations"]
                .as_array()
                .is_some_and(|t| t.iter().any(|t| t["id"] == "merge"));
            if merges {
                for target in panel["targets"].as_array().unwrap() {
                    let expr = target["expr"].as_str().unwrap();
                    assert!(
                        expr.contains(" by (key"),
                        "{file}: {:?} query {expr:?} must aggregate by key or its rows won't merge",
                        panel["title"]
                    );
                }
            }
        }
    }
}
