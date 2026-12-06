//! Publishes the configured model catalog to Cursor.
use axum::{
    body::{Body, Bytes},
    extract::{Extension, State},
    http::{header, HeaderValue, Request, Response, StatusCode},
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use bytes::{BufMut, BytesMut};
use prost::Message;
use serde_json::{Map, Value};

use crate::{
    api::cursor::proxy::{self, CursorProxy},
    config,
    cursor::{
        protocol::{connect::unary_payload, proto::agent::v1 as agent},
        services::{auto_router, official_catalog::OfficialCatalog},
        transport::TransportRegistry,
    },
    model::{format_token_count, parse_token_count, ModelConfig},
    plugin::PluginModelDescriptor,
    Error, Result,
};

const CATALOG_CACHE_DIR: &str = "cache";
const CATALOG_CACHE_FILE: &str = "cursor-available-models.pb";
/// Last successfully merged `AvailableModels` body (official models plus BYOK
/// additions). Cursor filters `aiSettings.modelOverrideDisabled` to the IDs in
/// each catalog response, so answering a transient upstream failure with a
/// local-only catalog makes it silently forget every hidden official model.
///
/// The cache is persisted because an app restart would otherwise lose the last
/// complete catalog; the first request after a restart can fail before a new
/// complete catalog is fetched, which is exactly when Cursor prunes the user's
/// hidden-model choices.
static LAST_COMPLETE_CATALOG: std::sync::Mutex<Option<Bytes>> = std::sync::Mutex::new(None);
static CATALOG_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, PartialEq, Message)]
struct AvailableModelsAddition {
    #[prost(string, repeated, tag = "1")]
    model_names: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    models: Vec<AvailableModel>,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModel {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    default_on: bool,
    #[prost(bool, optional, tag = "5")]
    supports_agent: Option<bool>,
    #[prost(int32, optional, tag = "6")]
    degradation_status: Option<i32>,
    #[prost(message, optional, tag = "8")]
    tooltip_data: Option<TooltipData>,
    #[prost(bool, optional, tag = "9")]
    supports_thinking: Option<bool>,
    #[prost(bool, optional, tag = "10")]
    supports_images: Option<bool>,
    #[prost(bool, optional, tag = "14")]
    supports_max_mode: Option<bool>,
    #[prost(int32, optional, tag = "15")]
    context_token_limit: Option<i32>,
    #[prost(int32, optional, tag = "16")]
    context_token_limit_for_max_mode: Option<i32>,
    #[prost(string, optional, tag = "17")]
    client_display_name: Option<String>,
    #[prost(string, optional, tag = "18")]
    server_model_name: Option<String>,
    #[prost(bool, optional, tag = "19")]
    supports_non_max_mode: Option<bool>,
    #[prost(message, optional, tag = "20")]
    tooltip_data_for_max_mode: Option<TooltipData>,
    #[prost(bool, optional, tag = "21")]
    is_recommended_for_background_composer: Option<bool>,
    #[prost(bool, optional, tag = "22")]
    supports_plan_mode: Option<bool>,
    #[prost(string, optional, tag = "24")]
    inputbox_short_model_name: Option<String>,
    #[prost(bool, optional, tag = "25")]
    supports_sandboxing: Option<bool>,
    #[prost(bool, optional, tag = "26")]
    supports_cmd_k: Option<bool>,
    #[prost(message, repeated, tag = "29")]
    parameter_definitions: Vec<ModelParameterDefinition>,
    #[prost(message, repeated, tag = "30")]
    variants: Vec<ModelVariant>,
    #[prost(string, repeated, tag = "36")]
    legacy_slugs: Vec<String>,
    #[prost(int32, optional, tag = "38")]
    named_model_section_index: Option<i32>,
    #[prost(string, optional, tag = "41")]
    vendor_name: Option<String>,
    #[prost(message, optional, tag = "42")]
    vendor: Option<AvailableModelVendor>,
    #[prost(bool, optional, tag = "45")]
    supports_smart_mode_classifier: Option<bool>,
    #[prost(message, repeated, tag = "48")]
    model_picker_badges: Vec<ModelPickerBadge>,
}

#[derive(Clone, PartialEq, Message)]
struct TooltipData {
    #[prost(string, optional, tag = "7")]
    markdown_content: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterDefinition {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, optional, tag = "3")]
    markdown_tooltip: Option<String>,
    #[prost(message, optional, tag = "4")]
    parameter_type: Option<ModelParameterType>,
    #[prost(bool, optional, tag = "5")]
    is_cycleable_by_hotkey: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterType {
    #[prost(message, optional, tag = "1")]
    boolean_parameter: Option<BooleanParameter>,
    #[prost(message, optional, tag = "2")]
    enum_parameter: Option<EnumParameter>,
}

#[derive(Clone, PartialEq, Message)]
struct BooleanParameter {
    #[prost(message, repeated, tag = "1")]
    values: Vec<BooleanParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
struct BooleanParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    display_name: Option<String>,
    #[prost(bool, optional, tag = "3")]
    increases_model_cost: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct EnumParameter {
    #[prost(message, repeated, tag = "1")]
    values: Vec<EnumParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
struct EnumParameterValue {
    #[prost(string, tag = "1")]
    value: String,
    #[prost(string, optional, tag = "2")]
    display_name: Option<String>,
    #[prost(bool, optional, tag = "3")]
    increases_model_cost: Option<bool>,
    #[prost(string, optional, tag = "5")]
    markdown_tooltip: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelVariant {
    #[prost(message, repeated, tag = "1")]
    parameter_values: Vec<ModelParameterValue>,
    #[prost(string, tag = "2")]
    display_name: String,
    #[prost(bool, tag = "3")]
    is_max_mode: bool,
    #[prost(bool, optional, tag = "4")]
    is_default_max_config: Option<bool>,
    #[prost(bool, optional, tag = "5")]
    is_default_non_max_config: Option<bool>,
    #[prost(message, optional, tag = "6")]
    tooltip_data: Option<TooltipData>,
    #[prost(string, optional, tag = "8")]
    display_name_outside_picker: Option<String>,
    #[prost(string, optional, tag = "9")]
    variant_string_representation: Option<String>,
    #[prost(string, optional, tag = "11")]
    legacy_slug: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ModelParameterValue {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    value: String,
}

#[derive(Clone, PartialEq, Message)]
struct ModelPickerBadge {
    #[prost(string, tag = "1")]
    label: String,
    #[prost(int32, tag = "2")]
    variant: i32,
    #[prost(bool, tag = "3")]
    dismiss_on_selection: bool,
}

#[derive(Clone, PartialEq, Message)]
struct AvailableModelVendor {
    #[prost(int32, tag = "1")]
    id: i32,
    #[prost(string, tag = "2")]
    display_name: String,
}

#[derive(Clone, PartialEq, Message)]
struct UsableModelsAddition {
    #[prost(message, repeated, tag = "1")]
    models: Vec<agent::ModelDetails>,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelResponse {
    #[prost(string, tag = "1")]
    model: String,
    #[prost(string, tag = "2")]
    thinking_model: String,
    #[prost(bool, tag = "3")]
    max_mode: bool,
    #[prost(string, tag = "4")]
    next_default_set_date: String,
}

#[derive(Clone, PartialEq, Message)]
struct DefaultModelNudgeDataResponse {
    #[prost(string, tag = "1")]
    nudge_date: String,
    #[prost(bool, tag = "2")]
    should_default_switch_on_new_chat: bool,
    #[prost(string, repeated, tag = "3")]
    models_with_no_default_switch: Vec<String>,
    #[prost(string, tag = "4")]
    conversion_model_override: String,
}

const CLI_LOCAL_MODEL_API_KEY: &str = "cursor-byok-local";

const CONTEXTS: [(&str, &str); 5] = [
    ("200k", "200K"),
    ("356k", "356K"),
    ("500k", "500K"),
    ("800k", "800K"),
    ("1m", "1M"),
];
const EFFORTS: [(&str, &str); 5] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
];
const DEFAULT_CONTEXT: &str = "200k";

fn configured_context(tokens: Option<u64>) -> Option<(String, String)> {
    let tokens = tokens?;
    CONTEXTS
        .into_iter()
        .find(|(value, _)| parse_token_count(value) == Some(tokens))
        .map(|(value, display_name)| (value.to_owned(), display_name.to_owned()))
        .or_else(|| Some((tokens.to_string(), format_token_count(tokens))))
}

fn context_options(context_window_tokens: Option<u64>) -> Vec<(String, String)> {
    let configured = configured_context(context_window_tokens);
    let mut contexts = Vec::with_capacity(CONTEXTS.len() + usize::from(configured.is_some()));
    if let Some(context) = configured.as_ref() {
        contexts.push(context.clone());
    }
    contexts.extend(
        CONTEXTS
            .into_iter()
            .filter(|(value, _)| {
                configured
                    .as_ref()
                    .is_none_or(|(configured_value, _)| configured_value != value)
            })
            .map(|(value, display_name)| (value.to_owned(), display_name.to_owned())),
    );
    contexts
}

pub async fn available_models(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(catalog): Extension<OfficialCatalog>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let token = OfficialCatalog::token_key(request.headers());
    let models = registry.store().models().await?;
    let plugin_models = match registry.plugins() {
        Some(plugins) => plugins.configured_models().await,
        None => Vec::new(),
    };
    tracing::info!(
        model_count = models.len(),
        plugin_model_count = plugin_models.len(),
        "appending BYOK models to Cursor AvailableModels"
    );
    let aliases = crate::alias::catalog_entries(registry.store()).await?;
    let local_names = models
        .iter()
        .map(|model| model.model_hash.clone())
        .chain(plugin_models.iter().map(|model| model.id.clone()))
        .chain(aliases.iter().map(|alias| alias.name.clone()))
        .collect::<std::collections::HashSet<_>>();
    let mut available_models = models.iter().map(available_model).collect::<Vec<_>>();
    available_models.extend(plugin_models.iter().map(available_plugin_model));
    available_models.extend(aliases.iter().map(available_alias));
    let local = AvailableModelsAddition {
        model_names: local_names.iter().cloned().collect(),
        models: available_models,
    }
    .encode_to_vec();
    match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) if upstream.status.is_success() => {
            if let Ok((_, payload)) = unary_payload(&upstream.body) {
                let byok_hashes = models
                    .iter()
                    .map(|model| model.model_hash.clone())
                    .collect::<std::collections::HashSet<_>>();
                if let Ok(slugs) = super::official_catalog::slugs_from_available_models_payload(
                    &payload,
                    &byok_hashes,
                ) {
                    catalog.remember_available_models(token, slugs);
                }
            }
            let upstream_body = upstream.body.clone();
            match merge_response(upstream, local.clone()) {
                Ok((response, _body, upstream_models)) => {
                    if upstream_models {
                        remember_catalog(&upstream_body);
                        Ok(response)
                    } else {
                        tracing::warn!(
                            "Cursor AvailableModels returned no models; serving the last complete catalog or BYOK-only"
                        );
                        Ok(local_response(fallback_catalog_body(
                            cached_catalog(),
                            &local,
                            &local_names,
                        )?))
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "Cursor AvailableModels merge failed");
                    Ok(local_response(fallback_catalog_body(
                        cached_catalog(),
                        &local,
                        &local_names,
                    )?))
                }
            }
        }
        Ok(upstream) => {
            tracing::warn!(
                status = %upstream.status,
                "Cursor AvailableModels upstream rejected request"
            );
            Ok(local_response(fallback_catalog_body(
                cached_catalog(),
                &local,
                &local_names,
            )?))
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor AvailableModels upstream unavailable");
            Ok(local_response(fallback_catalog_body(
                cached_catalog(),
                &local,
                &local_names,
            )?))
        }
    }
}

pub async fn usable_models(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let models = registry.store().models().await?;
    let plugin_models = match registry.plugins() {
        Some(plugins) => plugins.configured_models().await,
        None => Vec::new(),
    };
    tracing::info!(
        model_count = models.len(),
        plugin_model_count = plugin_models.len(),
        "appending BYOK models to Cursor GetUsableModels"
    );
    let aliases = crate::alias::catalog_entries(registry.store()).await?;
    let local = UsableModelsAddition {
        models: models
            .iter()
            .map(usable_model)
            .chain(plugin_models.iter().map(usable_plugin_model))
            .chain(aliases.iter().map(usable_alias))
            .collect(),
    }
    .encode_to_vec();
    match proxy::forward_buffered(&proxy, request).await {
        Ok(upstream) if upstream.status.is_success() => {
            merge_response(upstream, local).map(|(response, _, _)| response)
        }
        Ok(upstream) => {
            tracing::warn!(
                status = %upstream.status,
                "Cursor GetUsableModels upstream rejected request; using local catalog"
            );
            Ok(local_response(local))
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor GetUsableModels upstream unavailable; using local catalog");
            Ok(local_response(local))
        }
    }
}

pub async fn default_model_for_cli(
    State(registry): State<TransportRegistry>,
) -> Result<Response<Body>> {
    let models = registry.store().models().await?;
    let configured = resolved_default_model(&registry, &models).await?;
    let plugin_models = configured_plugin_models(&registry).await;
    Ok(local_response(
        agent::GetDefaultModelForCliResponse {
            model: default_model_details(&models, &plugin_models, configured.as_deref()),
        }
        .encode_to_vec(),
    ))
}

pub async fn default_model(State(registry): State<TransportRegistry>) -> Result<Response<Body>> {
    let models = registry.store().models().await?;
    let configured = resolved_default_model(&registry, &models).await?;
    let plugin_models = configured_plugin_models(&registry).await;
    Ok(local_response(
        default_model_response(&models, &plugin_models, configured.as_deref()).encode_to_vec(),
    ))
}

/// Auto 的固定解析结果。默认模式返回配置的默认模型;智能模式返回
/// 均衡档模型,因为 `GetDefaultModel` 没有请求上下文可用。
async fn resolved_default_model(
    registry: &TransportRegistry,
    _models: &[ModelConfig],
) -> Result<Option<String>> {
    let configured = registry.store().default_model_id().await?;
    let candidates =
        auto_router::configured_model_ids(registry.store(), registry.plugins()).await?;
    Ok(crate::model::resolve_default_model_id(
        configured.as_deref(),
        &candidates,
    ))
}

pub async fn default_model_nudge(
    State(registry): State<TransportRegistry>,
) -> Result<Response<Body>> {
    let models = registry.store().models().await?;
    let plugin_models = configured_plugin_models(&registry).await;
    Ok(local_response(
        default_model_nudge_response(&models, &plugin_models).encode_to_vec(),
    ))
}

pub async fn get_allowed_model_intents(
    State(registry): State<TransportRegistry>,
) -> Result<Response<Body>> {
    let candidates =
        auto_router::configured_model_ids(registry.store(), registry.plugins()).await?;
    Ok(local_response(
        agent::GetAllowedModelIntentsResponse {
            model_intents: allowed_model_intents(&candidates),
        }
        .encode_to_vec(),
    ))
}

/// `GetAllowedModelIntents` 的固定意图列表:三个标准意图(Cursor 客户端的
/// Auto 快速/均衡/推理档位)加上每个 BYOK 模型的 hash,让 Auto 拾取器能
/// 看到全部已配置模型。意图到具体模型的解析是后续服务端工作。
fn allowed_model_intents(candidates: &[String]) -> Vec<String> {
    const STANDARD_INTENTS: [&str; 3] = ["fast", "balanced", "reasoning"];
    STANDARD_INTENTS
        .into_iter()
        .map(str::to_owned)
        .chain(candidates.iter().cloned())
        .collect()
}

async fn configured_plugin_models(registry: &TransportRegistry) -> Vec<PluginModelDescriptor> {
    match registry.plugins() {
        Some(plugins) => plugins.configured_models().await,
        None => Vec::new(),
    }
}

fn default_model_details(
    models: &[ModelConfig],
    plugin_models: &[PluginModelDescriptor],
    configured: Option<&str>,
) -> Option<agent::ModelDetails> {
    if let Some(configured) = configured {
        if let Some(model) = models.iter().find(|model| model.model_hash == configured) {
            return Some(usable_model(model));
        }
        if let Some(model) = plugin_models.iter().find(|model| model.id == configured) {
            return Some(usable_plugin_model(model));
        }
    }
    models
        .first()
        .map(usable_model)
        .or_else(|| plugin_models.first().map(usable_plugin_model))
}

fn default_model_id<'a>(
    models: &'a [ModelConfig],
    plugin_models: &'a [PluginModelDescriptor],
    configured: Option<&str>,
) -> &'a str {
    if let Some(configured) = configured {
        if let Some(model) = models.iter().find(|model| model.model_hash == configured) {
            return model.model_hash.as_str();
        }
        if let Some(model) = plugin_models.iter().find(|model| model.id == configured) {
            return model.id.as_str();
        }
    }
    models
        .first()
        .map(|model| model.model_hash.as_str())
        .or_else(|| plugin_models.first().map(|model| model.id.as_str()))
        .unwrap_or_default()
}

fn default_model_response(
    models: &[ModelConfig],
    plugin_models: &[PluginModelDescriptor],
    configured: Option<&str>,
) -> DefaultModelResponse {
    let model = default_model_id(models, plugin_models, configured).to_owned();
    // Max 开关随默认模型的真实上下文位档走：模型配置了超出默认档（200k）
    // 的上下文即视为支持 Max，而不是硬编码关闭导致选择器里 Max 消失。
    let max_mode = models
        .iter()
        .find(|config| config.model_hash == model)
        .map(|config| available_model(config).supports_max_mode == Some(true))
        .unwrap_or(false);
    DefaultModelResponse {
        thinking_model: model.clone(),
        model,
        max_mode,
        next_default_set_date: String::new(),
    }
}

fn default_model_nudge_response(
    models: &[ModelConfig],
    plugin_models: &[PluginModelDescriptor],
) -> DefaultModelNudgeDataResponse {
    DefaultModelNudgeDataResponse {
        nudge_date: "0".into(),
        should_default_switch_on_new_chat: false,
        models_with_no_default_switch: models
            .iter()
            .map(|model| model.model_hash.clone())
            .chain(plugin_models.iter().map(|model| model.id.clone()))
            .collect(),
        conversion_model_override: String::new(),
    }
}

fn merge_response(
    upstream: proxy::BufferedResponse,
    extra: Vec<u8>,
) -> Result<(Response<Body>, Bytes, bool)> {
    let (framed, payload) = match unary_payload(&upstream.body) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(
                %error,
                "Cursor model catalog frame unsupported for BYOK merge; failing open with upstream response"
            );
            let body = upstream.body.clone();
            return Ok((upstream.into_response(), body, false));
        }
    };
    // `model_names` (field 1) is empty in real Cursor responses; the catalog
    // itself is the repeated `models` field (2).
    let upstream_models = !top_level_models(&payload).is_empty();
    let body = if framed {
        let mut merged = BytesMut::with_capacity(5 + payload.len() + extra.len());
        merged.put_u8(0);
        merged.put_u32((payload.len() + extra.len()) as u32);
        merged.extend_from_slice(&payload);
        merged.extend_from_slice(&extra);
        merged.freeze()
    } else {
        let mut merged = BytesMut::with_capacity(payload.len() + extra.len());
        merged.extend_from_slice(&payload);
        merged.extend_from_slice(&extra);
        merged.freeze()
    };
    let response = upstream.with_body(body.clone());
    Ok((response, body, upstream_models))
}

