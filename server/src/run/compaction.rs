//! Decides when to compact provider-visible context and builds a stable fallback summary.

use std::collections::HashSet;

use crate::{
    model::{
        estimate_context_tokens, estimate_projected_messages_tokens, CanonicalMessage, ContentPart,
        MessageContent, PreparedRun, ProjectedContent, ProjectedMessage, Role,
    },
    store::ContextUsageAnchor,
};

const FALLBACK_CHARS: usize = 12_000;
const FALLBACK_ENTRY_CHARS: usize = 1_200;
const FALLBACK_LINE_CHARS: usize = 400;

/// Default compaction trigger, as a percentage of the context window: compact
/// once estimated usage reaches 90% of the window, keeping the remaining 10%
/// free for the estimate running behind the provider and request overhead.
pub(super) const DEFAULT_COMPACTION_PERCENT: u8 = 90;
pub(super) const OUTPUT_TOKENS: u64 = 4_096;
pub(super) const INSTRUCTIONS: &str = include_str!("../../prompt/cursor/compaction/prompt.md");

/// Summary headings the fallback and the model are both expected to provide.
pub(super) const REQUIRED_SECTIONS: [&str; 2] = ["## Goal", "## Open work"];

/// Usable prompt budget: the configured percentage of the window, defaulting to 90%.
pub(super) fn context_budget(context_window: u64, percent: Option<u8>) -> u64 {
    context_window.saturating_mul(u64::from(percent.unwrap_or(DEFAULT_COMPACTION_PERCENT))) / 100
}

pub(super) fn input_budget(prepared: &PreparedRun, percent: Option<u8>) -> Option<u64> {
    prepared
        .model
        .context_window_tokens
        .map(|window| context_budget(window, percent))
}

/// Whether a provider failure means the prompt did not fit.
///
/// Providers report this as a plain 400 with prose, so there is nothing
/// structured to match on. Anthropic says "prompt is too long"; OpenAI-style
/// gateways use `context_length_exceeded` or "maximum context length".
pub(super) fn is_context_overflow(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    lowered.contains("prompt is too long")
        || lowered.contains("context window exceeded")
        || lowered.contains("model_context_window_exceeded")
        || lowered.contains("context_length_exceeded")
        || (lowered.contains("maximum context length") && lowered.contains("token"))
}

/// Builds the history for a compaction call.
///
/// Two properties matter, and replaying the raw history guarantees neither:
///
/// 1. The history must end with a user message. Otherwise providers read the
///    request as an assistant prefill and refuse it outright: Anthropic answers
///    "This model does not support assistant message prefill. The conversation
///    must end with a user message."
/// 2. The history must fit the context window. Compaction runs precisely
///    because the conversation is too large, so replaying all of it asks the
///    summarizer to accept a prompt that is already over the limit and the
///    call fails with "prompt is too long".
///
/// Either failure falls back to the truncated summary, which is usually still
/// too large, so the conversation stays over its window and cannot recover.
///
/// Trimming keeps the most recent turns and only ever cuts at a user-message
/// boundary, so an assistant tool call is never separated from its results.
pub(super) fn compaction_history(
    history: Vec<ProjectedMessage>,
    context_window: Option<u64>,
    extra_instructions: Option<&str>,
) -> Vec<ProjectedMessage> {
    super::history::user_terminated(
        trim_to_context(history, context_window),
        "compaction:instruction",
        &instruction_text(extra_instructions),
    )
}

/// The compaction instruction message; a client PreCompact hook may append
/// guidance for this particular summary.
pub(super) fn instruction_text(extra_instructions: Option<&str>) -> String {
    match extra_instructions
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(extra) => format!("{INSTRUCTIONS}\n\n{extra}"),
        None => INSTRUCTIONS.to_string(),
    }
}

