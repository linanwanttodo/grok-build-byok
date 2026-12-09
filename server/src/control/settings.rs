//! Implements settings management endpoints.
use crate::Result;
use axum::{
    extract::State,
    http::{header, HeaderMap},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::store::{
    AppApiSettings, AutoReviewSettings, CommitPromptLocale, CommitSettings, CompactionSettings,
    DesktopSettings, ExternalApiSettings, PortSettings, ProxySettings, ProxySettingsInput,
    ReviewBilling, ReviewSettings, StatisticsStorage, StatisticsStorageScope, TabSettings,
    TokenPricingSettings,
};

use super::{ControlService, ObservabilitySettings};

pub async fn get(State(service): State<ControlService>) -> Result<Json<ObservabilitySettings>> {
    Ok(Json(service.observability().await?))
}

pub async fn update(
    State(service): State<ControlService>,
    Json(settings): Json<ObservabilitySettings>,
) -> Result<Json<ObservabilitySettings>> {
    Ok(Json(service.set_observability(settings).await?))
}

pub async fn get_ports(State(service): State<ControlService>) -> Result<Json<PortSettings>> {
    Ok(Json(service.ports().await?))
}

pub async fn update_ports(
    State(service): State<ControlService>,
    Json(settings): Json<PortSettings>,
) -> Result<Json<PortSettings>> {
    Ok(Json(service.set_ports(settings).await?))
}

pub async fn get_external_api(
    State(service): State<ControlService>,
) -> Result<Json<ExternalApiSettings>> {
    Ok(Json(service.external_api_settings().await?))
}

pub async fn update_external_api(
    State(service): State<ControlService>,
    Json(settings): Json<ExternalApiSettings>,
) -> Result<Json<ExternalApiSettings>> {
    Ok(Json(service.set_external_api_settings(settings).await?))
}

pub async fn get_app_api(State(service): State<ControlService>) -> Result<Json<AppApiSettings>> {
    Ok(Json(service.app_api_settings().await?))
}

pub async fn update_app_api(
    State(service): State<ControlService>,
    Json(settings): Json<AppApiSettings>,
) -> Result<Json<AppApiSettings>> {
    Ok(Json(service.set_app_api_settings(settings).await?))
}

pub async fn get_storage(State(service): State<ControlService>) -> Result<Json<StatisticsStorage>> {
    Ok(Json(service.statistics_storage().await?))
}

pub async fn clear_storage(
    State(service): State<ControlService>,
    input: Option<Json<ClearStorageInput>>,
) -> Result<Json<StatisticsStorage>> {
    let scope = input.map(|Json(input)| input.scope).unwrap_or_default();
    let storage = match scope {
        StatisticsStorageScope::Details => service.clear_statistics_storage().await?,
        StatisticsStorageScope::All => service.clear_all_statistics_storage().await?,
    };
    Ok(Json(storage))
}

#[derive(Deserialize)]
pub struct ClearStorageInput {
    #[serde(default)]
    pub scope: StatisticsStorageScope,
}

pub async fn get_proxy(State(service): State<ControlService>) -> Result<Json<ProxySettings>> {
    Ok(Json(service.proxy_settings().await?))
}

pub async fn update_proxy(
    State(service): State<ControlService>,
    Json(settings): Json<ProxySettingsInput>,
) -> Result<Json<ProxySettings>> {
    Ok(Json(service.set_proxy_settings(settings).await?))
}

pub async fn get_tab(State(service): State<ControlService>) -> Result<Json<TabSettings>> {
    Ok(Json(service.tab_settings().await?))
}

pub async fn update_tab(
    State(service): State<ControlService>,
    Json(settings): Json<TabSettings>,
) -> Result<Json<TabSettings>> {
    Ok(Json(service.set_tab_settings(settings).await?))
}

pub async fn get_desktop(State(service): State<ControlService>) -> Result<Json<DesktopSettings>> {
    Ok(Json(service.desktop_settings().await?))
}

pub async fn update_desktop(
    State(service): State<ControlService>,
    Json(settings): Json<DesktopSettings>,
) -> Result<Json<DesktopSettings>> {
    service.set_desktop_settings(settings).await?;
    let saved = service.desktop_settings().await?;
    if let Err(error) = crate::local_app::glass_language::apply(&saved.glass_language) {
        tracing::warn!(%error, "failed to write the Glass interface language");
    }
    Ok(Json(saved))
}

/// Settings view for commit message generation. Empty `model_id` means 直连
/// (forward the original Cursor RPC). A non-empty value is a configured
/// built-in or plugin model identifier. Empty `prompt` means "use the built-in default".
#[derive(Serialize)]
pub struct CommitSettingsView {
    pub model_id: String,
    pub prompt: String,
    pub prompt_locale: CommitPromptLocale,
    pub default_prompt: &'static str,
}

impl CommitSettingsView {
    fn new(settings: CommitSettings, default_locale: CommitPromptLocale) -> Self {
        Self {
            model_id: settings.model_id,
            prompt: settings.prompt,
            prompt_locale: settings.prompt_locale,
            default_prompt: default_locale.default_prompt(),
        }
    }
}

pub async fn get_commit(
    State(service): State<ControlService>,
    headers: HeaderMap,
) -> Result<Json<CommitSettingsView>> {
    let settings = service.commit_settings().await?;
    Ok(Json(CommitSettingsView::new(
        settings,
        requested_commit_locale(&headers),
    )))
}

pub async fn update_commit(
    State(service): State<ControlService>,
    Json(settings): Json<CommitSettings>,
) -> Result<Json<CommitSettingsView>> {
    let saved = service.set_commit_settings(settings).await?;
    let default_locale = saved.prompt_locale;
    Ok(Json(CommitSettingsView::new(saved, default_locale)))
}

pub async fn get_pricing_settings(
    State(service): State<ControlService>,
) -> Result<Json<TokenPricingSettings>> {
    Ok(Json(service.pricing_settings().await?))
}

pub async fn update_pricing_settings(
    State(service): State<ControlService>,
    Json(settings): Json<TokenPricingSettings>,
) -> Result<Json<TokenPricingSettings>> {
    Ok(Json(service.set_pricing_settings(settings).await?))
}

fn requested_commit_locale(headers: &HeaderMap) -> CommitPromptLocale {
    headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok())
        .map(CommitPromptLocale::from_interface_language)
        .unwrap_or(CommitPromptLocale::EnUs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_default_prompt_locale_comes_from_interface_language() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, "zh-CN".parse().unwrap());
        assert_eq!(requested_commit_locale(&headers), CommitPromptLocale::ZhCn);

        headers.insert(header::ACCEPT_LANGUAGE, "en-US".parse().unwrap());
        assert_eq!(requested_commit_locale(&headers), CommitPromptLocale::EnUs);

        headers.insert(header::ACCEPT_LANGUAGE, "pt-BR".parse().unwrap());
        assert_eq!(requested_commit_locale(&headers), CommitPromptLocale::EnUs);
    }
}

