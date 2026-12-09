//! Routes Cursor's Auto entry to a BYOK model by task complexity.
//!
//! Cursor resolves Auto through `GetDefaultModel` before a run. At run time the
//! Auto or tier intent is resolved by the configured mode: Default always uses
//! the configured default model, while Smart picks an exact tier tag with the
//! configured default as its only fallback.

use crate::{plugin::PluginRegistry, store::Store, Result};

use crate::store::{AutoRoutingSettings, ModelTier, ModelTierTag};

/// Complexity signals available when a run starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoutingSignals {
    pub prompt_chars: usize,
    pub message_count: usize,
    pub has_diff: bool,
    pub continued: bool,
}

impl RoutingSignals {
    fn from_texts<'a>(texts: impl Iterator<Item = &'a str>, continued: bool) -> Self {
        let mut signals = Self {
            continued,
            ..Self::default()
        };
        for text in texts {
            signals.prompt_chars += text.chars().count();
            signals.message_count += 1;
            if text.contains("diff --git") || text.contains("\n@@ ") {
                signals.has_diff = true;
            }
        }
        signals
    }
}

/// Deterministic tier for a request: short first turns stay on fast models,
/// medium work moves to balanced models, and long context, edits, or
/// continuations need reasoning.
pub fn tier_for(signals: RoutingSignals) -> ModelTier {
    if signals.has_diff
        || signals.continued
        || signals.prompt_chars >= 8_000
        || signals.message_count >= 12
    {
        return ModelTier::Reasoning;
    }
    if signals.prompt_chars >= 2_000 || signals.message_count >= 3 {
        return ModelTier::Balanced;
    }
    ModelTier::Fast
}

/// Model hash for a tier, preferring an exact tag and then the configured
/// default. `None` means the intent must be reported locally instead of
/// forwarding to an unrelated model.
fn model_for_tier(
    candidates: &[String],
    tiers: &[ModelTierTag],
    tier: ModelTier,
    fallback: Option<&str>,
) -> Option<String> {
    let exact = tiers
        .iter()
        .filter(|tag| tag.tier == tier)
        .map(|tag| tag.model_id.as_str())
        .find(|model_id| candidates.iter().any(|candidate| candidate == model_id))
        .map(str::to_owned);
    exact.or_else(|| {
        fallback
            .filter(|hash| candidates.iter().any(|candidate| candidate == *hash))
            .map(str::to_owned)
    })
}

fn parse_tier(model_id: &str) -> Option<ModelTier> {
    match model_id {
        "fast" => Some(ModelTier::Fast),
        "balanced" => Some(ModelTier::Balanced),
        "reasoning" => Some(ModelTier::Reasoning),
        _ => None,
    }
}

/// Resolves an Auto or intent model id to a configured model. Returns `None`
/// when routing is disabled or the id is a concrete model.
pub fn resolve(
    requested: &str,
    settings: &AutoRoutingSettings,
    candidates: &[String],
    signals: RoutingSignals,
    fallback: Option<&str>,
) -> Option<String> {
    // The Glass picker's Auto entry travels as `default`, and Cursor's
    // GetDefaultModel consumers keep that literal id on the run request.
    let intent = match requested {
        "default" => "auto",
        "auto" | "fast" | "balanced" | "reasoning" => requested,
        _ => return None,
    };
    if !settings.auto_uses_custom || candidates.is_empty() {
        return None;
    }
    let tier = if intent == "auto" {
        match settings.mode {
            crate::store::AutoRoutingMode::Default => {
                return default_candidate(candidates, fallback)
            }
            crate::store::AutoRoutingMode::Smart => tier_for(signals),
        }
    } else if settings.mode == crate::store::AutoRoutingMode::Default {
        return default_candidate(candidates, fallback);
    } else {
        parse_tier(intent)?
    };
    model_for_tier(candidates, &settings.model_tiers, tier, fallback)
}

/// The explicitly configured default model, or the first configured model
/// when none was stored: Auto must always resolve while models exist.
fn default_candidate(candidates: &[String], fallback: Option<&str>) -> Option<String> {
    if let Some(fallback) =
        fallback.filter(|hash| candidates.iter().any(|candidate| candidate == *hash))
    {
        return Some(fallback.to_owned());
    }
    candidates.first().cloned()
}

/// Returns every model that Cursor can select through this BYOK backend:
/// stored models, enabled plugin models, then available routing groups.
pub async fn configured_model_ids(
    store: &Store,
    plugins: Option<&PluginRegistry>,
) -> Result<Vec<String>> {
    let mut candidates = store
        .models()
        .await?
        .into_iter()
        .map(|model| model.model_hash)
        .collect::<Vec<_>>();
    if let Some(plugins) = plugins {
        candidates.extend(
            plugins
                .configured_models()
                .await
                .into_iter()
                .filter(|model| model.enabled)
                .map(|model| model.id),
        );
    }
    candidates.extend(
        crate::alias::catalog_entries(store)
            .await?
            .into_iter()
            .filter(|entry| entry.available)
            .map(|entry| entry.name),
    );
    Ok(candidates)
}