fn trim_to_context(
    mut history: Vec<ProjectedMessage>,
    context_window: Option<u64>,
) -> Vec<ProjectedMessage> {
    let Some(budget) = context_window
        .filter(|window| *window > 0)
        .map(|window| context_budget(window, None))
        .map(|budget| budget.saturating_sub(OUTPUT_TOKENS))
        .filter(|budget| *budget > 0)
    else {
        return history;
    };
    if estimate_projected_messages_tokens(&history) <= budget {
        return history;
    }
    // Walk back from the newest turn, keeping whole user-delimited turns.
    let mut kept = 0;
    let mut newest_turn = None;
    for (index, message) in history.iter().enumerate().rev() {
        if !is_turn_boundary(message) {
            continue;
        }
        newest_turn.get_or_insert(index);
        if estimate_projected_messages_tokens(&history[index..]) > budget {
            break;
        }
        kept = history.len() - index;
    }
    if kept == 0 {
        // Not even the newest turn fits. Keep it anyway rather than sending an
        // empty history: an empty summarize call returns a summary of nothing
        // that would then replace the whole conversation.
        let start = newest_turn.unwrap_or(0);
        return history.split_off(start);
    }
    history.split_off(history.len() - kept)
}

fn is_turn_boundary(message: &ProjectedMessage) -> bool {
    message.role == Role::User && matches!(message.content, ProjectedContent::Parts(_))
}

pub(super) fn estimated_tokens(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
    anchor: Option<ContextUsageAnchor>,
) -> u64 {
    anchor
        .filter(|anchor| anchor.message_count <= projected_messages.len())
        .map(|anchor| {
            anchor
                .context_input_tokens
                .saturating_add(estimate_projected_messages_tokens(
                    &projected_messages[anchor.message_count..],
                ))
        })
        .unwrap_or_else(|| estimate_context_tokens(&prepared.prompt, projected_messages))
}

pub(super) fn compaction_estimate(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
    anchor: Option<ContextUsageAnchor>,
    percent: Option<u8>,
) -> Option<u64> {
    let budget = input_budget(prepared, percent)?;
    if budget == 0 {
        return None;
    }
    let estimated = estimated_tokens(prepared, projected_messages, anchor);
    (estimated > budget).then_some(estimated)
}

#[cfg(test)]
pub(super) fn should_compact(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
    anchor: Option<ContextUsageAnchor>,
) -> bool {
    compaction_estimate(prepared, projected_messages, anchor, None).is_some()
}

pub(super) fn validate_compacted(
    prepared: &PreparedRun,
    projected_messages: &[ProjectedMessage],
) -> std::result::Result<u64, String> {
    let estimated = estimate_context_tokens(&prepared.prompt, projected_messages);
    let Some(budget) = input_budget(prepared, None) else {
        return Ok(estimated);
    };
    if estimated <= budget {
        return Ok(estimated);
    }
    Err(format!(
        "context overflow after compaction: estimated input {estimated} tokens exceeds budget {budget} tokens"
    ))
}

pub(super) fn partition(
    messages: &[CanonicalMessage],
    current_ids: &HashSet<&str>,
) -> (Vec<CanonicalMessage>, Option<CanonicalMessage>) {
    let latest_request_context = messages
        .iter()
        .rposition(|message| message.message_id.starts_with("request-context:"));
    let compactable = messages
        .iter()
        .enumerate()
        .filter(|(index, message)| {
            Some(*index) != latest_request_context
                && !current_ids.contains(message.message_id.as_str())
        })
        .map(|(_, message)| message.clone())
        .collect();
    let retained = latest_request_context
        .and_then(|index| messages.get(index))
        .filter(|message| !current_ids.contains(message.message_id.as_str()))
        .cloned();
    (compactable, retained)
}

/// Whether a model summary carries the durable structure future turns need.
///
/// A missing section is reported but does not discard the model summary: the
/// model's own words beat a mechanical extraction. Only an empty summary
/// falls back.
pub(super) fn summary_has_structure(summary: &str) -> bool {
    let summary = summary.trim();
    summary.len() >= 80
        && REQUIRED_SECTIONS
            .iter()
            .all(|section| summary.contains(section))
}