pub async fn get_compaction(
    State(service): State<ControlService>,
) -> Result<Json<CompactionSettings>> {
    Ok(Json(service.compaction_settings().await?))
}

pub async fn update_compaction(
    State(service): State<ControlService>,
    Json(settings): Json<CompactionSettings>,
) -> Result<Json<CompactionSettings>> {
    Ok(Json(service.set_compaction_settings(settings).await?))
}

/// Settings view for Agent Review (BugBot). `billing = "byok"` generates
/// locally through `model_id`; `billing = "native"` forwards to Cursor for
/// native Bugbot billing. `model_configured` reports whether the selected
/// model still exists.
#[derive(Serialize)]
pub struct ReviewSettingsView {
    pub billing: ReviewBilling,
    pub model_id: String,
    pub model_configured: bool,
}

pub async fn get_review(State(service): State<ControlService>) -> Result<Json<ReviewSettingsView>> {
    let settings = service.review_settings().await?;
    let model_configured = settings.model_id.trim().is_empty()
        || service.review_model_configured(&settings.model_id).await?;
    Ok(Json(ReviewSettingsView {
        billing: settings.billing,
        model_id: settings.model_id,
        model_configured,
    }))
}

pub async fn update_review(
    State(service): State<ControlService>,
    Json(settings): Json<ReviewSettings>,
) -> Result<Json<ReviewSettingsView>> {
    let saved = service.set_review_settings(settings).await?;
    let model_configured = saved.model_id.trim().is_empty()
        || service.review_model_configured(&saved.model_id).await?;
    Ok(Json(ReviewSettingsView {
        billing: saved.billing,
        model_id: saved.model_id,
        model_configured,
    }))
}

/// Settings view for Auto-review of Shell, WebFetch and MCP calls.
/// `model_configured` reports whether the selected reviewer model still exists.
#[derive(Serialize)]
pub struct AutoReviewSettingsView {
    pub enabled: bool,
    pub review_shell: bool,
    pub review_web: bool,
    pub review_mcp: bool,
    pub model_id: String,
    pub model_configured: bool,
}

impl AutoReviewSettingsView {
    fn new(settings: AutoReviewSettings, model_configured: bool) -> Self {
        Self {
            enabled: settings.enabled,
            review_shell: settings.review_shell,
            review_web: settings.review_web,
            review_mcp: settings.review_mcp,
            model_id: settings.model_id,
            model_configured,
        }
    }
}

pub async fn get_auto_review(
    State(service): State<ControlService>,
) -> Result<Json<AutoReviewSettingsView>> {
    let settings = service.auto_review_settings().await?;
    let model_configured = settings.review_model_id().is_none()
        || service
            .review_model_configured(settings.review_model_id().unwrap_or_default())
            .await?;
    Ok(Json(AutoReviewSettingsView::new(
        settings,
        model_configured,
    )))
}

pub async fn update_auto_review(
    State(service): State<ControlService>,
    Json(settings): Json<AutoReviewSettings>,
) -> Result<Json<AutoReviewSettingsView>> {
    let saved = service.set_auto_review_settings(settings).await?;
    let model_configured = saved.review_model_id().is_none()
        || service
            .review_model_configured(saved.review_model_id().unwrap_or_default())
            .await?;
    Ok(Json(AutoReviewSettingsView::new(saved, model_configured)))
}
