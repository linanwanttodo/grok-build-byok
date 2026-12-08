//! Implements Cursor analytics endpoints and event handling.
use axum::{
    body::{to_bytes, Body},
    extract::Extension,
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use prost::Message;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{api::cursor::proxy, cursor::protocol::connect, local_app, Error, Result};

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";
const AGENT_RETRIES_GATE: &str = "nal_agent_retries";
/// Inject MCP tools as a compact namespace catalog instead of sending every
/// tool schema in the model request.
const META_MCP_TOOL_GATE: &str = "meta_mcp_tool";
/// Keep only tool names (and server instructions) in the meta descriptors.
const MCP_META_SLIM_GATE: &str = "mcp_meta_tool_slim_descriptors";
/// Goal continuation is scheduled by the workbench itself, so its gate must be
/// on for the client to dispatch `GoalContinuationAction` while idle.
const AGENT_GOAL_CONTINUATION_GATE: &str = "agent_goal_continuation";
/// The local agent Tool generator only exposes CreateGoal/UpdateGoal when this
/// feature flag is on.
const ENABLE_GOAL_TOOLS_GATE: &str = "enableGoalTools";
/// Statsig treats gates missing from the local bootstrap as false, so the local
/// agent host must opt into interrupting a running subagent explicitly.
const SUBAGENT_SUPPORT_INTERRUPT_GATE: &str = "subagent_support_interrupt";
/// The client-owned agent loop sends RunInference rather than AgentRunRequest
/// over BidiAppend.
const AGENT_HOST_LOCAL_LOOP_GATE: &str = "agent_host_local_loop";
/// Cursor's own agent host daemon serves agent runs outside the local backend.
/// Disable it so agent turns reach the local server.
const AGENT_HOST_GATE: &str = "cursor_agent_host";
/// The WebSocket agent transport bypasses the local HTTP service entirely.
/// Disable it so agent runs use BidiAppend/RunSSE, which the local server
/// implements.
const AGENT_WEBSOCKET_GATE: &str = "nal_websocket_client";
/// Keep JSON schema transport on for MCP tool arguments.
const MCP_INPUT_SCHEMA_JSON_GATE: &str = "mcp_input_schema_json";
/// Cursor's Agents window only enables its translations (and the language
/// switcher in its settings) when this gate is on. The local bootstrap must
/// mirror it, otherwise the BYOK takeover silently hides the language option.
const MOLTEN_I18N_GATE: &str = "molten_i18n";
const LOCAL_RULE: &str = "local_enabled";

#[derive(Clone, PartialEq, Message)]
struct BootstrapStatsigResponse {
    #[prost(string, tag = "1")]
    config: String,
    #[prost(uint64, tag = "2")]
    generated_at_ms: u64,
}

pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let user_id = local_app::request_cursor_subject(request.headers());
    let store = upstream.network().store().clone();
    if local_app::request_uses_local_cursor_token(request.headers()) {
        consume_body(request).await?;
        return local_response(&store, user_id.as_deref()).await;
    }
    match proxy::forward_buffered(&upstream, request).await {
        Ok(response) if response.status.is_success() => {
            match patch_upstream(&store, response).await {
                Ok(response) => Ok(response),
                Err(error) => {
                    tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using local bootstrap");
                    local_response(&store, user_id.as_deref()).await
                }
            }
        }
        Ok(response) => {
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap was rejected; using local bootstrap");
            local_response(&store, user_id.as_deref()).await
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using local bootstrap");
            local_response(&store, user_id.as_deref()).await
        }
    }
}

async fn consume_body(request: Request<Body>) -> Result<()> {
    to_bytes(request.into_body(), 64 << 20)
        .await
        .map_err(|error| Error::Protocol(format!("cannot read Statsig request body: {error}")))?;
    Ok(())
}

async fn patch_upstream(
    store: &crate::store::Store,
    response: proxy::BufferedResponse,
) -> Result<Response<Body>> {
    let (framed, payload) = connect::unary_payload(&response.body)?;
    let mut message = BootstrapStatsigResponse::decode(payload.as_ref())?;
    let mut config = serde_json::from_str::<Value>(&message.config)?;
    // 保存 Cursor 的原始配置：本地兜底时以它为基线，新增的门控会自然出现。
    if let Err(error) = store.set_statsig_cache(&message.config).await {
        tracing::warn!(%error, "failed to cache the Cursor Statsig config");
    }
    enable_agent_retries(&mut config)?;
    message.config = serde_json::to_string(&config)?;
    Ok(response.with_body(connect::encode_unary(&message, framed)?))
}

async fn local_response(
    store: &crate::store::Store,
    user_id: Option<&str>,
) -> Result<Response<Body>> {
    let generated_at_ms = chrono::Utc::now().timestamp_millis() as u64;
    let user_id = user_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("local_ultra");
    let cached = store.statsig_cache().await.ok().flatten();
    let config = local_config(cached.as_deref(), user_id, generated_at_ms)?;
    let message = BootstrapStatsigResponse {
        config: serde_json::to_string(&config)?,
        generated_at_ms,
    };
    let body = message.encode_to_vec();
    let mut response = Response::new(Body::from(body.clone()));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        body.len()
            .to_string()
            .parse()
            .expect("body length is a valid header value"),
    );
    Ok(response)
}

