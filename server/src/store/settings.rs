//! Persists application settings.
use serde::{Deserialize, Deserializer, Serialize};

use crate::Result;

use super::{now_ms, Store};

const PORT_SETTINGS_KEY: &str = "network_ports";
const PROXY_SETTINGS_KEY: &str = "outbound_proxy";
const TAB_SETTINGS_KEY: &str = "cursor_tab";
const DESKTOP_SETTINGS_KEY: &str = "desktop_lifecycle";
const COMMIT_SETTINGS_KEY: &str = "commit_settings";
const REVIEW_SETTINGS_KEY: &str = "review_settings";
const AUTO_REVIEW_SETTINGS_KEY: &str = "auto_review_settings";
const CURSOR_TAKEOVER_ENABLED_KEY: &str = "cursor_takeover_enabled";
const PRICING_SETTINGS_KEY: &str = "token_pricing";
const EXTERNAL_API_SETTINGS_KEY: &str = "external_api";
const APP_API_SETTINGS_KEY: &str = "app_api";
const COMPACTION_SETTINGS_KEY: &str = "conversation_compaction";
pub(crate) const DEFAULT_MODEL_KEY: &str = "default_model";
const CURSOR_VERSION_KEY: &str = "cursor_version";
const REDACT_ENABLED_KEY: &str = "redact_enabled";
const STATSIG_CACHE_KEY: &str = "statsig_cache";
const AUTO_ROUTING_KEY: &str = "auto_routing";
const LOCAL_CURSOR_ACCOUNT_KEY: &str = "local_cursor_account";

/// Embedded default system prompts for commit message generation.
pub const DEFAULT_COMMIT_PROMPT_ZH_CN: &str = include_str!("../../prompt/cursor/commit/zh-CN.md");
pub const DEFAULT_COMMIT_PROMPT_EN_US: &str = include_str!("../../prompt/cursor/commit/en-US.md");

pub const MIN_COMPACTION_PERCENT: u8 = 50;
pub const MAX_COMPACTION_PERCENT: u8 = 99;
pub const DEFAULT_COMPACTION_PERCENT: u8 = 90;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct PortSettings {
    pub proxy_port: u16,
    pub service_port: u16,
}

/// Identity the local gateway presents as Cursor's signed-in account.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct LocalCursorAccount {
    pub display_name: String,
    pub email: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

