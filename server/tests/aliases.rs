//! Model alias storage, routing order, provider failover and control API round-trip.
#[path = "support/fixtures.rs"]
mod fixtures;

use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{header, Request, StatusCode},
    Json,
};
use cursor_server::{
    alias::{Alias, AliasInput},
    control,
    model::{
        ContentPart, ModelConfigInput, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent,
        ProjectedMessage, PromptSpec, Role,
    },
    network::NetworkClients,
    plugin::{PluginRegistry, PluginRuntime},
    provider::{ModelEvent, Provider, ProviderRouter},
    store::Store,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// Counts requests per upstream model and answers with the configured status.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    statuses: Mutex<Vec<(String, u16)>>,
    partial: Mutex<Vec<String>>,
}

async fn answer(
    State(fake): State<Arc<Fake>>,
    Json(body): Json<Value>,
) -> (StatusCode, axum::response::Response) {
    let model = body["model"].as_str().unwrap_or_default().to_owned();
    fake.calls.lock().unwrap().push(model.clone());
    let status = fake
        .statuses
        .lock()
        .unwrap()
        .iter()
        .find(|(name, _)| *name == model)
        .map(|(_, status)| *status)
        .unwrap_or(200);
    if fake.partial.lock().unwrap().contains(&model) {
        // Emits one content delta and then fails mid-stream.
        let delta =
            json!({"choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":null}]});
        let body = format!(
            "data: {delta}\n\ndata: {{\"error\":{{\"type\":\"server_error\",\"message\":\"stream broke\"}}}}\n\n"
        );
        return (
            StatusCode::OK,
            axum::response::Response::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(body))
                .unwrap(),
        );
    }
    if status >= 400 {
        return (
            StatusCode::from_u16(status).unwrap(),
            axum::response::Response::builder()
                .status(status)
                .body(Body::from("provider rejected request"))
                .unwrap(),
        );
    }
    let delta = json!({"choices":[{"index":0,"delta":{"content":"answer"},"finish_reason":null}]});
    let body = format!(
        "data: {delta}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    );
    (
        StatusCode::OK,
        axum::response::Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from(body))
            .unwrap(),
    )
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    router: ProviderRouter,
    fake: Arc<Fake>,
    server: tokio::task::JoinHandle<()>,
    primary: String,
    backup: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("test.db").display()
    ))
    .await
    .unwrap();
    let fake = Arc::new(Fake::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(answer))
        .with_state(fake.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut hashes = Vec::new();
    for name in ["primary", "backup"] {
        let input: ModelConfigInput = serde_json::from_value(json!({
            "display_name": name,
            "type": "openai",
            "base_url": format!("{url}/v1/chat/completions"),
            "use_full_url": true,
            "api_key": "fake-key",
            "tooltip_data": name,
            "model_id": name,
            "openai_endpoint": "/v1/chat/completions"
        }))
        .unwrap();
        let model = store.create_model(&input).await.unwrap();
        hashes.push(model.model_hash);
    }
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime, "0.1.0".into()).unwrap();
    let router = ProviderRouter::new(
        store.clone(),
        plugins,
        NetworkClients::new(store.clone()),
        Duration::from_secs(30),
        Duration::from_secs(30),
    );
    Fixture {
        _directory: directory,
        store,
        router,
        fake,
        server,
        primary: hashes[0].clone(),
        backup: hashes[1].clone(),
    }
}

fn alias_input(name: &str, targets: &[&str]) -> AliasInput {
    AliasInput {
        name: name.into(),
        description: "Ordered targets".into(),
        enabled: true,
        targets: targets.iter().map(|target| target.to_string()).collect(),
    }
}

fn request(model_id: &str) -> ModelInvocation {
    ModelInvocation {
        call_id: "call-alias".into(),
        run_id: "run-alias".into(),
        conversation_id: "conversation-alias".into(),
        prompt_cache_enabled: true,
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: "system".into(),
                tools: Vec::new(),
            },
            model: ModelSpec::new(model_id),
            history: vec![ProjectedMessage {
                message_id: "user-1".into(),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: "hello".into(),
                }]),
            }],
        },
    }
}