/// Resolves an Auto or tier intent using exactly the models Cursor can select.
pub async fn resolve_model_intent(
    store: &Store,
    plugins: Option<&PluginRegistry>,
    requested: &str,
    signals: RoutingSignals,
) -> Result<Option<String>> {
    let settings = store.auto_routing_settings().await?;
    let candidates = configured_model_ids(store, plugins).await?;
    let fallback = store.default_model_id().await?;
    Ok(resolve(
        requested,
        &settings,
        &candidates,
        signals,
        fallback.as_deref(),
    ))
}

/// Complexity signals extracted from an Agent Run request.
pub fn signals_for_agent_request(
    request: &crate::cursor::protocol::proto::agent::v1::AgentRunRequest,
) -> RoutingSignals {
    use crate::cursor::protocol::proto::agent::v1 as agent;

    let mut texts = Vec::new();
    let mut continued = request.conversation_state.as_ref().is_some_and(|state| {
        !state.turns.is_empty() || !state.root_prompt_messages_json.is_empty()
    });
    if let Some(agent::conversation_action::Action::UserMessageAction(user)) = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
    {
        if let Some(message) = user
            .user_message
            .as_ref()
            .filter(|message| !message.text.is_empty())
        {
            texts.push(message.text.as_str());
        }
        if let Some(history) = user.conversation_history.as_ref() {
            for message in &history.messages {
                match message.message.as_ref() {
                    Some(agent::conversation_history_message::Message::User(user)) => {
                        for content in &user.content {
                            if let Some(agent::conversation_history_user_content::Content::Text(
                                text,
                            )) = content.content.as_ref()
                            {
                                texts.push(text.text.as_str());
                            }
                        }
                    }
                    Some(agent::conversation_history_message::Message::Assistant(assistant)) => {
                        for content in &assistant.content {
                            if let Some(
                                agent::conversation_history_assistant_content::Content::Text(text),
                            ) = content.content.as_ref()
                            {
                                texts.push(text.text.as_str());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        continued |= user.conversation_history.is_some()
            && user
                .user_message
                .as_ref()
                .is_none_or(|message| message.text.is_empty());
    }
    signals_for(texts.into_iter(), continued)
}

/// Signals extracted from a client-owned run request.
pub fn signals_for<'a>(texts: impl Iterator<Item = &'a str>, continued: bool) -> RoutingSignals {
    RoutingSignals::from_texts(texts, continued)
}

#[cfg(test)]
mod agent_signal_tests {
    use super::*;
    use crate::cursor::protocol::proto::agent::v1 as agent;

    #[test]
    fn agent_run_signals_include_user_history_and_continuation() {
        let history = agent::ConversationHistory {
            messages: vec![agent::ConversationHistoryMessage {
                message: Some(agent::conversation_history_message::Message::User(
                    agent::ConversationHistoryUserMessage {
                        content: vec![agent::ConversationHistoryUserContent {
                            content: Some(agent::conversation_history_user_content::Content::Text(
                                agent::ConversationHistoryTextContent {
                                    text: "x".repeat(2_500),
                                },
                            )),
                        }],
                    },
                )),
            }],
            ..Default::default()
        };
        let request = agent::AgentRunRequest {
            action: Some(agent::ConversationAction {
                action: Some(agent::conversation_action::Action::UserMessageAction(
                    agent::UserMessageAction {
                        user_message: Some(agent::UserMessage {
                            text: "hello".into(),
                            ..Default::default()
                        }),
                        conversation_history: Some(history),
                        ..Default::default()
                    },
                )),
                ..Default::default()
            }),
            ..Default::default()
        };
        let signals = signals_for_agent_request(&request);
        assert_eq!(signals.message_count, 2);
        assert!(signals.prompt_chars >= 2_505);
        assert_eq!(tier_for(signals), ModelTier::Balanced);

        let continued = agent::AgentRunRequest {
            conversation_state: Some(agent::ConversationStateStructure {
                turns: vec![b"previous".to_vec()],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(signals_for_agent_request(&continued).continued);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(model_id: &str, tier: ModelTier) -> ModelTierTag {
        ModelTierTag {
            model_id: model_id.into(),
            tier,
        }
    }

    #[test]
    fn tier_follows_complexity_signals() {
        assert_eq!(tier_for(RoutingSignals::default()), ModelTier::Fast);
        assert_eq!(
            tier_for(RoutingSignals {
                prompt_chars: 2_500,
                ..RoutingSignals::default()
            }),
            ModelTier::Balanced
        );
        assert_eq!(
            tier_for(RoutingSignals {
                message_count: 12,
                ..RoutingSignals::default()
            }),
            ModelTier::Reasoning
        );
        assert_eq!(
            tier_for(RoutingSignals {
                has_diff: true,
                ..RoutingSignals::default()
            }),
            ModelTier::Reasoning
        );
        assert_eq!(
            tier_for(RoutingSignals {
                continued: true,
                ..RoutingSignals::default()
            }),
            ModelTier::Reasoning
        );
    }

    #[test]
    fn default_mode_resolves_auto_and_tier_intents_to_configured_default() {
        let candidates = vec!["first-hash".into(), "default-hash".into()];
        let settings = AutoRoutingSettings {
            auto_uses_custom: true,
            mode: crate::store::AutoRoutingMode::Default,
            model_tiers: vec![tag("first-hash", ModelTier::Balanced)],
        };
        for requested in ["default", "auto", "fast", "balanced", "reasoning"] {
            assert_eq!(
                resolve(
                    requested,
                    &settings,
                    &candidates,
                    RoutingSignals {
                        has_diff: true,
                        ..RoutingSignals::default()
                    },
                    Some("default-hash")
                )
                .as_deref(),
                Some("default-hash"),
                "default mode must ignore the {requested} tier"
            );
        }
    }

    #[test]
    fn smart_mode_selects_the_exact_tagged_tier() {
        let candidates = vec!["fast-hash".into(), "deep-hash".into(), "plugin-hash".into()];
        let settings = AutoRoutingSettings {
            auto_uses_custom: true,
            mode: crate::store::AutoRoutingMode::Smart,
            model_tiers: vec![
                tag("fast-hash", ModelTier::Fast),
                tag("deep-hash", ModelTier::Reasoning),
                tag("plugin-hash", ModelTier::Balanced),
            ],
        };
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals::default(),
                Some("default-hash")
            )
            .as_deref(),
            Some("fast-hash")
        );
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals {
                    has_diff: true,
                    ..RoutingSignals::default()
                },
                Some("default-hash")
            )
            .as_deref(),
            Some("deep-hash")
        );
        assert_eq!(
            resolve(
                "balanced",
                &settings,
                &candidates,
                RoutingSignals::default(),
                Some("default-hash")
            )
            .as_deref(),
            Some("plugin-hash")
        );
    }

    #[test]
    fn an_unset_default_model_falls_back_to_the_first_candidate() {
        let candidates = vec!["first-hash".into(), "second-hash".into()];
        let settings = AutoRoutingSettings {
            auto_uses_custom: true,
            mode: crate::store::AutoRoutingMode::Default,
            model_tiers: vec![],
        };
        assert_eq!(
            resolve(
                "default",
                &settings,
                &candidates,
                RoutingSignals::default(),
                None
            )
            .as_deref(),
            Some("first-hash")
        );
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals::default(),
                None
            )
            .as_deref(),
            Some("first-hash")
        );
    }

    #[test]
    fn smart_mode_does_not_fall_back_to_an_untagged_or_first_candidate() {
        let candidates = vec!["untagged-hash".into(), "other-hash".into()];
        let settings = AutoRoutingSettings {
            auto_uses_custom: true,
            mode: crate::store::AutoRoutingMode::Smart,
            model_tiers: vec![tag("other-hash", ModelTier::Fast)],
        };
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals {
                    has_diff: true,
                    ..RoutingSignals::default()
                },
                None
            ),
            None
        );
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals {
                    has_diff: true,
                    ..RoutingSignals::default()
                },
                Some("default-hash")
            ),
            None,
            "a default outside the candidate set is not selectable"
        );
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals {
                    has_diff: true,
                    ..RoutingSignals::default()
                },
                Some("untagged-hash")
            )
            .as_deref(),
            Some("untagged-hash")
        );
    }

    #[test]
    fn smart_mode_accepts_plugin_and_group_candidate_ids() {
        let candidates = vec!["plugin:test/provider/model".into(), "group-route".into()];
        let settings = AutoRoutingSettings {
            auto_uses_custom: true,
            mode: crate::store::AutoRoutingMode::Smart,
            model_tiers: vec![
                tag("plugin:test/provider/model", ModelTier::Fast),
                tag("group-route", ModelTier::Reasoning),
            ],
        };
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals::default(),
                None
            )
            .as_deref(),
            Some("plugin:test/provider/model")
        );
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals {
                    has_diff: true,
                    ..RoutingSignals::default()
                },
                None
            )
            .as_deref(),
            Some("group-route")
        );
    }

    #[test]
    fn concrete_ids_and_disabled_routing_are_unchanged() {
        let candidates = vec!["first-hash".into()];
        let mut settings = AutoRoutingSettings {
            auto_uses_custom: true,
            mode: crate::store::AutoRoutingMode::Default,
            model_tiers: Vec::new(),
        };
        assert_eq!(
            resolve(
                "concrete-hash",
                &settings,
                &candidates,
                RoutingSignals::default(),
                None
            ),
            None
        );
        settings.auto_uses_custom = false;
        assert_eq!(
            resolve(
                "auto",
                &settings,
                &candidates,
                RoutingSignals::default(),
                None
            ),
            None
        );
    }

    #[test]
    fn signals_measure_prompt_text() {
        let signals = signals_for(["hello", "short follow-up"].into_iter(), false);
        assert_eq!(signals.message_count, 2);
        assert_eq!(
            signals.prompt_chars,
            "hello".len() + "short follow-up".len()
        );
        assert!(!signals.has_diff);
        let diff = signals_for(["diff --git a/x b/x\n@@ -1 +1 @@"].into_iter(), false);
        assert!(diff.has_diff);
    }
}