impl Default for LocalCursorAccount {
    fn default() -> Self {
        Self {
            display_name: "Cursor Local".into(),
            email: "cursor@ai.com".into(),
            avatar_url: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ExternalApiSettings {
    pub enabled: bool,
    pub api_key: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppApiAuthMethod {
    #[default]
    Bearer,
    ApiKey,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct AppApiSettings {
    pub enabled: bool,
    #[serde(default)]
    pub auth_required: bool,
    #[serde(default)]
    pub auth_method: AppApiAuthMethod,
    #[serde(default)]
    pub api_key: String,
}

impl Default for AppApiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auth_required: false,
            auth_method: AppApiAuthMethod::Bearer,
            api_key: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct TokenPricingSettings {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: f64,
    pub cache_write_per_million: f64,
}

impl Default for TokenPricingSettings {
    fn default() -> Self {
        Self {
            input_per_million: 5.0,
            output_per_million: 25.0,
            cache_read_per_million: 0.5,
            cache_write_per_million: 6.25,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Default,
    Custom,
}

impl ProxyMode {
    pub fn is_custom(self) -> bool {
        self == Self::Custom
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TabMode {
    #[default]
    Direct,
    Fim,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TabSettings {
    pub mode: TabMode,
    pub fim_base_url: String,
    pub fim_api_key: String,
    pub fim_model: String,
    pub fim_max_tokens: u32,
    pub fim_temperature: f32,
}

impl Default for TabSettings {
    fn default() -> Self {
        Self {
            mode: TabMode::Direct,
            fim_base_url: "https://api.deepseek.com/beta".into(),
            fim_api_key: String::new(),
            fim_model: "deepseek-flash".into(),
            fim_max_tokens: 128,
            fim_temperature: 0.2,
        }
    }
}

/// 更新下载镜像。序列化值与前端下拉框的取值保持一致。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub enum UpdateMirror {
    #[serde(rename = "ghproxy")]
    Ghproxy,
    #[serde(rename = "gh-proxy.com")]
    GhProxyCom,
    #[default]
    #[serde(rename = "github", other)]
    Github,
}

impl UpdateMirror {
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Github => "",
            Self::Ghproxy => "https://ghproxy.net/",
            Self::GhProxyCom => "https://gh-proxy.com/",
        }
    }

    /// 无法识别的取值回退到 GitHub 直连。
    pub fn parse(raw: &str) -> Self {
        match raw {
            "ghproxy" => Self::Ghproxy,
            "gh-proxy.com" => Self::GhProxyCom,
            _ => Self::Github,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct DesktopSettings {
    #[serde(default)]
    pub silent_start: bool,
    #[serde(default = "default_true")]
    pub show_dock_icon: bool,
    #[serde(default)]
    pub update_mirror: UpdateMirror,
    #[serde(default)]
    pub updates_paused: bool,
    /// Destroy the webview on window close so the renderer processes exit.
    #[serde(default)]
    pub lightweight_close: bool,
    /// Glass (Molten) interface language: `system` follows the OS locale.
    #[serde(default = "default_glass_language")]
    pub glass_language: String,
}

fn default_glass_language() -> String {
    "system".into()
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            silent_start: false,
            show_dock_icon: true,
            update_mirror: UpdateMirror::Github,
            updates_paused: false,
            lightweight_close: false,
            glass_language: default_glass_language(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// 上下文压缩阈值。历史行里的 `reserve_tokens` 字段被忽略并回退到默认值。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct CompactionSettings {
    #[serde(default = "default_compaction_percent")]
    pub compact_at_percent: u8,
}

fn default_compaction_percent() -> u8 {
    DEFAULT_COMPACTION_PERCENT
}

/// Cursor Auto 入口的路由开关。开启后 Auto 解析为已配置的默认模型;
/// 关闭时保持服务器默认行为。
///
/// `mode` 控制 Auto 如何选择模型:
/// - `default`: Auto 固定解析为默认模型。
/// - `smart`: 服务端按请求复杂度在 `model_tiers` 标注的模型间选择。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoRoutingMode {
    #[default]
    Default,
    Smart,
}

/// 智能路由时模型参与的复杂度档位。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Fast,
    #[default]
    Balanced,
    Reasoning,
}

/// 单个模型在智能路由中的档位标注。
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ModelTierTag {
    pub model_id: String,
    pub tier: ModelTier,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct AutoRoutingSettings {
    #[serde(default)]
    pub auto_uses_custom: bool,
    #[serde(default)]
    pub mode: AutoRoutingMode,
    #[serde(default)]
    pub model_tiers: Vec<ModelTierTag>,
}

impl Default for AutoRoutingSettings {
    fn default() -> Self {
        Self {
            auto_uses_custom: false,
            mode: AutoRoutingMode::Default,
            model_tiers: Vec::new(),
        }
    }
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            compact_at_percent: DEFAULT_COMPACTION_PERCENT,
        }
    }
}

impl CompactionSettings {
    fn validate(self) -> Result<Self> {
        if !(MIN_COMPACTION_PERCENT..=MAX_COMPACTION_PERCENT).contains(&self.compact_at_percent) {
            return Err(crate::Error::Config(format!(
                "compaction percent must be between {MIN_COMPACTION_PERCENT} and {MAX_COMPACTION_PERCENT}"
            )));
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum CommitPromptLocale {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl CommitPromptLocale {
    pub fn from_interface_language(value: &str) -> Self {
        if value.eq_ignore_ascii_case("zh-CN") {
            Self::ZhCn
        } else {
            Self::EnUs
        }
    }

    pub fn default_prompt(self) -> &'static str {
        match self {
            Self::ZhCn => DEFAULT_COMMIT_PROMPT_ZH_CN.trim(),
            Self::EnUs => DEFAULT_COMMIT_PROMPT_EN_US.trim(),
        }
    }
}

impl<'de> Deserialize<'de> for CommitPromptLocale {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_interface_language(&value))
    }
}

/// User preferences for Git commit message generation.
///
/// Empty `model_id` means 直连: forward the original Cursor RPC unchanged.
/// A non-empty value is the stable identifier of a configured built-in or
/// plugin model, and the request is generated locally through that model.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct CommitSettings {
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub prompt_locale: CommitPromptLocale,
}

impl CommitSettings {
    pub fn is_direct(&self) -> bool {
        self.model_id.trim().is_empty()
    }

    pub fn effective_prompt(&self) -> &str {
        let trimmed = self.prompt.trim();
        if trimmed.is_empty() {
            self.prompt_locale.default_prompt()
        } else {
            trimmed
        }
    }
}

/// User preferences for Agent Review (BugBot) generation.
///
/// `billing` selects where review requests run: `Byok` generates locally
/// through the configured model, `Native` forwards the RPC to Cursor (native
/// Bugbot billing). A dangling `model_id` is intentionally kept instead of
/// cleared: deleting the selected model must make the next review fail
/// visibly rather than silently billing another configured model.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ReviewSettings {
    #[serde(default)]
    pub billing: ReviewBilling,
    #[serde(default)]
    pub model_id: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewBilling {
    #[default]
    Byok,
    Native,
}

impl ReviewSettings {
    pub fn is_native(&self) -> bool {
        self.billing == ReviewBilling::Native
    }

    pub fn is_byok(&self) -> bool {
        self.billing == ReviewBilling::Byok
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct ProxySettingsInput {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: Option<String>,
}

/// User preferences for Auto-review of Shell, WebFetch and MCP calls.
///
/// `enabled` is the master switch. Each category flag selects which call
/// kinds are reviewed. Empty `model_id` reviews with the Run's own model;
/// a non-empty value names a configured model to review with instead.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct AutoReviewSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub review_shell: bool,
    #[serde(default = "default_true")]
    pub review_web: bool,
    #[serde(default = "default_true")]
    pub review_mcp: bool,
    #[serde(default)]
    pub model_id: String,
}

impl AutoReviewSettings {
    pub fn review_model_id(&self) -> Option<&str> {
        let model_id = self.model_id.trim();
        (!model_id.is_empty()).then_some(model_id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub has_password: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct ProxySettingsSecret {
    pub mode: ProxyMode,
    pub address: String,
    pub auth_enabled: bool,
    pub username: String,
    pub password: String,
}

/// Reads the persisted outbound proxy row, falling back to "no proxy" when it
/// no longer parses.
///
/// `mode` is a closed enum whose stored wire value has already changed once, so
/// a row written by an older build can be unreadable by this one. Propagating
/// that error would be unrecoverable rather than merely noisy: every outbound
/// client is built from this value, and `set_proxy_settings` reads the row
/// before it writes, so the settings page could neither load nor replace the
/// row that broke it.
fn read_proxy_settings(value: &str) -> ProxySettingsSecret {
    serde_json::from_str(value).unwrap_or_else(|error| {
        tracing::warn!(%error, "ignoring unreadable outbound proxy settings");
        ProxySettingsSecret::default()
    })
}

impl Store {
    pub async fn local_cursor_account(&self) -> Result<LocalCursorAccount> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(LOCAL_CURSOR_ACCOUNT_KEY)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default())
    }

    pub async fn set_local_cursor_account(&self, account: &LocalCursorAccount) -> Result<()> {
        let value_json = serde_json::to_string(account)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(LOCAL_CURSOR_ACCOUNT_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn default_model_id(&self) -> Result<Option<String>> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(DEFAULT_MODEL_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str::<Option<String>>(&value).map_err(Into::into))
            .unwrap_or(Ok(None))
    }

    pub async fn set_default_model_id(&self, model_id: Option<&str>) -> Result<()> {
        let model_id = model_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let value_json = serde_json::to_string(&model_id)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(DEFAULT_MODEL_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 是否对发往模型厂商的请求做脱敏；默认开启。
    pub async fn redact_enabled(&self) -> Result<bool> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(REDACT_ENABLED_KEY)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value
            .and_then(|value| serde_json::from_str::<bool>(&value).ok())
            .unwrap_or(true))
    }

    pub async fn set_redact_enabled(&self, enabled: bool) -> Result<()> {
        let value_json = serde_json::to_string(&enabled)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(REDACT_ENABLED_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 最近一次成功从 Cursor 拉到的 Statsig 配置；本地兜底时以它为基线，
    /// 这样 Cursor 后续新增的门控不需要改代码就能生效。
    pub async fn statsig_cache(&self) -> Result<Option<String>> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(STATSIG_CACHE_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str::<Option<String>>(&value).map_err(Into::into))
            .unwrap_or(Ok(None))
    }

    pub async fn set_statsig_cache(&self, config: &str) -> Result<()> {
        let value_json = serde_json::to_string(&config)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(STATSIG_CACHE_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Last Cursor version observed while takeover was active. A change means
    /// Cursor's updater relaunched it without `--test-backend-url`.
    pub(crate) async fn set_cursor_version(&self, version: &str) -> Result<()> {
        let value_json = serde_json::to_string(version)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?)
             ON CONFLICT(setting_key) DO UPDATE SET
             value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(CURSOR_VERSION_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn auto_routing_settings(&self) -> Result<AutoRoutingSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(AUTO_ROUTING_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(AutoRoutingSettings::default()))
    }

    pub async fn set_auto_routing_settings(
        &self,
        settings: AutoRoutingSettings,
    ) -> Result<AutoRoutingSettings> {
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(AUTO_ROUTING_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(settings)
    }

    pub async fn external_api_settings(&self) -> Result<ExternalApiSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(EXTERNAL_API_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(ExternalApiSettings::default()))
    }

    pub async fn set_external_api_settings(
        &self,
        mut settings: ExternalApiSettings,
    ) -> Result<ExternalApiSettings> {
        settings.api_key = settings.api_key.trim().to_owned();
        if settings.enabled && settings.api_key.is_empty() {
            return Err(crate::Error::Config(
                "external API key is required when enabled".into(),
            ));
        }
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(EXTERNAL_API_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(settings)
    }

    pub async fn app_api_settings(&self) -> Result<AppApiSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(APP_API_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(AppApiSettings::default()))
    }

    pub async fn set_app_api_settings(
        &self,
        mut settings: AppApiSettings,
    ) -> Result<AppApiSettings> {
        settings.api_key = settings.api_key.trim().to_owned();
        if settings.enabled && settings.auth_required && settings.api_key.is_empty() {
            return Err(crate::Error::Config(
                "application API key is required when authorization is enabled".into(),
            ));
        }
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(APP_API_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(settings)
    }

    pub(crate) async fn cursor_takeover_enabled(&self) -> Result<bool> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(CURSOR_TAKEOVER_ENABLED_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or(Ok(true))
    }

    pub(crate) async fn set_cursor_takeover_enabled(&self, enabled: bool) -> Result<()> {
        let value_json = serde_json::to_string(&enabled)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(CURSOR_TAKEOVER_ENABLED_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn proxy_settings_secret(&self) -> Result<ProxySettingsSecret> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(PROXY_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value
            .as_deref()
            .map_or_else(ProxySettingsSecret::default, read_proxy_settings))
    }

    pub async fn proxy_settings(&self) -> Result<ProxySettings> {
        let settings = self.proxy_settings_secret().await?;
        Ok(ProxySettings {
            mode: settings.mode,
            address: settings.address,
            auth_enabled: settings.auth_enabled,
            username: settings.username,
            has_password: !settings.password.is_empty(),
        })
    }

    pub async fn set_proxy_settings(&self, input: ProxySettingsInput) -> Result<ProxySettings> {
        let existing = self.proxy_settings_secret().await?;
        let address = input.address.trim().to_owned();
        if input.mode.is_custom() {
            let parsed = url::Url::parse(&address)
                .map_err(|error| crate::Error::Config(format!("invalid proxy address: {error}")))?;
            if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
                return Err(crate::Error::Config(
                    "proxy address must use http, https, socks5, or socks5h".into(),
                ));
            }
            reqwest::Proxy::all(&address)?;
        }
        let password = if input.auth_enabled {
            input
                .password
                .filter(|password| !password.is_empty())
                .unwrap_or(existing.password)
        } else {
            String::new()
        };
        let settings = ProxySettingsSecret {
            mode: input.mode,
            address,
            auth_enabled: input.auth_enabled,
            username: input.username.trim().to_owned(),
            password,
        };
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(PROXY_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        self.proxy_settings().await
    }

    pub async fn tab_settings(&self) -> Result<TabSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(TAB_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        Ok(value
            .map(|value| {
                serde_json::from_str(&value).unwrap_or_else(|error| {
                    tracing::warn!(%error, "stored TAB settings are obsolete; using defaults");
                    TabSettings::default()
                })
            })
            .unwrap_or_default())
    }

    pub async fn set_tab_settings(&self, mut settings: TabSettings) -> Result<TabSettings> {
        settings.fim_base_url = settings
            .fim_base_url
            .trim()
            .trim_end_matches('/')
            .to_owned();
        settings.fim_model = settings.fim_model.trim().to_owned();
        settings.fim_api_key = settings.fim_api_key.trim().to_owned();
        if settings.mode == TabMode::Fim {
            let parsed = url::Url::parse(&settings.fim_base_url).map_err(|error| {
                crate::Error::Config(format!("invalid FIM service address: {error}"))
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(crate::Error::Config(
                    "FIM service address must use http or https".into(),
                ));
            }
            if parsed.host_str().is_none()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err(crate::Error::Config(
                    "FIM service address must be a base URL without a query or fragment".into(),
                ));
            }
            if settings.fim_model.is_empty() {
                return Err(crate::Error::Config("FIM model is required".into()));
            }
            settings.fim_max_tokens = settings.fim_max_tokens.clamp(1, 2_048);
            if !settings.fim_temperature.is_finite() {
                return Err(crate::Error::Config(
                    "FIM temperature must be a finite number".into(),
                ));
            }
            settings.fim_temperature = settings.fim_temperature.clamp(0.0, 2.0);
        }
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(TAB_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(settings)
    }

    pub async fn port_settings(&self) -> Result<PortSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(PORT_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(PortSettings::default()))
    }

    pub async fn set_port_settings(&self, settings: PortSettings) -> Result<()> {
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(PORT_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_service_port(&self, port: u16) -> Result<()> {
        let mut settings = self.port_settings().await?;
        settings.service_port = port;
        self.set_port_settings(settings).await
    }

    pub async fn set_proxy_port(&self, port: u16) -> Result<()> {
        let mut settings = self.port_settings().await?;
        settings.proxy_port = port;
        self.set_port_settings(settings).await
    }

    pub async fn desktop_settings(&self) -> Result<DesktopSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(DESKTOP_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(DesktopSettings::default()))
    }

    pub async fn set_desktop_settings(&self, settings: DesktopSettings) -> Result<()> {
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(DESKTOP_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn commit_settings(&self) -> Result<CommitSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(COMMIT_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(CommitSettings::default()))
    }

    pub async fn set_commit_settings(&self, settings: CommitSettings) -> Result<CommitSettings> {
        let settings = CommitSettings {
            model_id: settings.model_id.trim().to_owned(),
            prompt: settings.prompt.trim().to_owned(),
            prompt_locale: settings.prompt_locale,
        };
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(COMMIT_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(settings)
    }

    pub async fn review_settings(&self) -> Result<ReviewSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(REVIEW_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(ReviewSettings::default()))
    }

    pub async fn set_review_settings(&self, settings: ReviewSettings) -> Result<ReviewSettings> {
        let settings = ReviewSettings {
            billing: settings.billing,
            model_id: settings.model_id.trim().to_owned(),
        };
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(REVIEW_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(settings)
    }

    pub async fn auto_review_settings(&self) -> Result<AutoReviewSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(AUTO_REVIEW_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(AutoReviewSettings::default()))
    }

    pub async fn set_auto_review_settings(
        &self,
        settings: AutoReviewSettings,
    ) -> Result<AutoReviewSettings> {
        let settings = AutoReviewSettings {
            model_id: settings.model_id.trim().to_owned(),
            ..settings
        };
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?)
             ON CONFLICT(setting_key) DO UPDATE SET
             value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(AUTO_REVIEW_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(settings)
    }

    pub(crate) async fn clear_auto_review_model_if_deleted(&self, model_hash: &str) -> Result<()> {
        let settings = self.auto_review_settings().await?;
        if settings.model_id != model_hash {
            return Ok(());
        }
        self.set_auto_review_settings(AutoReviewSettings {
            model_id: String::new(),
            ..settings
        })
        .await?;
        Ok(())
    }

    /// Drops a review model reference that points at a just-deleted model.
    /// Fork ad2b597 keeps a *manually deselected* review choice dangling so a
    /// stale selection fails visibly instead of billing another adapter. When
    /// the server itself deletes the model, there is no visible selection left
    /// to preserve, so the reference is cleared and review falls back to
    /// native billing.
    pub(crate) async fn clear_review_model_if_deleted(&self, model_hash: &str) -> Result<()> {
        let settings = self.review_settings().await?;
        if settings.model_id != model_hash {
            return Ok(());
        }
        self.set_review_settings(ReviewSettings {
            model_id: String::new(),
            ..settings
        })
        .await?;
        Ok(())
    }

    pub async fn pricing_settings(&self) -> Result<TokenPricingSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(PRICING_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .unwrap_or_else(|| Ok(TokenPricingSettings::default()))
    }

    pub async fn set_pricing_settings(
        &self,
        settings: TokenPricingSettings,
    ) -> Result<TokenPricingSettings> {
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms",
        )
        .bind(PRICING_SETTINGS_KEY)
        .bind(value_json)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(settings)
    }

    pub async fn compaction_settings(&self) -> Result<CompactionSettings> {
        let value = sqlx::query_scalar::<_, String>(
            "SELECT value_json FROM service_settings WHERE setting_key = ?",
        )
        .bind(COMPACTION_SETTINGS_KEY)
        .fetch_optional(&self.pool)
        .await?;
        value
            .map(|value| {
                serde_json::from_str::<CompactionSettings>(&value).map_err(crate::Error::from)
            })
            .unwrap_or_else(|| Ok(CompactionSettings::default()))?
            .validate()
    }

    pub async fn set_compaction_settings(
        &self,
        settings: CompactionSettings,
    ) -> Result<CompactionSettings> {
        let settings = settings.validate()?;
        let value_json = serde_json::to_string(&settings)?;
        let _write = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, ?) ON CONFLICT(setting_key) DO UPDATE SET value_json = excluded.value_json, updated_at_ms = excluded.updated_at_ms")
            .bind(COMPACTION_SETTINGS_KEY)
            .bind(value_json)
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        read_proxy_settings, CommitPromptLocale, CommitSettings, CompactionSettings,
        DesktopSettings, ExternalApiSettings, ProxyMode, ProxySettingsInput, ProxySettingsSecret,
        Store, TokenPricingSettings, UpdateMirror, DEFAULT_COMMIT_PROMPT_EN_US,
        DEFAULT_COMMIT_PROMPT_ZH_CN, MAX_COMPACTION_PERCENT, MIN_COMPACTION_PERCENT,
        PROXY_SETTINGS_KEY,
    };

    /// The `outbound_proxy` row exactly as builds before the `system` -> `default`
    /// rename wrote it.
    const LEGACY_PROXY_ROW: &str =
        r#"{"mode":"system","address":"","auth_enabled":false,"username":"","password":""}"#;

    #[test]
    fn update_mirror_prefixes_match_the_selected_mirror() {
        assert_eq!(UpdateMirror::Github.prefix(), "");
        assert_eq!(UpdateMirror::Ghproxy.prefix(), "https://ghproxy.net/");
        assert_eq!(UpdateMirror::GhProxyCom.prefix(), "https://gh-proxy.com/");
    }

    #[test]
    fn update_mirror_parse_falls_back_to_github_on_unknown_values() {
        assert_eq!(UpdateMirror::parse("github"), UpdateMirror::Github);
        assert_eq!(UpdateMirror::parse("ghproxy"), UpdateMirror::Ghproxy);
        assert_eq!(
            UpdateMirror::parse("gh-proxy.com"),
            UpdateMirror::GhProxyCom
        );
        assert_eq!(UpdateMirror::parse("jsdelivr"), UpdateMirror::Github);
        assert_eq!(UpdateMirror::parse(""), UpdateMirror::Github);
    }

    #[test]
    fn desktop_settings_defaults_keep_updates_enabled_with_github_direct() {
        let settings: DesktopSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.update_mirror, UpdateMirror::Github);
        assert!(!settings.updates_paused);
    }

    #[test]
    fn commit_prompt_locale_maps_unknown_interface_languages_to_english() {
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""zh-CN""#).unwrap(),
            CommitPromptLocale::ZhCn
        );
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""en-US""#).unwrap(),
            CommitPromptLocale::EnUs
        );
        assert_eq!(
            serde_json::from_str::<CommitPromptLocale>(r#""pt-BR""#).unwrap(),
            CommitPromptLocale::EnUs
        );
        assert_eq!(
            serde_json::to_string(&CommitPromptLocale::EnUs).unwrap(),
            r#""en-US""#
        );
    }

    #[test]
    fn default_commit_prompt_follows_its_saved_locale() {
        for (prompt_locale, expected) in [
            (CommitPromptLocale::ZhCn, DEFAULT_COMMIT_PROMPT_ZH_CN),
            (CommitPromptLocale::EnUs, DEFAULT_COMMIT_PROMPT_EN_US),
        ] {
            let settings = CommitSettings {
                prompt_locale,
                ..CommitSettings::default()
            };
            assert_eq!(settings.effective_prompt(), expected.trim());
        }
    }

    #[test]
    fn custom_commit_prompt_does_not_change_with_locale() {
        for prompt_locale in [CommitPromptLocale::ZhCn, CommitPromptLocale::EnUs] {
            let settings = CommitSettings {
                prompt: "custom prompt".into(),
                prompt_locale,
                ..CommitSettings::default()
            };
            assert_eq!(settings.effective_prompt(), "custom prompt");
        }
    }

    #[test]
    fn default_proxy_mode_uses_the_default_wire_value() {
        assert_eq!(ProxyMode::default(), ProxyMode::Default);
        assert_eq!(
            serde_json::to_string(&ProxyMode::default()).unwrap(),
            "\"default\""
        );
        assert_eq!(
            serde_json::from_str::<ProxyMode>("\"default\"").unwrap(),
            ProxyMode::Default
        );
        assert!(serde_json::from_str::<ProxyMode>("\"system\"").is_err());
    }

    #[test]
    fn an_unreadable_proxy_row_reads_as_no_proxy() {
        assert!(serde_json::from_str::<ProxySettingsSecret>(LEGACY_PROXY_ROW).is_err());

        let settings = read_proxy_settings(LEGACY_PROXY_ROW);
        assert_eq!(settings.mode, ProxyMode::Default);
        assert!(settings.address.is_empty());
        assert!(!settings.auth_enabled);
    }

    #[tokio::test]
    async fn a_proxy_row_from_an_older_build_stays_replaceable() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        sqlx::query(
            "INSERT INTO service_settings(setting_key, value_json, updated_at_ms) VALUES (?, ?, 0)",
        )
        .bind(PROXY_SETTINGS_KEY)
        .bind(LEGACY_PROXY_ROW)
        .execute(store.pool())
        .await
        .unwrap();

        // Reading must not fail: every outbound client is built from this value.
        assert_eq!(
            store.proxy_settings().await.unwrap().mode,
            ProxyMode::Default
        );

        // And the settings page must be able to overwrite the row that broke it.
        let saved = store
            .set_proxy_settings(ProxySettingsInput {
                mode: ProxyMode::Custom,
                address: "http://127.0.0.1:7890".into(),
                auth_enabled: false,
                username: String::new(),
                password: None,
            })
            .await
            .unwrap();
        assert_eq!(saved.mode, ProxyMode::Custom);
        assert_eq!(saved.address, "http://127.0.0.1:7890");
    }

    #[tokio::test]
    async fn desktop_settings_persist_the_update_mirror_and_pause_flag() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        store
            .set_desktop_settings(DesktopSettings {
                update_mirror: UpdateMirror::Ghproxy,
                updates_paused: true,
                ..DesktopSettings::default()
            })
            .await
            .unwrap();
        let saved = store.desktop_settings().await.unwrap();
        assert_eq!(saved.update_mirror, UpdateMirror::Ghproxy);
        assert!(saved.updates_paused);
    }

    #[tokio::test]
    async fn token_pricing_settings_persists_and_reads_back() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.pricing_settings().await.unwrap(),
            TokenPricingSettings::default()
        );

        let custom = TokenPricingSettings {
            input_per_million: 3.0,
            output_per_million: 15.0,
            cache_read_per_million: 0.3,
            cache_write_per_million: 3.75,
        };
        let saved = store.set_pricing_settings(custom).await.unwrap();
        assert_eq!(saved, custom);

        assert_eq!(store.pricing_settings().await.unwrap(), custom);
    }

    #[tokio::test]
    async fn external_api_requires_a_key_and_persists_its_switch() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.external_api_settings().await.unwrap(),
            ExternalApiSettings::default()
        );
        assert!(store
            .set_external_api_settings(ExternalApiSettings {
                enabled: true,
                api_key: String::new(),
            })
            .await
            .is_err());
        let settings = ExternalApiSettings {
            enabled: true,
            api_key: "local-test-key".into(),
        };
        assert_eq!(
            store
                .set_external_api_settings(settings.clone())
                .await
                .unwrap(),
            settings
        );
        assert_eq!(
            Store::connect(&url)
                .await
                .unwrap()
                .external_api_settings()
                .await
                .unwrap(),
            settings
        );
    }

    #[tokio::test]
    async fn compaction_settings_default_validate_and_round_trip() {
        let store = Store::connect("sqlite::memory:").await.unwrap();

        assert_eq!(
            store.compaction_settings().await.unwrap(),
            CompactionSettings::default()
        );
        let saved = store
            .set_compaction_settings(CompactionSettings {
                compact_at_percent: 75,
            })
            .await
            .unwrap();
        assert_eq!(saved.compact_at_percent, 75);
        assert_eq!(store.compaction_settings().await.unwrap(), saved);
        assert!(store
            .set_compaction_settings(CompactionSettings {
                compact_at_percent: MIN_COMPACTION_PERCENT - 1,
            })
            .await
            .is_err());
        assert!(store
            .set_compaction_settings(CompactionSettings {
                compact_at_percent: MAX_COMPACTION_PERCENT + 1,
            })
            .await
            .is_err());
    }

    #[test]
    fn compaction_settings_ignore_legacy_reserve_rows() {
        let legacy = serde_json::from_str::<CompactionSettings>(r#"{"reserve_tokens":125000}"#)
            .unwrap_or_else(|_| CompactionSettings::default());
        assert_eq!(legacy, CompactionSettings::default());
    }
}

#[cfg(test)]
mod default_model_tests {
    use super::{AutoRoutingMode, AutoRoutingSettings, ModelTier, ModelTierTag, Store};

    #[tokio::test]
    async fn default_model_id_round_trips_and_clears() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(store.default_model_id().await.unwrap(), None);
        store
            .set_default_model_id(Some("model-hash"))
            .await
            .unwrap();
        assert_eq!(
            store.default_model_id().await.unwrap().as_deref(),
            Some("model-hash")
        );
        store.set_default_model_id(None).await.unwrap();
        assert_eq!(store.default_model_id().await.unwrap(), None);
    }

    #[tokio::test]
    async fn auto_routing_settings_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.auto_routing_settings().await.unwrap(),
            AutoRoutingSettings::default()
        );
        let saved = store
            .set_auto_routing_settings(AutoRoutingSettings {
                auto_uses_custom: true,
                mode: AutoRoutingMode::Smart,
                model_tiers: vec![ModelTierTag {
                    model_id: "model-hash".into(),
                    tier: ModelTier::Fast,
                }],
            })
            .await
            .unwrap();
        assert!(saved.auto_uses_custom);
        assert_eq!(saved.mode, AutoRoutingMode::Smart);
        assert_eq!(saved.model_tiers.len(), 1);
        assert_eq!(
            Store::connect(&url)
                .await
                .unwrap()
                .auto_routing_settings()
                .await
                .unwrap(),
            saved
        );
    }

    #[test]
    fn auto_routing_settings_ignore_unknown_fields() {
        assert_eq!(
            serde_json::from_str::<AutoRoutingSettings>(
                r#"{"auto_uses_custom":true,"obsolete":"value"}"#
            )
            .unwrap(),
            AutoRoutingSettings {
                auto_uses_custom: true,
                mode: AutoRoutingMode::Default,
                model_tiers: Vec::new(),
            }
        );
    }
}

#[cfg(test)]
mod auto_review_settings_tests {
    use super::{AutoReviewSettings, Store};

    #[tokio::test]
    async fn auto_review_settings_round_trips_and_trims_the_model() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.auto_review_settings().await.unwrap(),
            AutoReviewSettings::default()
        );
        assert_eq!(
            store
                .auto_review_settings()
                .await
                .unwrap()
                .review_model_id(),
            None
        );

        let saved = store
            .set_auto_review_settings(AutoReviewSettings {
                enabled: true,
                review_shell: true,
                review_web: false,
                review_mcp: true,
                model_id: " model-hash ".into(),
            })
            .await
            .unwrap();
        assert!(saved.enabled);
        assert!(saved.review_model_id() == Some("model-hash"));

        let reloaded = Store::connect(&url)
            .await
            .unwrap()
            .auto_review_settings()
            .await
            .unwrap();
        assert_eq!(reloaded, saved);

        store
            .clear_auto_review_model_if_deleted("model-hash")
            .await
            .unwrap();
        let cleared = store.auto_review_settings().await.unwrap();
        assert_eq!(cleared.model_id, "");
        assert!(cleared.enabled);
    }
}

#[cfg(test)]
mod review_settings_tests {
    use super::{AppApiAuthMethod, AppApiSettings, ReviewBilling, ReviewSettings, Store};

    #[tokio::test]
    async fn review_settings_persist_the_billing_choice_and_model() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.review_settings().await.unwrap(),
            ReviewSettings::default()
        );

        let saved = store
            .set_review_settings(ReviewSettings {
                billing: ReviewBilling::Native,
                model_id: " model-hash ".into(),
            })
            .await
            .unwrap();
        assert_eq!(saved.model_id, "model-hash");
        assert!(saved.is_native());

        let reloaded = Store::connect(&url)
            .await
            .unwrap()
            .review_settings()
            .await
            .unwrap();
        assert_eq!(reloaded.billing, ReviewBilling::Native);
        assert_eq!(reloaded.model_id, "model-hash");
    }

    #[tokio::test]
    async fn deleting_the_review_model_clears_the_dangling_reference() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        store
            .set_review_settings(ReviewSettings {
                billing: ReviewBilling::Byok,
                model_id: "model-hash".into(),
            })
            .await
            .unwrap();
        store
            .clear_review_model_if_deleted("other-model")
            .await
            .unwrap();
        assert_eq!(
            store.review_settings().await.unwrap().model_id,
            "model-hash"
        );

        store
            .clear_review_model_if_deleted("model-hash")
            .await
            .unwrap();
        let settings = store.review_settings().await.unwrap();
        assert_eq!(settings.model_id, "");
        // Billing choice survives the model deletion.
        assert_eq!(settings.billing, ReviewBilling::Byok);
    }

    /// A model that was never registered (the fork's "explicit deleted choice"
    /// case) keeps its reference: only the server-side delete path clears it,
    /// so a stale selection fails visibly instead of billing another model.
    #[tokio::test]
    async fn a_stale_selection_is_not_silently_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        store
            .set_review_settings(ReviewSettings {
                billing: ReviewBilling::Byok,
                model_id: "adapter:removed-id".into(),
            })
            .await
            .unwrap();
        store
            .clear_review_model_if_deleted("unrelated")
            .await
            .unwrap();
        assert_eq!(
            store.review_settings().await.unwrap().model_id,
            "adapter:removed-id"
        );
    }

    #[tokio::test]
    async fn app_api_requires_a_key_only_when_authorization_is_enabled() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();

        assert_eq!(
            store.app_api_settings().await.unwrap(),
            AppApiSettings::default()
        );
        assert!(store
            .set_app_api_settings(AppApiSettings {
                enabled: true,
                auth_required: true,
                auth_method: AppApiAuthMethod::Bearer,
                api_key: String::new(),
            })
            .await
            .is_err());
        let settings = AppApiSettings {
            enabled: true,
            auth_required: false,
            auth_method: AppApiAuthMethod::ApiKey,
            api_key: String::new(),
        };
        assert_eq!(
            store.set_app_api_settings(settings.clone()).await.unwrap(),
            settings
        );
        let authorized = AppApiSettings {
            enabled: true,
            auth_required: true,
            auth_method: AppApiAuthMethod::ApiKey,
            api_key: "local-control-key".into(),
        };
        assert_eq!(
            store
                .set_app_api_settings(authorized.clone())
                .await
                .unwrap(),
            authorized
        );
        assert_eq!(
            Store::connect(&url)
                .await
                .unwrap()
                .app_api_settings()
                .await
                .unwrap(),
            authorized
        );
    }
}