/// Deterministic summary used when the summarizer fails or ignores the format.
///
/// Unlike a raw history dump, this keeps the recovery-critical facts readable:
/// the original goal, the latest state, files, commands, and errors. Older
/// entries are trimmed per section so the output stays inside the fallback
/// budget without cutting the required headings.
pub(super) fn fallback_summary(messages: &[CanonicalMessage]) -> String {
    let mut goal = None;
    let mut open_work = None;
    let mut previous_summary = None;
    let mut constraints = Vec::new();
    let mut files = Vec::new();
    let mut commands = Vec::new();
    let mut errors = Vec::new();

    for message in messages {
        match &message.content {
            MessageContent::Parts { parts } => {
                let text = parts
                    .iter()
                    .filter_map(|part| match part {
                        ContentPart::Text { text } => Some(text.as_str()),
                        ContentPart::Image { .. } => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                if let Some(inner) = summary_body(text) {
                    previous_summary = Some(single_line(inner, FALLBACK_ENTRY_CHARS));
                    continue;
                }
                if goal.is_none() {
                    goal = Some(single_line(text, FALLBACK_ENTRY_CHARS));
                } else if message.role == Role::User {
                    push_bounded(
                        &mut constraints,
                        format!("- {}", single_line(text, FALLBACK_LINE_CHARS)),
                        6,
                    );
                } else if message.role == Role::Assistant {
                    open_work = Some(single_line(text, FALLBACK_ENTRY_CHARS));
                }
            }
            MessageContent::Assistant {
                text, tool_calls, ..
            } => {
                if !text.trim().is_empty() {
                    open_work = Some(single_line(text, FALLBACK_ENTRY_CHARS));
                }
                for call in tool_calls {
                    if is_edit_tool(&call.name) {
                        push_bounded(
                            &mut files,
                            format!("- {} {}", call.name, tool_target(call)),
                            10,
                        );
                    } else if is_shell_tool(&call.name) {
                        if let Some(command) =
                            call.arguments.get("command").and_then(|v| v.as_str())
                        {
                            push_bounded(
                                &mut commands,
                                format!("- $ {}", single_line(command, FALLBACK_LINE_CHARS)),
                                8,
                            );
                        }
                    }
                }
            }
            MessageContent::ToolResult(result) => {
                let content = single_line(&result.content, FALLBACK_LINE_CHARS);
                if result.is_error {
                    push_bounded(&mut errors, format!("- {}: {content}", result.name), 8);
                } else if is_edit_tool(&result.name) {
                    push_bounded(&mut files, format!("- {} (ok): {content}", result.name), 10);
                } else if is_shell_tool(&result.name) {
                    push_bounded(&mut commands, format!("- {}: {content}", result.name), 8);
                }
            }
        }
    }

    let mut sections: Vec<(&str, Vec<String>)> = Vec::new();
    if let Some(goal) = goal {
        sections.push(("## Goal", vec![format!("- {goal}")]));
    }
    sections.push((
        "## Open work",
        vec![format!(
            "- {}",
            open_work.unwrap_or_else(|| {
                "Continue from the latest user request and conversation state.".into()
            })
        )],
    ));
    if let Some(summary) = previous_summary {
        sections.push(("## Previous summary", vec![format!("- {summary}")]));
    }
    for (title, entries) in [
        ("## User constraints", constraints),
        ("## Files and changes", files),
        ("## Commands and results", commands),
        ("## Errors and fixes", errors),
    ] {
        if !entries.is_empty() {
            sections.push((title, entries));
        }
    }

    let mut output = String::new();
    for (title, entries) in sections {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(title);
        output.push('\n');
        for entry in entries {
            output.push_str(&entry);
            output.push('\n');
        }
    }
    let output = output.trim_end().to_string();
    if output.len() <= FALLBACK_CHARS {
        return output;
    }
    let mut end = FALLBACK_CHARS;
    while end > 0 && !output.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[summary truncated at {FALLBACK_CHARS} bytes]",
        output[..end].trim_end()
    )
}

fn summary_body(text: &str) -> Option<&str> {
    let start = text.find("<conversation_summary>")? + "<conversation_summary>".len();
    let end = text[start..].find("</conversation_summary>")? + start;
    Some(text[start..end].trim())
}

fn push_bounded(entries: &mut Vec<String>, entry: String, limit: usize) {
    if entries.len() == limit {
        entries.remove(0);
    }
    entries.push(entry);
}

fn single_line(value: &str, limit: usize) -> String {
    let mut text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.len() > limit {
        let mut end = limit;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

fn tool_target(call: &crate::model::ToolCallContent) -> String {
    for key in ["path", "file_path", "filePath", "target_notebook"] {
        if let Some(value) = call.arguments.get(key).and_then(|value| value.as_str()) {
            return single_line(value, FALLBACK_LINE_CHARS);
        }
    }
    String::new()
}

fn is_edit_tool(name: &str) -> bool {
    matches!(
        normalized_tool_name(name).as_str(),
        "write" | "strreplace" | "editnotebook" | "patchedit" | "patcheditlines" | "patcheditspan"
    )
}

fn is_shell_tool(name: &str) -> bool {
    matches!(normalized_tool_name(name).as_str(), "shell" | "bash")
}

fn normalized_tool_name(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        project_messages, CheckpointId, ContentPart, ConversationId, ModelSpec, Origin, PromptSpec,
        Role, RunAction, RunId, RunKind, ToolCallContent, ToolResultContent,
    };

    fn prepared(context_window_tokens: u64) -> PreparedRun {
        let mut model = ModelSpec::new("model");
        model.context_window_tokens = Some(context_window_tokens);
        PreparedRun {
            run_id: RunId::new("run"),
            cursor_request_id: None,
            conversation_id: ConversationId::new("conversation"),
            kind: RunKind::Root,
            model,
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            initial_messages: Vec::new(),
            action: RunAction::Start,
            base_checkpoint_id: CheckpointId(1),
            hooks: Vec::new(),
        }
    }

    #[test]
    fn automatic_compaction_uses_the_default_percent_for_every_action() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let estimated = estimate_context_tokens(&prepared(1).prompt, &projected);
        // Smallest multiple-of-ten window whose 90% budget covers the estimate.
        let window = estimated.div_ceil(9) * 10;
        let mut prepared = prepared(window);
        assert!(context_budget(window, None) >= estimated);
        assert!(context_budget(window - 10, None) < estimated);

        assert!(!should_compact(&prepared, &projected, None));
        prepared.model.context_window_tokens = Some(window - 10);
        assert!(should_compact(&prepared, &projected, None));

        prepared.action = RunAction::Resume {
            pending_tool_round: None,
        };
        assert!(should_compact(&prepared, &projected, None));
    }

    #[test]
    fn the_default_percent_leaves_room_for_the_estimate_to_run_behind() {
        // Reproduces a conversation that wedged itself against a 1M window.
        // The anchor said 947,797 tokens, so a 90% budget of 900K found room
        // and let the request through. Anthropic counted 1,017,628 and
        // refused it, and every retry repeated the same arithmetic.
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "hello",
        )];
        let projected = project_messages(&messages).unwrap();
        let anchor = ContextUsageAnchor {
            context_input_tokens: 947_797,
            message_count: 1,
        };
        assert!(should_compact(
            &prepared(1_000_000),
            &projected,
            Some(anchor)
        ));
    }

    #[test]
    fn the_budget_scales_with_the_window_at_the_default_percent() {
        assert_eq!(context_budget(200_000, None), 180_000);
        assert_eq!(context_budget(1_000_000, None), 900_000);
        assert_eq!(context_budget(0, None), 0);
        assert_eq!(context_budget(1, None), 0);
    }

    #[test]
    fn a_configured_percent_is_a_percentage_of_the_window() {
        assert_eq!(context_budget(200_000, Some(50)), 100_000);
        assert_eq!(context_budget(200_000, Some(90)), 180_000);
        assert_eq!(context_budget(800_000, Some(75)), 600_000);
        assert_eq!(context_budget(1_000_000, Some(99)), 990_000);
    }

    #[test]
    fn provider_refusals_that_mean_the_prompt_did_not_fit_are_recognized() {
        assert!(is_context_overflow(
            "provider error: Anthropic 400 Bad Request: {\"type\":\"error\",\"error\":\
             {\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: \
             1017628 tokens > 1000000 maximum\"}}"
        ));
        assert!(is_context_overflow("model_context_window_exceeded"));
        assert!(is_context_overflow("context_length_exceeded"));
        assert!(is_context_overflow(
            "This model's maximum context length is 128000 tokens"
        ));

        // Unrelated failures must not trigger a compaction, which would
        // destroy history to fix something compaction cannot fix.
        assert!(!is_context_overflow("401 Unauthorized: invalid api key"));
        assert!(!is_context_overflow("429 Too Many Requests"));
        assert!(!is_context_overflow(
            "This model does not support assistant message prefill"
        ));
    }

    fn user(id: &str, text: &str) -> ProjectedMessage {
        ProjectedMessage {
            message_id: id.into(),
            role: Role::User,
            content: ProjectedContent::Parts(vec![ContentPart::Text { text: text.into() }]),
        }
    }

    fn assistant(id: &str, text: &str) -> ProjectedMessage {
        ProjectedMessage {
            message_id: id.into(),
            role: Role::Assistant,
            content: ProjectedContent::Assistant {
                text: text.into(),
                thinking: String::new(),
                replay_state: None,
                calls: Vec::new(),
            },
        }
    }

    #[test]
    fn precompact_hook_instructions_extend_the_instruction_message() {
        assert_eq!(instruction_text(None), INSTRUCTIONS);
        assert_eq!(instruction_text(Some("  ")), INSTRUCTIONS);
        let text = instruction_text(Some("Keep the API contract verbatim."));
        assert!(text.starts_with(INSTRUCTIONS));
        assert!(text.ends_with("Keep the API contract verbatim."));

        let history = vec![user("u1", "question"), assistant("a1", "answer")];
        let prepared = compaction_history(
            history,
            Some(200_000),
            Some("Keep the API contract verbatim."),
        );
        let ProjectedContent::Parts(parts) = &prepared.last().unwrap().content else {
            panic!("instruction message must be text");
        };
        let text = parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert!(text.contains("Keep the API contract verbatim."), "{text}");
    }

    #[test]
    fn compaction_history_always_ends_with_a_user_message() {
        // Providers reject an assistant-terminated history as a prefill, which
        // made every automatic compaction fall back to the truncated summary.
        let history = vec![user("u1", "question"), assistant("a1", "answer")];
        let prepared = compaction_history(history, Some(200_000), None);
        assert_eq!(prepared.last().unwrap().role, Role::User);
        assert_eq!(
            prepared.last().unwrap().message_id,
            "compaction:instruction"
        );

        // An already user-terminated history is left alone.
        let history = vec![assistant("a1", "answer"), user("u2", "next")];
        let prepared = compaction_history(history.clone(), Some(200_000), None);
        assert_eq!(prepared, history);
    }

    #[test]
    fn compaction_history_is_trimmed_to_fit_the_context_window() {
        // Compaction runs because the conversation is too large, so the
        // summarize call must not replay a prompt that is over the window.
        let big = "x".repeat(400_000);
        let history = vec![
            user("u1", &big),
            assistant("a1", &big),
            user("u2", &big),
            assistant("a2", "recent answer"),
        ];
        let window = 200_000;
        let prepared = compaction_history(history, Some(window), None);

        let budget = context_budget(window, None) - OUTPUT_TOKENS;
        assert!(estimate_projected_messages_tokens(&prepared) <= budget);
        assert_eq!(prepared.last().unwrap().role, Role::User);
        // The newest turn survives the trim and is never split.
        assert!(prepared.iter().any(|message| message.message_id == "u2"));
        assert!(prepared.iter().any(|message| message.message_id == "a2"));
        assert!(!prepared.iter().any(|message| message.message_id == "u1"));
    }

    #[test]
    fn compaction_history_keeps_the_newest_turn_even_when_it_is_over_budget() {
        // A history whose newest turn alone exceeds the budget is still sent
        // rather than trimmed to nothing: a summary of nothing would replace
        // the whole conversation.
        let history = vec![
            user("u1", "old"),
            assistant("a1", "old answer"),
            user("u2", &"x".repeat(400_000)),
            assistant("a2", "answer"),
        ];
        let prepared = compaction_history(history, Some(50_000), None);
        assert_eq!(prepared[0].message_id, "u2");
        assert_eq!(prepared.last().unwrap().role, Role::User);
    }

    #[test]
    fn compaction_history_without_a_context_window_is_untouched_apart_from_termination() {
        let history = vec![user("u1", "question"), assistant("a1", "answer")];
        let prepared = compaction_history(history.clone(), None, None);
        assert_eq!(prepared[..2], history[..]);
        assert_eq!(prepared.last().unwrap().role, Role::User);
    }

    #[test]
    fn provider_usage_anchor_only_estimates_messages_added_after_last_request() {
        let messages = vec![
            CanonicalMessage::text("old", Role::User, Origin::Runtime, "x".repeat(400_000)),
            CanonicalMessage::text("new", Role::User, Origin::Runtime, "short follow-up"),
        ];
        let projected = project_messages(&messages).unwrap();
        let anchor = ContextUsageAnchor {
            context_input_tokens: 103_904,
            message_count: 1,
        };
        let expected = 103_904 + estimate_projected_messages_tokens(&projected[1..]);

        assert_eq!(
            estimated_tokens(&prepared(200_000), &projected, Some(anchor)),
            expected
        );
        assert!(!should_compact(
            &prepared(200_000),
            &projected,
            Some(anchor)
        ));
    }

    #[test]
    fn provider_usage_anchor_triggers_after_new_messages_cross_budget() {
        let messages = vec![
            CanonicalMessage::text("old", Role::User, Origin::Runtime, "old"),
            CanonicalMessage::text("new", Role::User, Origin::Runtime, "x".repeat(80_000)),
        ];
        let projected = project_messages(&messages).unwrap();

        assert!(should_compact(
            &prepared(200_000),
            &projected,
            Some(ContextUsageAnchor {
                context_input_tokens: 180_000,
                message_count: 1,
            })
        ));
    }

    #[test]
    fn missing_anchor_uses_full_fallback() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let prepared = prepared(200_000);

        assert_eq!(
            estimated_tokens(&prepared, &projected, None),
            estimate_context_tokens(&prepared.prompt, &projected)
        );
    }

    #[test]
    fn invalid_anchor_message_count_uses_full_fallback() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let expected = estimate_context_tokens(&prepared(200_000).prompt, &projected);

        assert_eq!(
            estimated_tokens(
                &prepared(200_000),
                &projected,
                Some(ContextUsageAnchor {
                    context_input_tokens: 1,
                    message_count: 2,
                })
            ),
            expected
        );
    }

    #[test]
    fn compacted_history_is_validated_against_the_same_budget() {
        let messages = vec![CanonicalMessage::text(
            "user",
            Role::User,
            Origin::Runtime,
            "x".repeat(40_000),
        )];
        let projected = project_messages(&messages).unwrap();
        let estimated = estimate_context_tokens(&prepared(1).prompt, &projected);
        let window = estimated.div_ceil(9) * 10;
        assert!(context_budget(window, None) >= estimated);
        assert!(context_budget(window - 10, None) < estimated);

        assert_eq!(
            validate_compacted(&prepared(window), &projected),
            Ok(estimated)
        );
        assert!(validate_compacted(&prepared(window - 10), &projected)
            .unwrap_err()
            .contains("context overflow after compaction"));
    }

    fn assistant_with_call(
        text: &str,
        name: &str,
        arguments: serde_json::Value,
    ) -> CanonicalMessage {
        CanonicalMessage {
            message_id: format!("assistant:{name}"),
            role: Role::Assistant,
            origin: Origin::Assistant,
            content: MessageContent::Assistant {
                text: text.into(),
                thinking: String::new(),
                tool_round_id: None,
                replay_state: None,
                tool_calls: vec![ToolCallContent {
                    index: 0,
                    call_id: format!("call:{name}"),
                    name: name.into(),
                    arguments,
                }],
            },
            runtime_event_id: None,
        }
    }

    fn tool_result(name: &str, content: &str, is_error: bool) -> CanonicalMessage {
        CanonicalMessage {
            message_id: format!("result:{name}"),
            role: Role::Tool,
            origin: Origin::Tool,
            content: MessageContent::ToolResult(ToolResultContent {
                call_id: format!("call:{name}"),
                name: name.into(),
                content: content.into(),
                is_error,
                image: None,
                provider_parts: Vec::new(),
            }),
            runtime_event_id: None,
        }
    }

    #[test]
    fn fallback_summary_keeps_durable_facts_readable() {
        let messages = vec![
            CanonicalMessage::text(
                "u1",
                Role::User,
                Origin::Runtime,
                "Fix the failing build in /repo/src/main.rs and keep the CLI stable.",
            ),
            assistant_with_call(
                "Editing the entry point.",
                "Write",
                serde_json::json!({"path": "/repo/src/main.rs"}),
            ),
            assistant_with_call(
                "Running the test suite.",
                "Shell",
                serde_json::json!({"command": "cargo test --workspace"}),
            ),
            tool_result(
                "Shell",
                "error[E0425]: cannot find value `config` in this scope",
                true,
            ),
            CanonicalMessage::text(
                "a2",
                Role::Assistant,
                Origin::Assistant,
                "Next: fix the missing config import and rerun the tests.",
            ),
        ];

        let summary = fallback_summary(&messages);

        assert!(summary.starts_with("## Goal"));
        assert!(summary.contains("/repo/src/main.rs"));
        assert!(summary.contains("## Open work"));
        assert!(summary.contains("fix the missing config import"));
        assert!(summary.contains("## Files and changes"));
        assert!(summary.contains("## Commands and results"));
        assert!(summary.contains("cargo test --workspace"));
        assert!(summary.contains("## Errors and fixes"));
        assert!(summary.contains("E0425"));
        assert!(!summary.contains("\"message_id\""));
        assert!(!summary.contains("{\""));
    }

    #[test]
    fn fallback_summary_carries_a_previous_summary_forward() {
        let messages = vec![
            CanonicalMessage::text(
                "u1",
                Role::User,
                Origin::Runtime,
                "<conversation_summary>\n## Goal\nOld goal\n</conversation_summary>",
            ),
            CanonicalMessage::text("u2", Role::User, Origin::Runtime, "New request"),
        ];

        let summary = fallback_summary(&messages);

        assert!(summary.contains("## Previous summary"));
        assert!(summary.contains("Old goal"));
        assert!(summary.contains("## Open work"));
    }

    #[test]
    fn only_structured_summaries_are_reported_as_structured() {
        let good = "## Goal\nShip the parser with backward-compatible output.\n\n## Open work\nRun the failing parser test and fix the remaining mismatch.";
        assert!(summary_has_structure(good));
        assert!(!summary_has_structure(
            "A prose summary without durable sections."
        ));
        assert!(!summary_has_structure("## Goal\nToo short."));
        assert!(!summary_has_structure("## Goal\nSome work is still pending but the section heading is missing from the open work part of this summary."));
    }

    #[test]
    fn compaction_instructions_and_manual_prompt_share_one_source() {
        assert!(INSTRUCTIONS.contains("## Goal"));
        assert!(INSTRUCTIONS.contains("## Open work"));
        assert!(INSTRUCTIONS.contains("<conversation_summary>"));
    }
}
