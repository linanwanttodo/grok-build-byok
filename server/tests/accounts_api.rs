//! Cursor account management API: local profile editing and saved official
//! accounts.

#[path = "support/fixtures.rs"]
mod fixtures;

use std::{sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use cursor_server::{
    control,
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::{Provider, ProviderRouter},
};
use serde_json::{json, Value};
use tower::ServiceExt;

/// The state database override is process-global, so these tests take turns.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn setup() -> (
    tokio::sync::MutexGuard<'static, ()>,
    tempfile::TempDir,
    Router,
) {
    let guard = ENV_LOCK.lock().await;
    let (directory, store) = fixtures::temp_store().await;
    let state_db = directory.path().join("state.vscdb");
    std::env::set_var("AGENT_CONTROL_CURSOR_STATE_DB", &state_db);
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime.clone(), "0.1.0".into()).unwrap();
    let clients = NetworkClients::new(store.clone());
    let provider: Arc<dyn Provider> = Arc::new(ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        clients.clone(),
        Duration::from_secs(30),
        Duration::from_secs(30),
    ));
    let control =
        control::ControlService::new(store.clone(), provider, runtime, plugins, clients, false)
            .unwrap();
    (guard, directory, control::api_router(control))
}

async fn request(
    router: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

#[tokio::test]
async fn local_profile_round_trips_and_validates() {
    let (_guard, _directory, router) = setup().await;

    let (status, view) = request(&router, "GET", "/__byok-api__/api/accounts", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["local"]["email"], "cursor@ai.com");
    assert_eq!(view["active"], "signed_out");
    assert_eq!(view["official"].as_array().unwrap().len(), 0);

    let (status, view) = request(
        &router,
        "PUT",
        "/__byok-api__/api/accounts/local",
        Some(json!({
            "display_name": "  林 Developer ",
            "email": " dev@local.test ",
            "avatar_url": "https://example.com/a.png",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["local"]["display_name"], "林 Developer");
    assert_eq!(view["local"]["email"], "dev@local.test");
    assert_eq!(view["local"]["avatar_url"], "https://example.com/a.png");

    let (status, _) = request(
        &router,
        "PUT",
        "/__byok-api__/api/accounts/local",
        Some(json!({ "display_name": "x", "email": "not-an-email" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn official_accounts_capture_activate_and_delete() {
    let (_guard, _directory, router) = setup().await;

    // Capturing without an official sign-in is rejected.
    let (status, _) = request(&router, "POST", "/__byok-api__/api/accounts/capture", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Simulate Cursor signing into an official account.
    let state_db = std::env::var_os("AGENT_CONTROL_CURSOR_STATE_DB").unwrap();
    let state_db = std::path::PathBuf::from(state_db);
    write_official_state(&state_db).await;

    let (status, view) = request(&router, "POST", "/__byok-api__/api/accounts/capture", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["active"], "official");
    assert_eq!(view["active_account_id"], "github|1");
    assert_eq!(view["official"][0]["display_name"], "linanwanttodo");
    assert_eq!(view["official"][0]["email"], "official@x.com");
    assert_eq!(
        view["official"][0]["avatar_url"],
        "https://example.com/o.png"
    );

    // Switching to the local account rewrites the state database.
    let (status, view) = request(
        &router,
        "POST",
        "/__byok-api__/api/accounts/local/activate",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["active"], "local");

    // Switching back to the saved official account.
    let (status, view) = request(
        &router,
        "POST",
        "/__byok-api__/api/accounts/github%7C1/activate",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["active"], "official");

    let (status, view) = request(
        &router,
        "DELETE",
        "/__byok-api__/api/accounts/github%7C1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["official"].as_array().unwrap().len(), 0);
}

async fn write_official_state(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let rows = [
        ("cursorAuth/accessToken", "official-token"),
        ("cursorAuth/refreshToken", "official-refresh"),
        ("cursorAuth/cachedEmail", "official@x.com"),
        ("cursorAuth/cachedSignUpType", "Google"),
        (
            "cursorAuth/cachedScopedProfile",
            r#"{"authId":"github|1","displayName":"linanwanttodo","pictureUrl":"https://example.com/o.png"}"#,
        ),
    ];
    for (key, value) in rows {
        sqlx::query("INSERT OR REPLACE INTO ItemTable(key, value) VALUES(?, ?)")
            .bind(key)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
    }
}
