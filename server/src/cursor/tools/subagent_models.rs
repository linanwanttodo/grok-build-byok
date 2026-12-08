//! Remembers parent-selected subagent model variants until the child starts,
//! and resolves Task model selections to configured BYOK model identities.
//!
//! Cursor's Task tool only sends a model string to the client. The selected
//! variant (context window, reasoning effort, fast mode) arrives separately in
//! `subagent_model_overrides`; keep it keyed by the Task call id so the child
//! run can apply it before the saved model defaults are configured.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;

use crate::{
    cursor::protocol::proto::inference as pb,
    model::{ModelConfig, ModelSpec},
    Error, Result,
};

const ENTRY_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_ENTRIES: usize = 256;

#[derive(Clone, Debug, Default)]
pub struct SubagentModelRegistry {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

#[derive(Debug)]
struct Entry {
    recorded_at: Instant,
    model: ModelSpec,
}

impl SubagentModelRegistry {
    pub fn remember(&self, tool_call_id: &str, model: ModelSpec) {
        if tool_call_id.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.recorded_at) <= ENTRY_TTL);
        entries.insert(
            tool_call_id.to_string(),
            Entry {
                recorded_at: now,
                model,
            },
        );
        while entries.len() > MAX_ENTRIES {
            let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.recorded_at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    /// Returns the variant for every run on the child transport, including
    /// follow-up messages that reuse the parent Task call id. A successful
    /// lookup refreshes the TTL so a long-running subagent keeps its variant.
    pub fn get(&self, tool_call_id: &str) -> Option<ModelSpec> {
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.recorded_at) <= ENTRY_TTL);
        let entry = entries.get_mut(tool_call_id)?;
        entry.recorded_at = now;
        Some(entry.model.clone())
    }
}

/// Configured models the model may name in the Task `model` parameter.
/// Aliases stay stable for a given model set and are rendered into the request
/// context, so the Task tool schema itself does not change when models change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentModelChoices {
    choices: Vec<SubagentModelChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubagentModelChoice {
    pub alias: String,
    pub model_hash: String,
}

impl SubagentModelChoices {
    pub fn from_models(models: &[ModelConfig]) -> Self {
        let mut counts = HashMap::<String, usize>::new();
        for model in models {
            if let Some(base) = alias_base(model) {
                *counts.entry(base.to_ascii_lowercase()).or_default() += 1;
            }
        }
        let mut used = HashSet::new();
        let mut choices = Vec::with_capacity(models.len());
        for model in models {
            if model.model_hash.trim().is_empty() {
                continue;
            }
            let Some(base) = alias_base(model) else {
                continue;
            };
            let key = base.to_ascii_lowercase();
            // `inherit` is reserved by the Task contract and must stay usable
            // even when a configured model happens to have that display name.
            let reserved = base.eq_ignore_ascii_case("inherit");
            let mut alias = if !reserved && counts.get(&key).copied().unwrap_or_default() == 1 {
                base.clone()
            } else if let Some(group) = model.group_name.as_deref().and_then(clean_label) {
                // Qualify a duplicated base+group alias with the hash so two
                // models sharing a group still read distinctly.
                if used.contains(&format!("{base} ({group})").to_ascii_lowercase()) {
                    format!("{base} ({group}) ({})", short_hash(&model.model_hash))
                } else {
                    format!("{base} ({group})")
                }
            } else {
                format!("{base} ({})", short_hash(&model.model_hash))
            };
            while !used.insert(alias.to_ascii_lowercase()) {
                alias = format!("{base} ({})", short_hash(&model.model_hash));
            }
            choices.push(SubagentModelChoice {
                alias,
                model_hash: model.model_hash.clone(),
            });
        }
        choices.sort_by(|left, right| {
            left.alias
                .to_ascii_lowercase()
                .cmp(&right.alias.to_ascii_lowercase())
                .then(left.model_hash.cmp(&right.model_hash))
        });
        Self { choices }
    }

    #[cfg(test)]
    pub(crate) fn from_choices(choices: Vec<SubagentModelChoice>) -> Self {
        Self { choices }
    }

    pub fn is_empty(&self) -> bool {
        self.choices.is_empty()
    }

    pub fn choices(&self) -> &[SubagentModelChoice] {
        &self.choices
    }

