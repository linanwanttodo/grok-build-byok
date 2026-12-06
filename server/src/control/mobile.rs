//! 局域网手机端 WebSocket 网关。
//!
//! 桌面 App 在独立网卡地址（默认 0.0.0.0:13294）上挂载本网关，手机 App
//! 通过 `?token=` 携带配对 token 连接，token 由桌面端"移动端"页展示。
//! RPC 采用 JSON 文本帧：请求 `{type, id?}`，响应 `{type, id?, data?}`。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;

use axum::{
    extract::{Query, State, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};

use crate::control::ControlService;
use crate::provider::ModelEvent;
use crate::{Error, Result};

const CONNECTED_HINT: &str = "mobile gateway connected";
const DEFAULT_MOBILE_PORT: u16 = 13294;

static ADVERTISED_PORT: Mutex<Option<u16>> = Mutex::new(None);

#[derive(Clone)]
struct MobileState {
    service: ControlService,
}

/// 手机网关独立路由：仅供 LAN 监听器挂载。
///
/// 配对码只能从桌面端同源的本地 API 读取，LAN 上只暴露需要 token 的 WebSocket，
/// 否则同一局域网内任何主机都能先取到 token 再调用终端/ACP。
pub fn router(service: ControlService) -> Router {
    Router::new()
        .route("/__byok-api__/api/mobile/ws", axum::routing::get(ws))
        .layer(
            tower_http::cors::CorsLayer::new()
                .allow_origin(tower_http::cors::AllowOrigin::any())
                .allow_methods([axum::http::Method::GET]),
        )
        .with_state(MobileState { service })
}

/// 记录网关实际绑定的端口，配对信息据此生成连接地址。
pub fn set_advertised_port(port: u16) {
    *ADVERTISED_PORT.lock().expect("mobile port lock") = Some(port);
}

/// 桌面 UI 生成二维码所需的完整配对信息（LAN 网关与主 API 共用）。
pub async fn pairing_info_value(service: &ControlService) -> Result<Value, StatusCode> {
    let token = ensure_token(service)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let port = ADVERTISED_PORT
        .lock()
        .expect("mobile port lock")
        .unwrap_or(DEFAULT_MOBILE_PORT);
    let ip = lan_ip().unwrap_or_else(|| "127.0.0.1".into());
    Ok(json!({
        "token": token,
        "ip": ip,
        "port": port,
        "ws_url": format!("ws://{ip}:{port}/__byok-api__/api/mobile/ws?token={token}"),
    }))
}

/// 主 API（桌面 UI 同源）的配对信息处理器。
pub async fn api_pairing_info(
    State(service): State<ControlService>,
) -> Result<Json<Value>, StatusCode> {
    let value = pairing_info_value(&service).await?;
    Ok(Json(value))
}

/// 重新生成配对码：旧 token 立即失效，已连接的手机会被下次握手拒绝。
pub async fn api_regenerate_pairing(
    State(service): State<ControlService>,
) -> Result<Json<Value>, StatusCode> {
    let token = uuid::Uuid::new_v4().simple().to_string();
    service
        .store()
        .set_mobile_pairing_token(&token)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let value = pairing_info_value(&service).await?;
    Ok(Json(value))
}

/// 升级为 WebSocket 并进入 RPC 消息循环。
async fn ws(
    State(state): State<MobileState>,
    Query(params): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let token = params.get("token").map(String::as_str).unwrap_or_default();
    let expected = state
        .service
        .store()
        .mobile_pairing_token()
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    if expected.is_empty() || !constant_time_eq(expected.as_bytes(), token.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.on_upgrade(move |socket| session(socket, state.service))
}

async fn session(socket: axum::extract::ws::WebSocket, service: ControlService) {
    use axum::extract::ws::Message;
    use futures_util::{SinkExt, StreamExt};

    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<String>(128);
    let _ = out_tx.send(CONNECTED_HINT.into()).await;
    let mut events = crate::control::acp::subscribe_events();
    let cancellations: Arc<Mutex<HashMap<u64, CancellationToken>>> = Arc::default();
    let grok_subscriptions = super::grok::Subscriptions::default();
    loop {
        tokio::select! {
            // 流式对话与后台任务写回的帧。
            Some(message) = out_rx.recv() => {
                if sink.send(Message::Text(message.into())).await.is_err() {
                    return;
                }
            }
            // ACP Agent 通知（session/update 等流式事件）实时推送给手机。
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        let data = serde_json::from_str::<Value>(&event).unwrap_or(Value::Null);
                        let message = json!({ "type": "acp_update", "data": data });
                        if sink.send(Message::Text(message.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
            // 手机端请求：JSON RPC（ping / models / chat / acp_start ...）。
            incoming = stream.next() => {
                let Some(Ok(message)) = incoming else { return; };
                let text = match message {
                    Message::Text(text) => text,
                    Message::Close(_) => return,
                    _ => continue,
                };
                let Ok(request) = serde_json::from_str::<Value>(&text) else {
                    let _ = sink.send(Message::Text(
                        json!({ "type": "error", "data": "invalid json" }).to_string().into()
                    )).await;
                    continue;
                };
                let kind = request.get("type").and_then(Value::as_str).unwrap_or_default();
                match kind {
                    "chat" => {
                        let task_service = service.clone();
                        let tx = out_tx.clone();
                        let tokens = cancellations.clone();
                        tokio::spawn(async move {
                            chat_task(task_service, request, tx, tokens).await;
                        });
                    }
                    "chat_cancel" => {
                        if let Some(id) = request.get("id").and_then(Value::as_u64) {
                            if let Some(token) = cancellations.lock().expect("chat tokens").remove(&id) {
                                token.cancel();
                            }
                        }
                    }
                    "grok_subscribe" => {
                        let mut reply = super::grok::subscribe(
                            &service,
                            &request,
                            &grok_subscriptions,
                            &out_tx,
                        )
                        .await;
                        if let Some(id) = request.get("id").cloned() {
                            reply["id"] = id;
                        }
                        if sink.send(Message::Text(reply.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    "grok_unsubscribe" => {
                        let mut reply =
                            super::grok::unsubscribe(&request, &grok_subscriptions);
                        if let Some(id) = request.get("id").cloned() {
                            reply["id"] = id;
                        }
                        if sink.send(Message::Text(reply.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                    // session/prompt 要等整轮生成结束，不能占住 select 循环：
                    // 否则 acp_update 流式事件与 session/cancel 都收不到。
                    "acp_request" => {
                        let task_service = service.clone();
                        let tx = out_tx.clone();
                        tokio::spawn(async move {
                            let reply = handle(&task_service, request).await;
                            if let Ok(message) = serde_json::to_string(&reply) {
                                let _ = tx.send(message).await;
                            }
                        });
                    }
                    _ => {
                        let reply = handle(&service, request).await;
                        let Ok(message) = serde_json::to_string(&reply) else { continue; };
                        if sink.send(Message::Text(message.into())).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// 一个流式对话：把 provider 事件翻译成手机可渲染的增量帧。
async fn chat_task(
    service: ControlService,
    request: Value,
    tx: tokio::sync::mpsc::Sender<String>,
    cancellations: Arc<Mutex<HashMap<u64, CancellationToken>>>,
) {
    use futures_util::StreamExt;

    let id = request.get("id").cloned();
    let data = request.get("data").cloned().unwrap_or(Value::Null);
    let model = data
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let messages = data
        .get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| {
                    let role = message.get("role")?.as_str()?.to_owned();
                    let content = message.get("content")?.as_str()?.to_owned();
                    Some((role, content))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if model.is_empty() || messages.is_empty() {
        let _ = tx
            .send(
                json!({ "type": "error", "id": id, "data": "chat 需要 model 与 messages" })
                    .to_string(),
            )
            .await;
        return;
    }

    let token = CancellationToken::new();
    let key = request.get("id").and_then(Value::as_u64);
    if let Some(key) = key {
        cancellations
            .lock()
            .expect("chat tokens")
            .insert(key, token.clone());
    }
    let mut stream = service.chat_stream(&model, &messages, token.clone());
    while let Some(event) = stream.next().await {
        let (message, done) = match event {
            Ok(ModelEvent::TextDelta(text)) => (
                json!({ "type": "chat_delta", "id": id, "data": { "text": text } }),
                false,
            ),
            Ok(ModelEvent::ThinkingDelta(text)) => (
                json!({ "type": "chat_thinking", "id": id, "data": { "text": text } }),
                false,
            ),
            Ok(ModelEvent::ToolCallStart {
                index,
                call_id,
                name,
            }) => (
                json!({ "type": "chat_tool_start", "id": id, "data": { "index": index, "call_id": call_id, "name": name } }),
                false,
            ),
            Ok(ModelEvent::ToolCallArgumentsDelta { index, delta }) => (
                json!({ "type": "chat_tool_args", "id": id, "data": { "index": index, "delta": delta } }),
                false,
            ),
            Ok(ModelEvent::ToolCallEnd { index }) => (
                json!({ "type": "chat_tool_end", "id": id, "data": { "index": index } }),
                false,
            ),
            Ok(ModelEvent::Done(reason)) => (
                json!({ "type": "chat_done", "id": id, "data": { "reason": format!("{reason:?}") } }),
                true,
            ),
            Ok(_) => continue,
            Err(error) => (
                json!({ "type": "error", "id": id, "data": error.to_string() }),
                true,
            ),
        };
        if tx.send(message.to_string()).await.is_err() || done {
            break;
        }
    }
    if let Some(key) = key {
        cancellations.lock().expect("chat tokens").remove(&key);
    }
}

async fn handle(service: &ControlService, request: Value) -> Value {
    let kind = request
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = request.get("id").cloned();
    let mut reply = match kind {
        "ping" => json!({ "type": "pong" }),
        "models" => match service.models().await {
            Ok(models) => json!({ "type": "models", "data": models }),
            Err(error) => error_value(&error),
        },
        "default_model" => match service.default_model().await {
            Ok(model) => json!({ "type": "default_model", "data": model }),
            Err(error) => error_value(&error),
        },
        "sessions_list" => {
            let days = request
                .get("data")
                .and_then(|data| data.get("days"))
                .and_then(Value::as_u64)
                .and_then(|days| u32::try_from(days).ok());
            match crate::sessions::collect(service.store(), days).await {
                Ok(sessions) => json!({ "type": "sessions_list", "data": sessions }),
                Err(error) => error_value(&error),
            }
        }
        "grok_sessions" => super::grok::sessions(service).await,
        "grok_send" => super::grok::send(service, &request).await,
        "desktop_info" => json!({
            "type": "desktop_info",
            "data": {
                "home": dirs::home_dir()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "/".into()),
                "hostname": std::env::var("HOSTNAME").unwrap_or_default(),
            }
        }),
        "fs_browse" => {
            let path = request
                .get("data")
                .and_then(|data| data.get("path"))
                .and_then(Value::as_str);
            match browse_directories(path) {
                Ok(data) => json!({ "type": "fs_browse", "data": data }),
                Err(error) => error_value(&error),
            }
        }
        "sessions_save" => {
            let session = request.get("data").cloned().unwrap_or(Value::Null);
            match upsert_session(service, session).await {
                Ok(sessions) => json!({ "type": "sessions_saved", "data": sessions }),
                Err(error) => error_value(&error),
            }
        }
        "sessions_delete" => {
            let id = request
                .get("data")
                .and_then(|data| data.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            match remove_session(service, id).await {
                Ok(sessions) => json!({ "type": "sessions_deleted", "data": sessions }),
                Err(error) => error_value(&error),
            }
        }
        "acp_agent_reply" => {
            let id = request
                .get("data")
                .and_then(|data| data.get("id"))
                .and_then(Value::as_i64)
                .unwrap_or_default();
            let result = request
                .get("data")
                .and_then(|data| data.get("result"))
                .cloned()
                .unwrap_or(Value::Null);
            let delivered = crate::control::acp::resolve_agent_request(id, result).await;
            json!({ "type": "acp_agent_replied", "data": { "delivered": delivered } })
        }
        "acp_agents" => {
            let command = service.store().acp_agent_command().await.ok().flatten();
            let custom = crate::control::acp::api::custom_agents(service).await;
            json!({
                "type": "acp_agents",
                "data": crate::control::acp::api::agents_value(custom, command),
            })
        }
        "acp_select" => {
            let id = request
                .get("data")
                .and_then(|data| data.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let custom = crate::control::acp::api::custom_agents(service).await;
            match crate::control::acp::api::command_for_id(custom, id) {
                Ok(command) => match service.store().set_acp_agent_command(Some(&command)).await {
                    Ok(()) => {
                        let custom = crate::control::acp::api::custom_agents(service).await;
                        let payload = crate::control::acp::api::agents_value(custom, Some(command));
                        json!({ "type": "acp_agents", "data": payload })
                    }
                    Err(error) => error_value(&error),
                },
                Err(error) => error_value(&error),
            }
        }
        "acp_start" => match service.store().acp_agent_command().await {
            Ok(Some(command)) => {
                let result = crate::control::acp::start(&command).await;
                match result {
                    Ok(status) => json!({ "type": "acp_start", "data": status }),
                    Err(error) => error_value(&error),
                }
            }
            Ok(None) => json!({ "type": "error", "data": "桌面端尚未配置 ACP Agent 命令" }),
            Err(error) => error_value(&error),
        },
        "acp_request" => {
            let method = request
                .get("data")
                .and_then(|data| data.get("method"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let params = request
                .get("data")
                .and_then(|data| data.get("params"))
                .cloned()
                .unwrap_or(Value::Null);
            match crate::control::acp::request(&method, params).await {
                Ok(data) => json!({ "type": "acp_response", "data": data }),
                Err(error) => error_value(&error),
            }
        }
        "acp_notify" => {
            let method = request
                .get("data")
                .and_then(|data| data.get("method"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let params = request
                .get("data")
                .and_then(|data| data.get("params"))
                .cloned()
                .unwrap_or(Value::Null);
            match crate::control::acp::notify(&method, params).await {
                Ok(()) => json!({ "type": "acp_notified" }),
                Err(error) => error_value(&error),
            }
        }
        "acp_stop" => match crate::control::acp::stop().await {
            Ok(()) => json!({ "type": "acp_stopped" }),
            Err(error) => error_value(&error),
        },
        other => json!({ "type": "error", "data": format!("unknown request type: {other}") }),
    };
    if let Some(id) = id {
        reply["id"] = id;
    }
    reply
}

async fn ensure_token(service: &ControlService) -> Result<String, StatusCode> {
    let store = service.store();
    if let Some(token) = store.mobile_pairing_token().await.map_err(internal_error)? {
        return Ok(token);
    }
    let token = uuid::Uuid::new_v4().simple().to_string();
    store
        .set_mobile_pairing_token(&token)
        .await
        .map_err(internal_error)?;
    Ok(token)
}

/// 探测本机局域网 IP。
///
/// 不能靠 UDP connect 选路：开着代理/TUN 时内核会把流量选到 198.18.0.0/15
/// 之类的虚拟网卡，手机永远连不上。改为枚举网卡，优先取默认路由所在网卡的
/// 私有地址，并跳过回环、链路本地和代理假 IP。
fn lan_ip() -> Option<String> {
    let preferred = default_route_interface();
    let mut fallback = None;
    for interface in if_addrs::get_if_addrs().ok()? {
        if is_virtual_interface(&interface.name) {
            continue;
        }
        let if_addrs::IfAddr::V4(address) = interface.addr else {
            continue;
        };
        let ip = address.ip;
        if !is_lan_ipv4(ip) {
            continue;
        }
        if preferred.as_deref() == Some(interface.name.as_str()) {
            return Some(ip.to_string());
        }
        if ip.is_private() && fallback.is_none() {
            fallback = Some(ip.to_string());
        }
    }
    fallback
}

fn is_virtual_interface(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "docker",
        "br-",
        "veth",
        "virbr",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "utun",
        "vmnet",
        "vboxnet",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

fn is_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
        return false;
    }
    let octets = ip.octets();
    // Clash 等代理的 fake-IP 段，不是真实可达地址。
    !(octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
}

#[cfg(target_os = "linux")]
fn default_route_interface() -> Option<String> {
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    table.lines().skip(1).find_map(|line| {
        let mut fields = line.split_whitespace();
        let name = fields.next()?;
        let destination = fields.next()?;
        (destination == "00000000").then(|| name.to_string())
    })
}

#[cfg(not(target_os = "linux"))]
fn default_route_interface() -> Option<String> {
    None
}

const MAX_SESSIONS: usize = 500;

async fn stored_sessions(service: &ControlService) -> Value {
    service
        .store()
        .mobile_sessions()
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| json!([]))
}

fn session_list(stored: Value) -> Vec<Value> {
    stored.as_array().cloned().unwrap_or_default()
}

async fn upsert_session(service: &ControlService, session: Value) -> Result<Value> {
    let id = session
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::Config("session id is required".into()))?
        .to_owned();
    let mut sessions = session_list(stored_sessions(service).await);
    sessions.retain(|item| item.get("id").and_then(Value::as_str) != Some(id.as_str()));
    sessions.insert(0, session);
    sessions.truncate(MAX_SESSIONS);
    let value = Value::Array(sessions);
    service
        .store()
        .set_mobile_sessions(&serde_json::to_string(&value)?)
        .await?;
    Ok(value)
}

async fn remove_session(service: &ControlService, id: &str) -> Result<Value> {
    let mut sessions = session_list(stored_sessions(service).await);
    sessions.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
    let value = Value::Array(sessions);
    service
        .store()
        .set_mobile_sessions(&serde_json::to_string(&value)?)
        .await?;
    Ok(value)
}

fn error_value(error: &impl std::fmt::Display) -> Value {
    json!({ "type": "error", "data": error.to_string() })
}

/// 手机端选择 ACP 工作目录：只列目录、跳过隐藏项，范围限制在 home 内。
fn browse_directories(input: Option<&str>) -> Result<Value> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("找不到用户 home 目录".into()))?
        .canonicalize()
        .map_err(|_| Error::Config("找不到用户 home 目录".into()))?;
    let requested = input.map(str::trim).filter(|value| !value.is_empty());
    let target = match requested {
        Some("~") => home.clone(),
        Some(value) if value.starts_with("~/") => home.join(&value[2..]),
        Some(value) => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                path
            } else {
                home.join(path)
            }
        }
        None => home.clone(),
    };
    let target = target
        .canonicalize()
        .map_err(|_| Error::Config("目录不存在".into()))?;
    if !target.starts_with(&home) {
        return Err(Error::Config("路径超出可浏览范围".into()));
    }
    if !target.is_dir() {
        return Err(Error::Config("路径不是目录".into()));
    }
    let mut directories = Vec::new();
    let entries = std::fs::read_dir(&target).map_err(|_| Error::Config("目录无法读取".into()))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let Ok(child) = entry.path().canonicalize() else {
            continue;
        };
        if !child.starts_with(&home) {
            continue;
        }
        directories.push(json!({
            "name": name,
            "path": child.to_string_lossy(),
        }));
    }
    directories.sort_by(|left, right| {
        let left = left.get("name").and_then(Value::as_str).unwrap_or_default();
        let right = right
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        left.to_lowercase().cmp(&right.to_lowercase())
    });
    let parent = if target == home {
        Value::Null
    } else {
        target
            .parent()
            .filter(|parent| parent.starts_with(&home))
            .map(|parent| Value::String(parent.to_string_lossy().into_owned()))
            .unwrap_or(Value::Null)
    };
    Ok(json!({
        "path": target.to_string_lossy(),
        "home": home.to_string_lossy(),
        "parent": parent,
        "directories": directories,
    }))
}

fn internal_error(_: impl std::fmt::Display) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (l, r) in left.iter().zip(right.iter()) {
        diff |= l ^ r;
    }
    diff == 0
}

// SocketAddr 仅在构造监听器时使用，避免未使用告警。
#[allow(dead_code)]
fn assert_socket_addr(_: SocketAddr) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_matches_only_equal_inputs() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"", b"a"));
    }

    #[test]
    fn lan_ip_resolves_on_connected_hosts() {
        // 无网环境返回 None 属正常；有网时必须是合法 IP 字符串。
        if let Some(ip) = lan_ip() {
            assert!(ip.parse::<std::net::IpAddr>().is_ok());
        }
    }

    #[test]
    fn advertised_port_defaults_when_unset() {
        // 未设置时使用默认端口。
        let port = ADVERTISED_PORT
            .lock()
            .unwrap()
            .unwrap_or(DEFAULT_MOBILE_PORT);
        assert_eq!(port, DEFAULT_MOBILE_PORT);
    }

    #[test]
    fn fs_browse_defaults_to_home_and_lists_directories() {
        let value = browse_directories(None).expect("home");
        assert!(value["path"].is_string());
        assert!(value["home"].is_string());
        assert!(value["directories"].is_array());
        for entry in value["directories"].as_array().unwrap() {
            let name = entry["name"].as_str().unwrap();
            assert!(!name.starts_with('.'));
            assert!(entry["path"].is_string());
        }
    }

    #[test]
    fn fs_browse_rejects_missing_and_outside_paths() {
        assert!(browse_directories(Some("/definitely/not/a/real/directory-xyz")).is_err());
        if let Some(parent) =
            dirs::home_dir().and_then(|home| home.parent().map(|p| p.to_path_buf()))
        {
            assert!(browse_directories(Some(&parent.display().to_string())).is_err());
        }
    }
}