fn remember_catalog(body: &Bytes) {
    match LAST_COMPLETE_CATALOG.lock() {
        Ok(mut cached) => *cached = Some(body.clone()),
        Err(error) => tracing::warn!(%error, "Cursor catalog cache lock poisoned"),
    }
    let Some(path) = catalog_cache_path() else {
        return;
    };
    if let Err(error) = write_catalog(&path, body) {
        tracing::warn!(
            %error,
            path = %path.display(),
            "failed to persist the complete Cursor catalog"
        );
    }
}

fn cached_catalog() -> Option<Bytes> {
    if let Ok(cached) = LAST_COMPLETE_CATALOG.lock() {
        if let Some(body) = cached.as_ref() {
            return Some(body.clone());
        }
    }
    let path = catalog_cache_path()?;
    match read_catalog(&path) {
        Ok(Some(body)) => {
            tracing::info!(
                bytes = body.len(),
                path = %path.display(),
                "loaded the persisted complete Cursor catalog"
            );
            if let Ok(mut cached) = LAST_COMPLETE_CATALOG.lock() {
                *cached = Some(body.clone());
            }
            Some(body)
        }
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                %error,
                path = %path.display(),
                "failed to read the persisted Cursor catalog"
            );
            None
        }
    }
}

fn catalog_cache_path() -> Option<PathBuf> {
    config::managed_data_dir()
        .ok()
        .map(|directory| directory.join(CATALOG_CACHE_DIR).join(CATALOG_CACHE_FILE))
}