    /// Resolves a configured model hash or a rendered alias.
    pub fn resolve(&self, value: &str) -> Option<&str> {
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        self.choices
            .iter()
            .find(|choice| choice.model_hash.eq_ignore_ascii_case(value))
            .or_else(|| {
                self.choices
                    .iter()
                    .find(|choice| choice.alias.eq_ignore_ascii_case(value))
            })
            .map(|choice| choice.model_hash.as_str())
    }

    pub fn invalid_model_message(&self, value: &str) -> String {
        if self.choices.is_empty() {
            return format!(
                "Invalid subagent model \"{value}\". No configured subagent models are available; omit the model parameter to inherit the parent model."
            );
        }
        let aliases = self
            .choices
            .iter()
            .map(|choice| choice.alias.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Invalid subagent model \"{value}\". Available subagent models: {aliases}. Omit the model parameter to inherit the subagent-type default."
        )
    }

    pub fn section(&self) -> Option<String> {
        if self.choices.is_empty() {
            return None;
        }
        let mut section = String::from("<available_subagent_models>\n");
        section.push_str(
            "Use one of these names as the Task model parameter only when the user explicitly requests a subagent model. Omit model to inherit the subagent-type default.\n",
        );
        for choice in &self.choices {
            section.push_str(&format!("- {}\n", choice.alias));
        }
        section.push_str("</available_subagent_models>");
        Some(section)
    }
}

fn alias_base(model: &ModelConfig) -> Option<String> {
    clean_label(&model.display_name).or_else(|| clean_label(&model.model_id))
}