async fn drain(
    router: &ProviderRouter,
    model_id: &str,
) -> Vec<Result<ModelEvent, cursor_server::Error>> {
    let mut stream = router.stream(request(model_id), CancellationToken::new());
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

#[tokio::test]
async fn alias_routes_to_the_first_target() {
    let fixture = fixture().await;
    fixture
        .store
        .save_alias(None, &alias_input("route", &[&fixture.primary]))
        .await
        .unwrap();

    let events = drain(&fixture.router, "route").await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(fixture.fake.calls.lock().unwrap().as_slice(), ["primary"]);
}

#[tokio::test]
async fn alias_fails_over_to_the_next_target_on_a_provider_error() {
    let fixture = fixture().await;
    fixture
        .fake
        .statuses
        .lock()
        .unwrap()
        .push(("primary".to_owned(), 503));
    fixture
        .store
        .save_alias(
            None,
            &alias_input("route", &[&fixture.primary, &fixture.backup]),
        )
        .await
        .unwrap();

    let events = drain(&fixture.router, "route").await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(
        fixture.fake.calls.lock().unwrap().as_slice(),
        ["primary", "backup"]
    );
    // The failed attempt keeps the original call id (status "error"); the
    // successful backup attempt is recorded separately as completed.
    let failed = fixture
        .store
        .llm_call("call-alias")
        .await
        .unwrap()
        .expect("the first attempt is recorded under the original call id");
    assert_eq!(failed.status, "error");
    let backed = fixture
        .store
        .llm_call("call-alias:alias:1")
        .await
        .unwrap()
        .expect("the backup attempt is recorded with a suffixed call id");
    assert_eq!(backed.status, "completed");
}

#[tokio::test]
async fn alias_does_not_fail_over_on_request_rejection() {
    let fixture = fixture().await;
    fixture
        .fake
        .statuses
        .lock()
        .unwrap()
        .push(("primary".to_owned(), 400));
    fixture
        .store
        .save_alias(
            None,
            &alias_input("route", &[&fixture.primary, &fixture.backup]),
        )
        .await
        .unwrap();

    let events = drain(&fixture.router, "route").await;

    assert!(
        events.iter().any(Result::is_err),
        "a 400 request rejection must surface an error; events: {events:?}"
    );
    let calls = fixture.fake.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|model| model == "primary"),
        "a 400 request rejection must not switch targets; calls: {calls:?}"
    );
}

#[tokio::test]
async fn alias_does_not_fail_over_after_the_response_started() {
    let fixture = fixture().await;
    fixture
        .fake
        .partial
        .lock()
        .unwrap()
        .push("primary".to_owned());
    fixture
        .store
        .save_alias(
            None,
            &alias_input("route", &[&fixture.primary, &fixture.backup]),
        )
        .await
        .unwrap();

    let events = drain(&fixture.router, "route").await;

    assert!(events.iter().any(Result::is_err), "{events:?}");
    assert_eq!(
        fixture.fake.calls.lock().unwrap().as_slice(),
        ["primary"],
        "a failed stream that already produced output must not switch targets"
    );
}

#[tokio::test]
async fn alias_reports_an_error_when_no_target_is_usable() {
    let fixture = fixture().await;
    fixture
        .store
        .save_alias(None, &alias_input("route", &["missing-model"]))
        .await
        .unwrap();

    let events = drain(&fixture.router, "route").await;

    assert_eq!(events.len(), 1);
    assert!(events[0].is_err());
    assert!(fixture.fake.calls.lock().unwrap().is_empty());
}

async fn send(router: axum::Router, method: &str, path: &str, body: Value) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn control_router(
    store: Store,
) -> (axum::Router, Arc<cursor_server::provider::ProviderRouter>) {
    let runtime = PluginRuntime::managed().unwrap();
    let plugins = PluginRegistry::managed(store.clone(), runtime.clone(), "0.1.0".into()).unwrap();
    let router = ProviderRouter::new(
        store.clone(),
        plugins.clone(),
        NetworkClients::new(store.clone()),
        Duration::from_secs(30),
        Duration::from_secs(30),
    );
    let shared = Arc::new(router);
    let clients = NetworkClients::new(store.clone());
    let control =
        control::ControlService::new(store, shared.clone(), runtime, plugins, clients, false)
            .unwrap();
    (control::api_router(control), shared)
}

#[tokio::test]
async fn control_api_round_trips_aliases() {
    let (directory, store) = fixtures::temp_store().await;
    let model = store
        .create_model(
            &serde_json::from_value(json!({
                "display_name": "Primary",
                "type": "openai",
                "base_url": "https://example.invalid",
                "api_key": "key",
                "tooltip_data": "Primary",
                "model_id": "primary"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let (router, _provider) = control_router(store.clone()).await;

    let (status, body) = send(
        router.clone(),
        "POST",
        "/__byok-api__/api/aliases",
        json!({
            "name": "Route",
            "description": "Primary first",
            "enabled": true,
            "targets": [model.model_hash]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Alias = serde_json::from_str(&body).unwrap();
    assert_eq!(created.config.name, "route");

    let (status, body) = send(
        router.clone(),
        "GET",
        "/__byok-api__/api/aliases",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "route");
    assert_eq!(list[0]["available"], true);
    assert_eq!(list[0]["target_hashes"][0], model.model_hash);
    assert_eq!(list[0]["targets"][0]["display_name"], "Primary");

    let (status, body) = send(
        router.clone(),
        "PUT",
        &format!("/__byok-api__/api/aliases/{}", created.id),
        json!({
            "name": "route",
            "description": "Reordered",
            "enabled": true,
            "targets": [model.model_hash]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _) = send(
        router.clone(),
        "DELETE",
        &format!("/__byok-api__/api/aliases/{}", created.id),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send(router, "GET", "/__byok-api__/api/aliases", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(serde_json::from_str::<Vec<Value>>(&body)
        .unwrap()
        .is_empty());

    drop(directory);
}
