use koudai::auth::AuthState;
use koudai::clipboard::ClipboardBridge;
use koudai::config::{self, Config};
use koudai::{AppState, spawn_actions_reload};
use std::sync::Arc;
use std::time::Duration;

fn cfg_with(id: &str) -> String {
    format!("[[actions]]\nid = \"{id}\"\nlabel = \"L\"\nprogram = \"true\"\n")
}

async fn ids(state: &AppState) -> Vec<String> {
    state
        .actions
        .read()
        .unwrap()
        .iter()
        .map(|a| a.id.clone())
        .collect()
}

async fn wait_for(state: &AppState, want: &[&str]) -> bool {
    for _ in 0..100 {
        if ids(state).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    false
}

#[tokio::test]
async fn edited_config_is_applied_and_an_invalid_one_keeps_the_previous_actions() {
    let dir = std::env::temp_dir().join(format!("koudai-reload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, cfg_with("one")).unwrap();

    let cfg: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let auth = AuthState::load_or_init(&dir, true, false).unwrap();
    let state = Arc::new(AppState::new(
        cfg,
        dir.clone(),
        auth,
        ClipboardBridge::new(false),
    ));
    spawn_actions_reload(state.clone(), path.clone(), Duration::from_millis(40));

    std::fs::write(&path, cfg_with("two")).unwrap();
    assert!(
        wait_for(&state, &["two"]).await,
        "valid edit must be applied"
    );

    // Duplicate ids and broken TOML are both refused; the live list stays "two".
    std::fs::write(&path, format!("{}{}", cfg_with("x"), cfg_with("x"))).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::write(&path, "this is = not [valid").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ids(&state).await, ["two"]);

    std::fs::write(&path, cfg_with("three")).unwrap();
    assert!(
        wait_for(&state, &["three"]).await,
        "recovers after a bad edit"
    );
    let _ = config::load_actions(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
