//! The complete config examples in the book must stay valid, so copying one
//! never starts with a parse error.
#![cfg(feature = "daemon")]

use std::{collections::HashMap, path::Path};

use cerberus::config::{NotifierConfig, WatchdogConfig};

fn first_toml_block(page: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("docs/src")
        .join(page);
    let text = std::fs::read_to_string(&path).unwrap();
    let block = text
        .split("```toml\n")
        .nth(1)
        .unwrap_or_else(|| panic!("{page} has no toml example"));
    block.split("```").next().unwrap().to_string()
}

#[test]
fn the_minimal_config_loads() {
    let block = first_toml_block("configuration/overview.md");
    let cfg: WatchdogConfig = toml::from_str(&block).unwrap_or_else(|e| panic!("{e}\n{block}"));
    assert!(cfg.servers.contains_key("mymain"));
}

#[test]
fn the_notifications_example_loads() {
    let block = first_toml_block("monitoring/notifications.md");
    let cfg: HashMap<String, HashMap<String, NotifierConfig>> =
        toml::from_str(&block).unwrap_or_else(|e| panic!("{e}\n{block}"));
    assert_eq!(cfg["notifications"].len(), 2);
}