/// Keeps aliases safe to render inside the prompt context: collapse
/// whitespace, drop control characters, and neutralize XML delimiters.
fn clean_label(value: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(value.len());
    let mut last_space = false;
    for character in value.chars() {
        if character.is_whitespace() || character.is_control() {
            if !last_space {
                cleaned.push(' ');
                last_space = true;
            }
        } else if matches!(character, '<' | '>' | '&') {
            cleaned.push('_');
            last_space = false;
        } else {
            cleaned.push(character);
            last_space = false;
        }
    }
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(6).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByokModel {
    pub hash: String,
    pub model_id: String,
    pub display_name: String,
    pub advertised_slug: String,
}

pub(crate) fn models_from_configs(models: &[ModelConfig]) -> Vec<ByokModel> {
    models
        .iter()
        .map(|model| ByokModel {
            hash: model.model_hash.clone(),
            model_id: model.model_id.clone(),
            display_name: model.display_name.clone(),
            advertised_slug: String::new(),
        })
        .collect()
}

pub(crate) fn assign_slugs(models: &mut [ByokModel], reserved: &HashSet<String>) {
    let mut ordered = Vec::with_capacity(models.len());
    for (index, model) in models.iter().enumerate() {
        ordered.push((model.hash.clone(), index));
    }
    ordered.sort();
    let mut used = reserved.clone();
    for (_, index) in ordered {
        let base = slug_base(&models[index]);
        models[index].advertised_slug = unique_slug(&base, &models[index].hash, &mut used);
        used.insert(models[index].advertised_slug.clone());
    }
}

fn unique_slug(base: &str, hash: &str, used: &mut HashSet<String>) -> String {
    if !used.contains(base) {
        return base.to_owned();
    }
    let short = hash6_slug(base, hash);
    if !used.contains(&short) {
        return short;
    }
    hash.to_owned()
}

/// Collision form emitted by `unique_slug` when `base` is already reserved.
pub(crate) fn hash6_slug(base: &str, hash: &str) -> String {
    format!("{base}-{}", &hash[..hash.len().min(6)])
}

pub(crate) fn slug_base(model: &ByokModel) -> String {
    let base = kebab_display(&model.display_name);
    if base.is_empty() {
        model.hash.clone()
    } else {
        base
    }
}

/// Readable kebab-case slug for Task `model=` arguments.
pub(crate) fn kebab_display(display_name: &str) -> String {
    let source = if has_tt_switch_suffix(display_name) {
        display_name
    } else {
        strip_trailing_parens(display_name)
    };
    kebab_raw(source)
}

fn has_tt_switch_suffix(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("tt switch") || lower.contains("tt-switch")
}

fn strip_trailing_parens(name: &str) -> &str {
    let name = name.trim_end();
    match name.strip_suffix(')').and_then(|rest| rest.rfind('(')) {
        Some(start) => name[..start].trim_end(),
        None => name,
    }
}

fn kebab_raw(value: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in value.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' {
            out.push(if ch == '.' {
                ch
            } else {
                ch.to_ascii_lowercase()
            });
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

pub(crate) fn display_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

pub(crate) fn without_suffix(name: &str) -> &str {
    strip_trailing_parens(name)
}

pub(crate) fn legacy_aliases(model: &ByokModel) -> Vec<String> {
    let mut aliases = vec![
        model.hash.clone(),
        model.model_id.clone(),
        model.display_name.clone(),
        model.display_name.to_ascii_lowercase(),
        display_key(&model.display_name),
    ];
    let suffix_key = display_key(without_suffix(&model.display_name));
    if !suffix_key.is_empty() {
        aliases.push(suffix_key.clone());
        aliases.push(kebab_display(without_suffix(&model.display_name)));
    }
    aliases.sort();
    aliases.dedup();
    aliases.retain(|alias| alias != &model.advertised_slug);
    aliases
}

pub(crate) fn byok_policies(
    models: &[ModelConfig],
    reserved: &HashSet<String>,
) -> Vec<pb::RunInferenceSubagentModelPolicy> {
    let mut byok = models_from_configs(models);
    assign_slugs(&mut byok, reserved);
    let mut policies = Vec::new();
    for model in &byok {
        policies.push(policy_entry(
            &model.advertised_slug,
            true,
            legacy_aliases(model),
        ));
        policies.push(policy_entry(&model.hash, false, Vec::new()));
    }
    policies
}

fn policy_entry(
    slug: &str,
    advertised: bool,
    legacy_aliases: Vec<String>,
) -> pb::RunInferenceSubagentModelPolicy {
    pb::RunInferenceSubagentModelPolicy {
        slug: slug.into(),
        advertised,
        valid: true,
        blocked: false,
        requires_max_mode: false,
        representative_cost_dollars: 0.0,
        legacy_aliases,
        turned_off_by_user: false,
    }
}

pub(crate) fn resolve(models: &[ByokModel], requested: &str) -> Result<String> {
    if let Some(model) = models.iter().find(|model| model.hash == requested) {
        return Ok(model.hash.clone());
    }
    let key = display_key(requested);
    if requested.contains('(') {
        let exact_display = models
            .iter()
            .filter(|model| display_key(&model.display_name) == key)
            .collect::<Vec<_>>();
        if exact_display.len() == 1 {
            return Ok(exact_display[0].hash.clone());
        }
    }
    let suffix_key = (requested.contains(' ') || requested.contains('('))
        .then(|| display_key(without_suffix(requested)));
    let mut hashes = std::collections::HashSet::new();
    for model in models {
        if !model.advertised_slug.is_empty() && model.advertised_slug == requested {
            hashes.insert(model.hash.as_str());
        }
        if requested == hash6_slug(&slug_base(model), &model.hash) {
            hashes.insert(model.hash.as_str());
        }
        if model.model_id == requested {
            hashes.insert(model.hash.as_str());
        }
        if display_key(&model.display_name) == key {
            hashes.insert(model.hash.as_str());
        }
        if let Some(suffix_key) = &suffix_key {
            if display_key(without_suffix(&model.display_name)) == *suffix_key {
                hashes.insert(model.hash.as_str());
            }
        }
    }
    match hashes.len() {
        0 => Ok(requested.to_owned()),
        1 => Ok(hashes.into_iter().next().expect("single match").to_owned()),
        _ => {
            let mut ambiguous = hashes.into_iter().map(str::to_owned).collect::<Vec<_>>();
            ambiguous.sort();
            Err(Error::Protocol(format!(
                "Task model {requested:?} is ambiguous; use a configured model hash: {}",
                ambiguous.join(", ")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(context_window_tokens: u64) -> ModelSpec {
        let mut model = ModelSpec::new("model-hash");
        model.context_window_tokens = Some(context_window_tokens);
        model
    }

    #[test]
    fn returns_a_remembered_variant_for_follow_up_runs() {
        let registry = SubagentModelRegistry::default();
        registry.remember("call-1", model(1_000_000));

        let first = registry.get("call-1").expect("variant is registered");
        let second = registry.get("call-1").expect("variant stays registered");
        assert_eq!(first.context_window_tokens, Some(1_000_000));
        assert_eq!(second.context_window_tokens, Some(1_000_000));
    }

    #[test]
    fn ignores_empty_call_ids() {
        let registry = SubagentModelRegistry::default();
        registry.remember("", model(1_000_000));
        assert!(registry.get("").is_none());
    }

    fn byok(hash: &str, model_id: &str, display_name: &str) -> ByokModel {
        ByokModel {
            hash: hash.into(),
            model_id: model_id.into(),
            display_name: display_name.into(),
            advertised_slug: String::new(),
        }
    }

    #[test]
    fn kebab_strips_parens_and_appends_tt_switch() {
        assert_eq!(
            kebab_display("Claude 5.5 Sonnet (TT Switch)"),
            "claude-5.5-sonnet-tt-switch"
        );
        assert_eq!(
            kebab_display("GPT 5.6 Sol Medium (TT Switch)"),
            "gpt-5.6-sol-medium-tt-switch"
        );
    }

    #[test]
    fn assign_slugs_avoids_reserved_collision() {
        let mut models = [byok(
            "0b9f3dcf3d1bcef5",
            "ttsw-claude",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        let reserved = HashSet::from(["claude-5.5-sonnet-tt-switch".to_owned()]);
        assign_slugs(&mut models, &reserved);
        assert_ne!(models[0].advertised_slug, "claude-5.5-sonnet-tt-switch");
        assert!(models[0].advertised_slug.contains("0b9f3"));
    }

    #[test]
    fn hashes_take_precedence_over_other_models_aliases() {
        let models = [
            byok("hash-a", "hash-b", "Model A"),
            byok("hash-b", "other-id", "Model B"),
        ];
        assert_eq!(resolve(&models, "hash-b").unwrap(), "hash-b");
    }

    #[test]
    fn duplicate_ids_or_display_names_require_a_hash() {
        for (models, requested) in [
            (
                [byok("a", "gpt-x", "Model A"), byok("b", "gpt-x", "Model B")],
                "gpt-x",
            ),
            (
                [byok("a", "id-a", "My Model"), byok("b", "id-b", "my-model")],
                "my-model",
            ),
        ] {
            let error = resolve(&models, requested).unwrap_err().to_string();
            assert!(error.contains("ambiguous"));
            assert!(error.contains("a, b"));
            assert_eq!(resolve(&models, "b").unwrap(), "b");
        }
    }

    #[test]
    fn full_display_names_take_precedence_over_suffix_aliases() {
        let models = [
            byok("a", "id-a", "My Model (Provider A)"),
            byok("b", "id-b", "My Model (Provider B)"),
        ];
        assert_eq!(resolve(&models, "MY-MODEL (PROVIDER B)").unwrap(), "b");
    }

    #[test]
    fn kebab_slug_resolves_to_hash() {
        let mut models = [byok(
            "0b9f3dcf3d1bcef5",
            "ttsw-claude",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        assign_slugs(&mut models, &HashSet::new());
        assert_eq!(
            resolve(&models, &models[0].advertised_slug).unwrap(),
            "0b9f3dcf3d1bcef5"
        );
    }

    #[test]
    fn hash6_collision_slug_resolves_when_advertised_is_clean() {
        let mut models = [byok(
            "8c1030decdf858d7",
            "ttsw-codex-deepseek-v4.1-flash",
            "Deepseek V4.1 Flash (TT Switch)",
        )];
        assign_slugs(&mut models, &HashSet::new());
        assert_eq!(models[0].advertised_slug, "deepseek-v4.1-flash-tt-switch");
        assert_eq!(
            resolve(&models, "deepseek-v4.1-flash-tt-switch-8c1030").unwrap(),
            "8c1030decdf858d7"
        );
    }

    #[test]
    fn hash6_collision_slug_resolves_when_base_is_reserved() {
        let mut models = [byok(
            "8c1030decdf858d7",
            "ttsw-codex-deepseek-v4.1-flash",
            "Deepseek V4.1 Flash (TT Switch)",
        )];
        let reserved = HashSet::from(["deepseek-v4.1-flash-tt-switch".to_owned()]);
        assign_slugs(&mut models, &reserved);
        assert_eq!(
            models[0].advertised_slug,
            "deepseek-v4.1-flash-tt-switch-8c1030"
        );
        assert_eq!(
            resolve(&models, "deepseek-v4.1-flash-tt-switch-8c1030").unwrap(),
            "8c1030decdf858d7"
        );
    }

    #[test]
    fn bare_kebab_does_not_match_tt_switch_display_via_suffix() {
        let models = [byok(
            "4c3368f26587305a",
            "gpt-sol",
            "GPT 5.6 Sol Medium (TT Switch)",
        )];
        assert_eq!(
            resolve(&models, "gpt-5.6-sol-medium").unwrap(),
            "gpt-5.6-sol-medium"
        );
    }

    #[test]
    fn display_name_without_suffix_resolves_when_unique() {
        let models = [byok(
            "0b9f3dcf3d1bcef5",
            "ttsw-claude",
            "Claude 5.5 Sonnet (TT Switch)",
        )];
        assert_eq!(
            resolve(&models, "Claude 5.5 Sonnet").unwrap(),
            "0b9f3dcf3d1bcef5"
        );
    }
}

#[cfg(test)]
mod choice_tests {
    use super::*;
    use crate::model::ModelType;

    fn config(hash: &str, display_name: &str, group_name: Option<&str>) -> ModelConfig {
        ModelConfig {
            model_hash: hash.into(),
            sort_order: 0,
            display_name: display_name.into(),
            group_name: group_name.map(str::to_string),
            model_type: ModelType::OpenAi,
            base_url: "https://example.com".into(),
            use_full_url: false,
            api_key: String::new(),
            tooltip_data: String::new(),
            model_id: display_name.into(),
            reasoning_effort: None,
            openai_endpoint: crate::model::OPENAI_CHAT_ENDPOINT.into(),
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
    fn duplicate_display_names_disambiguate_by_group_or_hash() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "Qwen", Some("OpenRouter")),
            config("cccccccc", "DeepSeek", None),
        ]);
        let aliases = choices
            .choices()
            .iter()
            .map(|choice| choice.alias.as_str())
            .collect::<Vec<_>>();
        assert_eq!(aliases, ["DeepSeek", "Qwen (aaaaaa)", "Qwen (OpenRouter)"]);
    }

    #[test]
    fn duplicate_group_aliases_stay_unique() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", Some("Group")),
            config("bbbbbbbb", "Qwen", Some("Group")),
        ]);
        let mut aliases = choices
            .choices()
            .iter()
            .map(|choice| choice.alias.to_ascii_lowercase())
            .collect::<Vec<_>>();
        aliases.sort();
        aliases.dedup();
        assert_eq!(aliases.len(), 2, "{aliases:?}");
    }

    #[test]
    fn resolves_aliases_and_hashes_case_insensitively() {
        let choices = SubagentModelChoices::from_models(&[
            config("aaaaaaaa", "Qwen", None),
            config("bbbbbbbb", "DeepSeek", None),
        ]);
        assert_eq!(choices.resolve("qwen"), Some("aaaaaaaa"));
        assert_eq!(choices.resolve(" AAAAAAAA "), Some("aaaaaaaa"));
        assert_eq!(choices.resolve("unknown"), None);
    }

    #[test]
    fn reserved_inherit_alias_is_disambiguated() {
        let choices = SubagentModelChoices::from_models(&[config("aaaaaaaa", "inherit", None)]);
        assert_eq!(choices.resolve("inherit"), None);
        assert_eq!(choices.resolve("inherit (aaaaaa)"), Some("aaaaaaaa"));
    }

    #[test]
    fn renders_a_stable_section_and_explains_the_fallback() {
        let choices = SubagentModelChoices::from_models(&[config("aaaaaaaa", "Qwen", None)]);
        let section = choices.section().expect("section");
        assert!(section.starts_with("<available_subagent_models>"));
        assert!(section.contains("- Qwen\n"));
        assert!(section.ends_with("</available_subagent_models>"));

        let empty = SubagentModelChoices::default();
        assert!(empty.section().is_none());
        assert!(empty
            .invalid_model_message("Qwen")
            .contains("No configured subagent models"));
    }

    #[test]
    fn aliases_neutralize_prompt_delimiters() {
        let choices =
            SubagentModelChoices::from_models(&[config("aaaaaaaa", "  <Qwen & Co>\n", None)]);
        let section = choices.section().expect("section");
        assert!(!section.contains("<Qwen"), "{section}");
        assert!(section.contains("Qwen"), "{section}");
    }
}