/// 本地兜底配置：以最近一次成功拉取的 Cursor 配置为基线，只覆盖身份字段
/// 与 BYOK 必须改写的门控。这样 Cursor 新增的功能门控不需要改代码。
fn local_config(cached: Option<&str>, user_id: &str, generated_at_ms: u64) -> Result<Value> {
    let mut config = cached
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig config must be an object".into()))?;
    root.insert(
        "user".into(),
        json!({
            "userID": user_id,
            "customIDs": { "localUserID": user_id }
        }),
    );
    root.insert(
        "sdkParams".into(),
        json!({
            "stableID": user_id,
            "disableDiagnosticsLogging": true
        }),
    );
    root.insert("has_updates".into(), json!(true));
    root.insert("time".into(), json!(generated_at_ms));
    root.entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()));
    root.entry("dynamic_configs")
        .or_insert_with(|| Value::Object(Map::new()));
    root.entry("layer_configs")
        .or_insert_with(|| Value::Object(Map::new()));
    root.entry("hash_used").or_insert_with(|| json!("none"));
    enable_agent_retries(&mut config)?;
    Ok(config)
}

fn enable_agent_retries(config: &mut Value) -> Result<()> {
    let enabled_gates = [
        AGENT_RETRIES_GATE,
        META_MCP_TOOL_GATE,
        MCP_META_SLIM_GATE,
        MCP_INPUT_SCHEMA_JSON_GATE,
        AGENT_GOAL_CONTINUATION_GATE,
        ENABLE_GOAL_TOOLS_GATE,
        SUBAGENT_SUPPORT_INTERRUPT_GATE,
        AGENT_HOST_LOCAL_LOOP_GATE,
        MOLTEN_I18N_GATE,
    ]
    .map(|name| statsig_key(config, name));
    let disabled_gates =
        [AGENT_HOST_GATE, AGENT_WEBSOCKET_GATE].map(|name| statsig_key(config, name));
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    let gates = root
        .entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig feature_gates must be an object".into()))?;
    for gate_key in enabled_gates {
        gates.insert(gate_key.clone(), enabled_gate(&gate_key));
    }
    for gate_key in disabled_gates {
        gates.insert(gate_key.clone(), disabled_gate(&gate_key));
    }
    Ok(())
}

fn statsig_key(config: &Value, name: &str) -> String {
    match config.get("hash_used").and_then(Value::as_str) {
        Some("djb2") => djb2(name),
        Some("sha256") => STANDARD.encode(Sha256::digest(name.as_bytes())),
        _ => name.to_owned(),
    }
}

fn djb2(value: &str) -> String {
    value
        .encode_utf16()
        .fold(0_u32, |hash, character| {
            hash.wrapping_mul(31).wrapping_add(u32::from(character))
        })
        .to_string()
}

fn enabled_gate(name: &str) -> Value {
    gate_value(name, true)
}

fn disabled_gate(name: &str) -> Value {
    gate_value(name, false)
}

fn gate_value(name: &str, value: bool) -> Value {
    json!({
        "name": name,
        "value": value,
        "rule_id": LOCAL_RULE,
        "ruleID": LOCAL_RULE,
        "group_name": LOCAL_RULE,
        "groupName": LOCAL_RULE,
        "secondary_exposures": [],
        "secondaryExposures": [],
        "undelegated_secondary_exposures": [],
        "undelegatedSecondaryExposures": [],
        "is_device_based": false,
        "isDeviceBased": false,
        "id_type": "userID",
        "idType": "userID"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_transport_gates_are_pinned_for_the_local_backend() {
        let mut config = json!({
            "feature_gates": {},
            "hash_used": "none",
        });
        enable_agent_retries(&mut config).unwrap();

        let gates = &config["feature_gates"];
        assert_eq!(gates[AGENT_RETRIES_GATE]["value"], true);
        assert_eq!(gates[META_MCP_TOOL_GATE]["value"], true);
        assert_eq!(gates[AGENT_HOST_LOCAL_LOOP_GATE]["value"], true);
        assert_eq!(gates[AGENT_GOAL_CONTINUATION_GATE]["value"], true);
        // Statsig reads a missing gate as false, which blocks subagent
        // resume-with-interrupt.
        assert_eq!(gates[SUBAGENT_SUPPORT_INTERRUPT_GATE]["value"], true);
        // Missing this gate hides the Agents window language switcher.
        assert_eq!(gates[MOLTEN_I18N_GATE]["value"], true);
        // Cursor's own agent host and its WebSocket transport bypass the local
        // backend, so both must be off for agent turns to reach this server.
        assert_eq!(gates[AGENT_HOST_GATE]["value"], false);
        assert_eq!(gates[AGENT_WEBSOCKET_GATE]["value"], false);
    }

    #[test]
    fn local_config_keeps_gates_from_the_cached_cursor_config() {
        let cached = json!({
            "feature_gates": {
                "brand_new_feature": {
                    "name": "brand_new_feature",
                    "value": true,
                }
            },
            "hash_used": "none",
        })
        .to_string();
        let config = local_config(Some(&cached), "local_ultra", 7).expect("config");
        assert_eq!(config["feature_gates"]["brand_new_feature"]["value"], true);
        assert_eq!(config["feature_gates"][MOLTEN_I18N_GATE]["value"], true);
        assert_eq!(config["hash_used"], "none");
        assert_eq!(config["time"], 7);
        assert_eq!(config["user"]["userID"], "local_ultra");
    }

    #[test]
    fn local_config_without_a_cache_still_enables_the_local_gates() {
        let config = local_config(None, "local_ultra", 1).expect("config");
        assert_eq!(config["feature_gates"][AGENT_RETRIES_GATE]["value"], true);
        assert_eq!(config["feature_gates"][AGENT_HOST_GATE]["value"], false);
    }

    #[test]
    fn disabled_gates_keep_the_gate_shape() {
        let gate = disabled_gate(AGENT_WEBSOCKET_GATE);
        assert_eq!(gate["value"], false);
        assert_eq!(gate["name"], AGENT_WEBSOCKET_GATE);
        assert_eq!(gate["rule_id"], LOCAL_RULE);
    }
}