fn read_catalog(path: &Path) -> std::io::Result<Option<Bytes>> {
    match std::fs::read(path) {
        Ok(bytes) if bytes.is_empty() => Ok(None),
        Ok(bytes) => Ok(Some(Bytes::from(bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_catalog(path: &Path, body: &Bytes) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "catalog cache path has no parent directory",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    let temporary = temporary_catalog_path(path);
    std::fs::write(&temporary, body)?;
    std::fs::rename(&temporary, path)
}

/// Concurrent catalog refreshes each need their own temporary file; a shared
/// `.tmp` name lets one writer publish another writer's half-written body.
fn temporary_catalog_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "tmp.{}.{}",
        std::process::id(),
        CATALOG_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn fallback_catalog_body(
    cached: Option<Bytes>,
    local: &[u8],
    local_names: &std::collections::HashSet<String>,
) -> Result<Vec<u8>> {
    // A missing cache means no complete catalog was ever observed, so Cursor
    // has no hidden official model IDs to prune. Refusing here would leave a
    // fresh install with no model list at all, so serve the BYOK models that
    // are the reason this gateway exists.
    let Some(body) = cached else {
        tracing::warn!("no complete Cursor catalog is cached; serving a BYOK-only catalog");
        return Ok(local.to_vec());
    };
    tracing::warn!(
        bytes = body.len(),
        "serving the last complete Cursor catalog with fresh BYOK entries"
    );
    let (framed, payload) = unary_payload(&body)?;
    let stripped = strip_local_models(&payload, local_names)?;
    let mut merged = Vec::with_capacity(5 + stripped.len() + local.len());
    if framed {
        merged.push(0);
        merged.extend_from_slice(&((stripped.len() + local.len()) as u32).to_be_bytes());
    }
    merged.extend_from_slice(&stripped);
    merged.extend_from_slice(local);
    Ok(merged)
}

/// Drops catalog entries that belong to the current local model set. The
/// persisted catalog can outlive model edits; replaying an entry captured
/// before a context/variant change makes Cursor reject the selection as an
/// unknown model instead of asking the local backend.
fn strip_local_models(
    payload: &[u8],
    local_names: &std::collections::HashSet<String>,
) -> Result<Vec<u8>> {
    let mut output = Vec::with_capacity(payload.len());
    let mut position = 0usize;
    while position < payload.len() {
        let start = position;
        let (field, value) = read_wire_field(payload, &mut position)
            .ok_or_else(|| Error::Protocol("malformed catalog field".into()))?;
        if field == 2 {
            if let Some(name) = value.and_then(|value| first_string_field(value, 1)) {
                if local_names.contains(name) {
                    continue;
                }
            }
        }
        output.extend_from_slice(&payload[start..position]);
    }
    Ok(output)
}

fn first_string_field(payload: &[u8], tag: u64) -> Option<&str> {
    let mut position = 0usize;
    while let Some((field, value)) = read_wire_field(payload, &mut position) {
        if field == tag {
            return value.and_then(|value| std::str::from_utf8(value).ok());
        }
    }
    None
}

/// Names from the repeated `models` field (2). Real `AvailableModels` responses
/// leave `model_names` (field 1) empty, so this is the completeness signal.
fn top_level_models(payload: &[u8]) -> Vec<String> {
    let mut models = Vec::new();
    let mut offset = 0;
    while let Some((number, value)) = read_wire_field(payload, &mut offset) {
        if number != 2 {
            continue;
        }
        let Some(inner) = value else {
            continue;
        };
        let mut inner_offset = 0;
        while let Some((number, field)) = read_wire_field(inner, &mut inner_offset) {
            if number == 1 {
                if let Some(name) = field.and_then(|bytes| std::str::from_utf8(bytes).ok()) {
                    models.push(name.to_string());
                    break;
                }
            }
        }
    }
    models
}

fn read_wire_field<'a>(payload: &'a [u8], offset: &mut usize) -> Option<(u64, Option<&'a [u8]>)> {
    let key = read_varint(payload, offset)?;
    let number = key >> 3;
    match key & 0x7 {
        0 => {
            read_varint(payload, offset)?;
            Some((number, None))
        }
        1 => {
            *offset = offset.checked_add(8)?;
            (*offset <= payload.len()).then_some((number, None))
        }
        2 => {
            let length = read_varint(payload, offset)? as usize;
            let end = offset.checked_add(length)?;
            if end > payload.len() {
                return None;
            }
            let value = &payload[*offset..end];
            *offset = end;
            Some((number, Some(value)))
        }
        5 => {
            *offset = offset.checked_add(4)?;
            (*offset <= payload.len()).then_some((number, None))
        }
        _ => None,
    }
}

fn read_varint(payload: &[u8], offset: &mut usize) -> Option<u64> {
    let mut value = 0_u64;
    for shift in (0..64).step_by(7) {
        let byte = *payload.get(*offset)?;
        *offset += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn local_response(body: Vec<u8>) -> Response<Body> {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    response
}

fn available_model(model: &ModelConfig) -> AvailableModel {
    let contexts = context_options(model.context_window_tokens);
    let configured = configured_context(model.context_window_tokens);
    let normal_limit =
        parse_token_count(DEFAULT_CONTEXT).and_then(|tokens| i32::try_from(tokens).ok());
    let (normal_contexts, max_contexts): (Vec<_>, Vec<_>) =
        contexts.iter().cloned().partition(|(value, _)| {
            parse_token_count(value).is_none_or(|tokens| {
                tokens <= parse_token_count(DEFAULT_CONTEXT).unwrap_or(u64::MAX)
            })
        });
    let max_default = configured
        .as_ref()
        .map(|(value, _)| value.clone())
        .filter(|_| !max_contexts.is_empty());
    let context_token_limit = normal_limit.or_else(|| {
        model
            .context_window_tokens
            .map(|tokens| tokens.min(i32::MAX as u64) as i32)
    });
    let context_token_limit_for_max_mode = max_contexts
        .is_empty()
        .then_some(context_token_limit)
        .flatten()
        .or_else(|| {
            model
                .context_window_tokens
                .map(|tokens| tokens.min(i32::MAX as u64) as i32)
        });
    let tooltip = model_tooltip(model);
    let mut variants = model_variants(
        &model.model_hash,
        &model.display_name,
        &tooltip,
        &normal_contexts,
        true,
        DEFAULT_CONTEXT,
        false,
    );
    if let Some(max_default) = max_default.as_deref() {
        variants.extend(model_variants(
            &model.model_hash,
            &model.display_name,
            &tooltip,
            &max_contexts,
            true,
            max_default,
            true,
        ));
    }
    let legacy_slugs = variants
        .iter()
        .filter_map(|variant| variant.legacy_slug.clone())
        .collect();
    AvailableModel {
        name: model.model_hash.clone(),
        default_on: true,
        supports_agent: Some(true),
        degradation_status: Some(0),
        tooltip_data: Some(tooltip.clone()),
        supports_thinking: Some(true),
        supports_images: Some(true),
        supports_max_mode: Some(!max_contexts.is_empty()),
        context_token_limit,
        context_token_limit_for_max_mode,
        client_display_name: Some(model.display_name.clone()),
        server_model_name: Some(model.model_hash.clone()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(tooltip),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        inputbox_short_model_name: Some(model.display_name.clone()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        supports_smart_mode_classifier: Some(true),
        parameter_definitions: model_parameters(&contexts, true, normal_limit),
        variants,
        legacy_slugs,
        named_model_section_index: Some(1),
        vendor_name: Some("cursor".into()),
        vendor: Some(AvailableModelVendor {
            id: 6,
            display_name: "Cursor".into(),
        }),
        model_picker_badges: vec![ModelPickerBadge {
            label: model
                .group_name
                .clone()
                .unwrap_or_else(|| provider_host(&model.base_url)),
            variant: 1,
            dismiss_on_selection: false,
        }],
    }
}

/// 徽章回退标签:base_url 的主机名。入库时已校验为带主机的 HTTP(S) URL,
/// 解析失败仅是理论分支,此时原样返回 base_url。
fn provider_host(base_url: &str) -> String {
    reqwest::Url::parse(base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_else(|| base_url.trim().into())
}

/// Serializes the same catalog entries Cursor receives over the wire into the
/// camelCase JSON shape it persists in `state.vscdb`. Used by the local model
/// cache synchronizer so the picker keeps BYOK models after the agent-host
/// module refreshes its own official-only catalog.
pub(crate) fn cursor_catalog_entries(models: &[ModelConfig]) -> Vec<Value> {
    models
        .iter()
        .map(|model| available_model_json(&available_model(model)))
        .collect()
}

pub(crate) fn cursor_catalog_entry_for_alias(alias: &crate::alias::AliasCatalogEntry) -> Value {
    available_model_json(&available_alias(alias))
}

fn available_model_json(model: &AvailableModel) -> Value {
    let mut object = Map::new();
    object.insert("name".into(), model.name.clone().into());
    object.insert("defaultOn".into(), model.default_on.into());
    insert_optional(&mut object, "supportsAgent", model.supports_agent);
    insert_optional(&mut object, "degradationStatus", model.degradation_status);
    if let Some(tooltip) = &model.tooltip_data {
        object.insert("tooltipData".into(), tooltip_json(tooltip));
    }
    insert_optional(&mut object, "supportsThinking", model.supports_thinking);
    insert_optional(&mut object, "supportsImages", model.supports_images);
    insert_optional(&mut object, "supportsMaxMode", model.supports_max_mode);
    insert_optional(&mut object, "contextTokenLimit", model.context_token_limit);
    insert_optional(
        &mut object,
        "contextTokenLimitForMaxMode",
        model.context_token_limit_for_max_mode,
    );
    if let Some(value) = &model.client_display_name {
        object.insert("clientDisplayName".into(), value.clone().into());
    }
    if let Some(value) = &model.server_model_name {
        object.insert("serverModelName".into(), value.clone().into());
    }
    insert_optional(
        &mut object,
        "supportsNonMaxMode",
        model.supports_non_max_mode,
    );
    if let Some(tooltip) = &model.tooltip_data_for_max_mode {
        object.insert("tooltipDataForMaxMode".into(), tooltip_json(tooltip));
    }
    insert_optional(
        &mut object,
        "isRecommendedForBackgroundComposer",
        model.is_recommended_for_background_composer,
    );
    insert_optional(&mut object, "supportsPlanMode", model.supports_plan_mode);
    if let Some(value) = &model.inputbox_short_model_name {
        object.insert("inputboxShortModelName".into(), value.clone().into());
    }
    insert_optional(&mut object, "supportsSandboxing", model.supports_sandboxing);
    insert_optional(&mut object, "supportsCmdK", model.supports_cmd_k);
    insert_optional(
        &mut object,
        "supportsSmartModeClassifier",
        model.supports_smart_mode_classifier,
    );
    object.insert(
        "parameterDefinitions".into(),
        parameter_definitions_json(&model.parameter_definitions),
    );
    object.insert("variants".into(), variants_json(&model.variants));
    object.insert("legacySlugs".into(), string_array_json(&model.legacy_slugs));
    insert_optional(
        &mut object,
        "namedModelSectionIndex",
        model.named_model_section_index,
    );
    if let Some(value) = &model.vendor_name {
        object.insert("vendorName".into(), value.clone().into());
    }
    if let Some(vendor) = &model.vendor {
        object.insert(
            "vendor".into(),
            serde_json::json!({
                "id": vendor.id,
                "displayName": vendor.display_name,
            }),
        );
    }
    object.insert(
        "modelPickerBadges".into(),
        Value::Array(
            model
                .model_picker_badges
                .iter()
                .map(|badge| {
                    serde_json::json!({
                        "label": badge.label,
                        "variant": badge.variant,
                        "dismissOnSelection": badge.dismiss_on_selection,
                    })
                })
                .collect(),
        ),
    );
    Value::Object(object)
}

fn insert_optional<T: Into<Value>>(object: &mut Map<String, Value>, key: &str, value: Option<T>) {
    if let Some(value) = value {
        object.insert(key.into(), value.into());
    }
}

fn string_array_json(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::String).collect())
}

fn tooltip_json(tooltip: &TooltipData) -> Value {
    let mut object = Map::new();
    if let Some(value) = &tooltip.markdown_content {
        object.insert("markdownContent".into(), value.clone().into());
    }
    Value::Object(object)
}

fn parameter_definitions_json(definitions: &[ModelParameterDefinition]) -> Value {
    Value::Array(
        definitions
            .iter()
            .map(|definition| {
                let mut object = Map::new();
                object.insert("id".into(), definition.id.clone().into());
                object.insert("name".into(), definition.name.clone().into());
                if let Some(value) = &definition.markdown_tooltip {
                    object.insert("markdownTooltip".into(), value.clone().into());
                }
                if let Some(parameter_type) = &definition.parameter_type {
                    object.insert("parameterType".into(), parameter_type_json(parameter_type));
                }
                insert_optional(
                    &mut object,
                    "isCycleableByHotkey",
                    definition.is_cycleable_by_hotkey,
                );
                Value::Object(object)
            })
            .collect(),
    )
}

fn parameter_type_json(parameter_type: &ModelParameterType) -> Value {
    let mut object = Map::new();
    if let Some(enum_parameter) = &parameter_type.enum_parameter {
        object.insert(
            "enumParameter".into(),
            serde_json::json!({
                "values": enum_parameter
                    .values
                    .iter()
                    .map(|value| {
                        let mut item = Map::new();
                        item.insert("value".into(), value.value.clone().into());
                        if let Some(display_name) = &value.display_name {
                            item.insert("displayName".into(), display_name.clone().into());
                        }
                        Value::Object(item)
                    })
                    .collect::<Vec<_>>(),
            }),
        );
    }
    if let Some(boolean_parameter) = &parameter_type.boolean_parameter {
        object.insert(
            "booleanParameter".into(),
            serde_json::json!({
                "values": boolean_parameter
                    .values
                    .iter()
                    .map(|value| {
                        let mut item = Map::new();
                        item.insert("value".into(), value.value.clone().into());
                        if let Some(display_name) = &value.display_name {
                            item.insert("displayName".into(), display_name.clone().into());
                        }
                        if let Some(increases) = value.increases_model_cost {
                            item.insert("increasesModelCost".into(), increases.into());
                        }
                        Value::Object(item)
                    })
                    .collect::<Vec<_>>(),
            }),
        );
    }
    Value::Object(object)
}

fn variants_json(variants: &[ModelVariant]) -> Value {
    Value::Array(
        variants
            .iter()
            .map(|variant| {
                let mut object = Map::new();
                object.insert(
                    "parameterValues".into(),
                    Value::Array(
                        variant
                            .parameter_values
                            .iter()
                            .map(|value| {
                                serde_json::json!({
                                    "id": value.id,
                                    "value": value.value,
                                })
                            })
                            .collect(),
                    ),
                );
                object.insert("displayName".into(), variant.display_name.clone().into());
                object.insert("isMaxMode".into(), variant.is_max_mode.into());
                insert_optional(
                    &mut object,
                    "isDefaultMaxConfig",
                    variant.is_default_max_config,
                );
                insert_optional(
                    &mut object,
                    "isDefaultNonMaxConfig",
                    variant.is_default_non_max_config,
                );
                if let Some(tooltip) = &variant.tooltip_data {
                    object.insert("tooltipData".into(), tooltip_json(tooltip));
                }
                if let Some(value) = &variant.display_name_outside_picker {
                    object.insert("displayNameOutsidePicker".into(), value.clone().into());
                }
                if let Some(value) = &variant.variant_string_representation {
                    object.insert("variantStringRepresentation".into(), value.clone().into());
                }
                if let Some(value) = &variant.legacy_slug {
                    object.insert("legacySlug".into(), value.clone().into());
                }
                Value::Object(object)
            })
            .collect(),
    )
}

fn model_parameters(
    contexts: &[(String, String)],
    thinking: bool,
    normal_limit: Option<i32>,
) -> Vec<ModelParameterDefinition> {
    let mut parameters = vec![ModelParameterDefinition {
        id: "context".into(),
        name: "Context".into(),
        markdown_tooltip: Some("Context size used to trigger conversation compaction.".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: None,
            enum_parameter: Some(EnumParameter {
                values: contexts
                    .iter()
                    .map(|(value, display_name)| EnumParameterValue {
                        value: value.clone(),
                        display_name: Some(display_name.clone()),
                        increases_model_cost: Some(normal_limit.is_some_and(|limit| {
                            parse_token_count(value).is_some_and(|tokens| tokens > limit as u64)
                        })),
                        markdown_tooltip: None,
                    })
                    .collect(),
            }),
        }),
        is_cycleable_by_hotkey: Some(false),
    }];
    if thinking {
        parameters.push(ModelParameterDefinition {
            id: "reasoning".into(),
            name: "Effort".into(),
            markdown_tooltip: Some("Effort the model uses to generate its response.".into()),
            parameter_type: Some(ModelParameterType {
                boolean_parameter: None,
                enum_parameter: Some(EnumParameter {
                    values: EFFORTS
                        .into_iter()
                        .map(|(value, display_name)| EnumParameterValue {
                            value: value.into(),
                            display_name: Some(display_name.into()),
                            increases_model_cost: None,
                            markdown_tooltip: None,
                        })
                        .collect(),
                }),
            }),
            is_cycleable_by_hotkey: Some(true),
        });
    }
    parameters.push(ModelParameterDefinition {
        id: "fast".into(),
        name: "Fast".into(),
        markdown_tooltip: Some("Significantly faster but consumes more usage".into()),
        parameter_type: Some(ModelParameterType {
            boolean_parameter: Some(BooleanParameter {
                values: vec![
                    BooleanParameterValue {
                        value: "false".into(),
                        display_name: None,
                        increases_model_cost: None,
                    },
                    BooleanParameterValue {
                        value: "true".into(),
                        display_name: Some("Fast".into()),
                        increases_model_cost: Some(true),
                    },
                ],
            }),
            enum_parameter: None,
        }),
        is_cycleable_by_hotkey: Some(false),
    });
    parameters
}

fn model_variants(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    contexts: &[(String, String)],
    thinking: bool,
    default_context: &str,
    is_max_mode: bool,
) -> Vec<ModelVariant> {
    // 非思考模型没有 Effort 轴,变体网格只剩 Context × Fast。
    let efforts: &[Option<(&str, &str)>] = if thinking {
        &[
            Some(EFFORTS[0]),
            Some(EFFORTS[1]),
            Some(EFFORTS[2]),
            Some(EFFORTS[3]),
            Some(EFFORTS[4]),
        ]
    } else {
        &[None]
    };
    let mut variants = Vec::with_capacity(contexts.len() * efforts.len() * 2);
    for (context, context_name) in contexts {
        for effort in efforts {
            for fast in [false, true] {
                variants.push(model_variant(
                    name,
                    display_name,
                    tooltip,
                    context,
                    context_name,
                    default_context,
                    *effort,
                    fast,
                    is_max_mode,
                ));
            }
        }
    }
    variants
}

#[allow(clippy::too_many_arguments)]
fn model_variant(
    name: &str,
    display_name: &str,
    tooltip: &TooltipData,
    context: &str,
    context_name: &str,
    default_context: &str,
    effort: Option<(&str, &str)>,
    fast: bool,
    is_max_mode: bool,
) -> ModelVariant {
    let mut suffix = Vec::with_capacity(3);
    if context != DEFAULT_CONTEXT && !is_max_mode {
        suffix.push(context_name);
    }
    if let Some((_, effort_name)) = effort {
        suffix.push(effort_name);
    }
    if fast {
        suffix.push("Fast");
    }
    let suffix = suffix.join(" ");
    let display_name = if suffix.is_empty() {
        display_name.to_owned()
    } else {
        format!(
            "{display_name} <span style=\"color: var(--cursor-text-tertiary);\">{suffix}</span>"
        )
    };
    let is_default =
        context == default_context && !fast && effort.is_none_or(|(effort, _)| effort == "high");
    let mut parameter_values = vec![ModelParameterValue {
        id: "context".into(),
        value: context.into(),
    }];
    if let Some((effort, _)) = effort {
        parameter_values.push(ModelParameterValue {
            id: "reasoning".into(),
            value: effort.into(),
        });
    }
    parameter_values.push(ModelParameterValue {
        id: "fast".into(),
        value: fast.to_string(),
    });
    ModelVariant {
        parameter_values,
        display_name: display_name.clone(),
        is_max_mode,
        is_default_max_config: (is_max_mode && is_default).then_some(true),
        is_default_non_max_config: (!is_max_mode && is_default).then_some(true),
        tooltip_data: Some(tooltip.clone()),
        display_name_outside_picker: Some(display_name),
        variant_string_representation: Some(match effort {
            Some((effort, _)) => {
                format!("{name}[context={context},reasoning={effort},fast={fast}]")
            }
            None => format!("{name}[context={context},fast={fast}]"),
        }),
        legacy_slug: Some(format!(
            "{name}-{context}{}{}",
            effort
                .map(|(effort, _)| format!("-{effort}"))
                .unwrap_or_default(),
            if fast { "-fast" } else { "" }
        )),
    }
}

fn model_tooltip(model: &ModelConfig) -> TooltipData {
    TooltipData {
        markdown_content: Some(model.tooltip_data.clone()),
    }
}

fn available_plugin_model(model: &PluginModelDescriptor) -> AvailableModel {
    let tooltip = TooltipData {
        markdown_content: model.description.clone(),
    };
    // Effort 与上下文档位由宿主统一提供,与内置模型一致;插件不再声明这两项。
    let contexts = context_options(None);
    let variants = model_variants(
        &model.id,
        &model.display_name,
        &tooltip,
        &contexts,
        true,
        DEFAULT_CONTEXT,
        false,
    );
    let legacy_slugs = variants
        .iter()
        .filter_map(|variant| variant.legacy_slug.clone())
        .collect();
    AvailableModel {
        name: model.id.clone(),
        default_on: true,
        supports_agent: Some(true),
        degradation_status: Some(0),
        tooltip_data: Some(tooltip.clone()),
        supports_thinking: Some(true),
        supports_images: Some(model.images),
        supports_max_mode: Some(false),
        context_token_limit: None,
        context_token_limit_for_max_mode: None,
        client_display_name: Some(model.display_name.clone()),
        server_model_name: Some(model.id.clone()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(tooltip.clone()),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        inputbox_short_model_name: Some(model.display_name.clone()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        supports_smart_mode_classifier: Some(true),
        parameter_definitions: model_parameters(&contexts, true, None),
        variants,
        legacy_slugs,
        named_model_section_index: Some(1),
        vendor_name: Some(model.provider_type.clone()),
        vendor: Some(AvailableModelVendor {
            id: 6,
            display_name: model.provider_type.clone(),
        }),
        model_picker_badges: vec![ModelPickerBadge {
            label: model.plugin_name.clone(),
            variant: 1,
            dismiss_on_selection: false,
        }],
    }
}

/// The alias is published under its own name; the underlying target models
/// are already published separately and are not duplicated.
fn available_alias(alias: &crate::alias::AliasCatalogEntry) -> AvailableModel {
    let tooltip = TooltipData {
        markdown_content: Some(alias.description.clone()),
    };
    let contexts = context_options(None);
    let variants = model_variants(
        &alias.name,
        &alias.name,
        &tooltip,
        &contexts,
        true,
        DEFAULT_CONTEXT,
        false,
    );
    let legacy_slugs = variants
        .iter()
        .filter_map(|variant| variant.legacy_slug.clone())
        .collect();
    AvailableModel {
        name: alias.name.clone(),
        default_on: true,
        supports_agent: Some(true),
        degradation_status: Some(0),
        tooltip_data: Some(tooltip.clone()),
        supports_thinking: Some(true),
        supports_images: Some(true),
        supports_max_mode: Some(false),
        context_token_limit: None,
        context_token_limit_for_max_mode: None,
        client_display_name: Some(alias.name.clone()),
        server_model_name: Some(alias.name.clone()),
        supports_non_max_mode: Some(true),
        tooltip_data_for_max_mode: Some(tooltip),
        is_recommended_for_background_composer: Some(false),
        supports_plan_mode: Some(true),
        inputbox_short_model_name: Some(alias.name.clone()),
        supports_sandboxing: Some(true),
        supports_cmd_k: Some(false),
        parameter_definitions: model_parameters(&contexts, true, None),
        variants,
        legacy_slugs,
        named_model_section_index: Some(1),
        supports_smart_mode_classifier: Some(true),
        vendor_name: Some("Alias".into()),
        vendor: Some(AvailableModelVendor {
            id: 6,
            display_name: "Alias".into(),
        }),
        model_picker_badges: Vec::new(),
    }
}

fn usable_alias(alias: &crate::alias::AliasCatalogEntry) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: alias.name.clone(),
        display_model_id: alias.name.clone(),
        display_name: alias.name.clone(),
        display_name_short: alias.name.clone(),
        thinking_details: Some(agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

fn cli_local_model_credentials() -> agent::model_details::Credentials {
    agent::model_details::Credentials::ApiKeyCredentials(agent::ApiKeyCredentials {
        api_key: CLI_LOCAL_MODEL_API_KEY.into(),
        base_url: None,
    })
}

fn usable_plugin_model(model: &PluginModelDescriptor) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: model.id.clone(),
        display_model_id: model.id.clone(),
        display_name: model.display_name.clone(),
        display_name_short: model.display_name.clone(),
        thinking_details: Some(agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

fn usable_model(model: &ModelConfig) -> agent::ModelDetails {
    agent::ModelDetails {
        model_id: model.model_hash.clone(),
        display_model_id: model.model_hash.clone(),
        display_name: model.display_name.clone(),
        display_name_short: model.display_name.clone(),
        thinking_details: Some(agent::ThinkingDetails::default()),
        credentials: Some(cli_local_model_credentials()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ModelType, OPENAI_CHAT_ENDPOINT};

    fn model() -> ModelConfig {
        ModelConfig {
            model_hash: "local-model-hash".into(),
            sort_order: 0,
            display_name: "Local Model".into(),
            group_name: None,
            model_type: ModelType::OpenAi,
            base_url: "https://provider.example/v1/chat/completions".into(),
            use_full_url: true,
            api_key: "provider-secret".into(),
            tooltip_data: "Local Model".into(),
            model_id: "upstream-model".into(),
            reasoning_effort: None,
            openai_endpoint: OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: false,
            custom_headers: serde_json::json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn large_context_models_split_normal_and_max_variants() {
        let mut configured = model();
        configured.context_window_tokens = Some(1_000_000);
        let entry = available_model(&configured);
        assert_eq!(entry.context_token_limit, Some(200_000));
        assert_eq!(entry.context_token_limit_for_max_mode, Some(1_000_000));
        assert_eq!(entry.supports_max_mode, Some(true));
        let max_variants: Vec<_> = entry
            .variants
            .iter()
            .filter(|variant| variant.is_max_mode)
            .collect();
        assert!(!max_variants.is_empty());
        assert!(max_variants.iter().all(|variant| {
            variant
                .parameter_values
                .iter()
                .any(|parameter| parameter.id == "context" && parameter.value != "200k")
        }));
        assert!(max_variants
            .iter()
            .any(|variant| variant.is_default_max_config == Some(true)));
        assert!(
            entry
                .variants
                .iter()
                .any(|variant| !variant.is_max_mode
                    && variant.is_default_non_max_config == Some(true))
        );
    }

    #[test]
    fn cli_model_details_use_local_routing_credentials() {
        let details = usable_model(&model());
        assert_eq!(details.model_id, "local-model-hash");
        assert_eq!(details.display_name, "Local Model");
        let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
            details.credentials.expect("API credentials")
        else {
            panic!("expected API key credentials");
        };
        assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
        assert_eq!(credentials.base_url, None);
        assert_ne!(credentials.api_key, "provider-secret");
    }

    #[test]
    fn cli_plugin_model_details_use_local_routing_credentials() {
        let details = usable_plugin_model(&PluginModelDescriptor {
            id: "plugin:test/provider/model".into(),
            plugin_id: "plugin:test".into(),
            plugin_name: "Test Plugin".into(),
            provider_id: "provider".into(),
            model_id: "model".into(),
            display_name: "Plugin Model".into(),
            description: None,
            icon: String::new(),
            provider_type: "test".into(),
            max_output_tokens: None,
            images: false,
            enabled: true,
        });
        assert_eq!(details.model_id, "plugin:test/provider/model");
        let agent::model_details::Credentials::ApiKeyCredentials(credentials) =
            details.credentials.expect("API credentials")
        else {
            panic!("expected API key credentials");
        };
        assert_eq!(credentials.api_key, CLI_LOCAL_MODEL_API_KEY);
        assert_eq!(credentials.base_url, None);
    }

    #[test]
    fn cli_default_responses_use_the_local_model_hash() {
        let models = vec![model()];
        let details = default_model_details(&models, &[], None).expect("default model");
        assert_eq!(details.model_id, "local-model-hash");

        let response = default_model_response(&models, &[], None);
        assert_eq!(response.model, "local-model-hash");
        assert_eq!(response.thinking_model, "local-model-hash");

        let nudge = default_model_nudge_response(&models, &[]);
        assert_eq!(
            nudge.models_with_no_default_switch,
            vec!["local-model-hash"]
        );
    }

    #[test]
    fn allowed_intents_list_standard_intents_plus_every_candidate() {
        let intents = allowed_model_intents(&["local-model-hash".into()]);
        assert_eq!(intents.len(), 4);
        assert_eq!(&intents[..3], &["fast", "balanced", "reasoning"]);
        assert_eq!(intents[3], "local-model-hash");

        let intents = allowed_model_intents(&[
            "local-model-hash".into(),
            "plugin:test/provider/model".into(),
        ]);
        assert_eq!(intents.len(), 5);
        assert_eq!(intents[4], "plugin:test/provider/model");

        let intents = allowed_model_intents(&["local-model-hash".into(), "group-route".into()]);
        assert_eq!(intents[4], "group-route");
    }
}

#[cfg(test)]
mod catalog_cache_tests {
    use super::*;

    fn upstream_with_model(name: &str) -> Vec<u8> {
        let mut entry = vec![0x0a, name.len() as u8];
        entry.extend_from_slice(name.as_bytes());
        let mut body = vec![0x12, entry.len() as u8];
        body.extend_from_slice(&entry);
        body
    }

    #[test]
    fn top_level_models_reads_the_repeated_models_field() {
        assert_eq!(top_level_models(&upstream_with_model("o")), vec!["o"]);
        assert!(top_level_models(&[]).is_empty());
    }

    #[test]
    fn merge_response_appends_local_models_and_reports_upstream_models() {
        let upstream_body = upstream_with_model("o");
        let upstream = proxy::BufferedResponse {
            status: StatusCode::OK,
            headers: axum::http::HeaderMap::new(),
            body: Bytes::copy_from_slice(&upstream_body),
        };
        let local = {
            let mut body = vec![0x0a, 0x01, b'l'];
            body.extend_from_slice(&upstream_with_model("l"));
            body
        };
        let (_, body, has_upstream_models) = merge_response(upstream, local.clone()).unwrap();
        assert!(has_upstream_models);
        let mut expected = upstream_body;
        expected.extend_from_slice(&local);
        assert_eq!(body.as_ref(), expected.as_slice());
    }

    #[test]
    fn aliases_are_published_under_their_own_name() {
        let alias = crate::alias::AliasCatalogEntry {
            name: "route".into(),
            description: "Ordered targets".into(),
            available: true,
        };
        let available = available_alias(&alias);
        assert_eq!(available.name, "route");
        assert_eq!(available.client_display_name.as_deref(), Some("route"));
        assert_eq!(available.server_model_name.as_deref(), Some("route"));
        assert_eq!(
            available
                .tooltip_data
                .and_then(|tooltip| tooltip.markdown_content)
                .as_deref(),
            Some("Ordered targets")
        );
        let usable = usable_alias(&alias);
        assert_eq!(usable.model_id, "route");
        assert_eq!(usable.display_name, "route");
    }

    fn varint(mut value: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                bytes.push(byte);
                break;
            }
            bytes.push(byte | 0x80);
        }
        bytes
    }

    fn length_delimited(field: u64, value: &[u8]) -> Vec<u8> {
        let mut bytes = varint((field << 3) | 2);
        bytes.extend_from_slice(&varint(value.len() as u64));
        bytes.extend_from_slice(value);
        bytes
    }

    #[test]
    fn fallback_replaces_stale_local_entries_with_fresh_models() {
        let local_model = length_delimited(1, b"local-model-hash");
        let official_model = length_delimited(1, b"official-model");
        let mut payload = length_delimited(1, b"default");
        payload.extend_from_slice(&length_delimited(2, &local_model));
        payload.extend_from_slice(&length_delimited(2, &official_model));
        let mut cached = vec![0u8];
        cached.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        cached.extend_from_slice(&payload);

        let names = std::collections::HashSet::from(["local-model-hash".to_string()]);
        let out = Bytes::from(
            fallback_catalog_body(Some(Bytes::from(cached)), b"FRESH", &names).unwrap(),
        );
        let (framed, body) = unary_payload(&out).unwrap();
        assert!(framed);
        let body = String::from_utf8_lossy(&body);
        assert!(body.ends_with("FRESH"));
        assert!(!body.contains("local-model-hash"));
        assert!(body.contains("official-model"));
    }

    #[test]
    fn fallback_without_a_cached_catalog_serves_byok_models_only() {
        let local_model = length_delimited(1, b"local-model-hash");
        let mut local = length_delimited(1, b"local-model-hash");
        local.extend_from_slice(&length_delimited(2, &local_model));

        let out = fallback_catalog_body(None, &local, &std::collections::HashSet::new()).unwrap();

        assert_eq!(out, local);
        assert_eq!(top_level_models(&out), vec!["local-model-hash"]);
    }

    #[test]
    fn persisted_catalog_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join(CATALOG_CACHE_DIR)
            .join(CATALOG_CACHE_FILE);
        let body = Bytes::from_static(b"official+local");
        write_catalog(&path, &body).unwrap();
        assert_eq!(read_catalog(&path).unwrap(), Some(body));
    }

    #[test]
    fn catalog_temporary_paths_are_unique() {
        let path = Path::new("/tmp/catalog.pb");
        let first = temporary_catalog_path(path);
        let second = temporary_catalog_path(path);
        assert_ne!(first, second);
        assert!(first
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(&std::process::id().to_string())));
    }

    #[test]
    fn missing_or_empty_persisted_catalog_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            read_catalog(&directory.path().join("missing.pb")).unwrap(),
            None
        );
        let empty = directory.path().join("empty.pb");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(read_catalog(&empty).unwrap(), None);
    }

    #[test]
    fn configured_custom_context_is_first_and_the_default_variant() {
        let contexts = context_options(Some(272_000));
        assert_eq!(contexts.first().unwrap(), &("272000".into(), "272K".into()));
        assert!(!contexts.iter().any(|(_, name)| name.contains("Custom")));

        let tooltip = TooltipData {
            markdown_content: None,
        };
        let variants = model_variants("hash", "Model", &tooltip, &contexts, true, "272000", false);
        let default = variants
            .iter()
            .find(|variant| variant.is_default_non_max_config.is_some())
            .unwrap();
        assert_eq!(
            default.variant_string_representation.as_deref(),
            Some("hash[context=272000,reasoning=high,fast=false]")
        );
    }

    #[test]
    fn configured_known_context_is_not_duplicated() {
        let contexts = context_options(Some(356_000));
        assert_eq!(contexts.len(), CONTEXTS.len());
        assert_eq!(contexts.first().unwrap(), &("356k".into(), "356K".into()));
    }
}
