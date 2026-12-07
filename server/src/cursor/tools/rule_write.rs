//! The RuleWrite tool: the agent persists what it learned into user rules.
//!
//! Cursor's durable memory is its rule set. This tool writes into that same
//! local markdown store, so a fact the agent records is injected into the
//! request context of later turns exactly like a rule the user wrote by hand.

use std::path::Path;

use crate::{
    cursor::protocol::proto::agent::v1 as pb,
    cursor::services::knowledge::{RuleRecord, RuleStore, LOCAL_ID_PREFIX},
    model::{ToolCall, ToolResult},
    Error, Result,
};

use super::{codec, runtime::now_ms, tool_call_result::ToolCompletion};

/// The MCP-shaped provider used to render the tool in the Cursor client.
const RULE_PROVIDER: &str = "cursor-byok-rules";
const MAX_RULE_CHARS: usize = 8_000;

/// How a rule applies, mirroring the four Cursor rule shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuleScope {
    /// Loaded into every turn of this workspace.
    Always,
    /// Loaded when the current turn touches a matching path.
    Globbed,
    /// Listed with a description; the agent reads the file when it matches.
    OnDemand,
    /// Only applied when the user attaches it.
    Manual,
}

impl RuleScope {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "always" | "alwaysapply" | "always_apply" => Ok(Self::Always),
            "glob" | "globbed" | "file" | "files" => Ok(Self::Globbed),
            "ondemand" | "on_demand" | "agent" | "agentfetched" | "described" => Ok(Self::OnDemand),
            "manual" | "manuallyattached" => Ok(Self::Manual),
            other => Err(Error::Protocol(format!(
                "Rule scope must be always, glob, on_demand or manual, got: {other}"
            ))),
        }
    }
}

pub(crate) struct RuleWriteRequest {
    pub action: RuleAction,
    pub scope: RuleScope,
    pub title: String,
    pub content: String,
    pub globs: Vec<String>,
    pub id: Option<String>,
}

pub(crate) enum RuleAction {
    /// Creates a rule, or updates it when the title already exists.
    Save,
    /// Removes a rule by id.
    Delete,
    /// Lists the stored rules.
    List,
}

pub(crate) fn parse(call: &ToolCall) -> Result<RuleWriteRequest> {
    let action = match call
        .arguments
        .get("action")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("save")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "save" | "write" | "create" | "update" => RuleAction::Save,
        "delete" | "remove" | "forget" => RuleAction::Delete,
        "list" | "read" | "show" => RuleAction::List,
        other => {
            return Err(Error::Protocol(format!(
                "RuleWrite action must be save, delete or list, got: {other}"
            )))
        }
    };
    let scope = RuleScope::parse(
        call.arguments
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("always"),
    )?;
    let title = call
        .arguments
        .get("title")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let content = call
        .arguments
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let globs = call
        .arguments
        .get("globs")
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str())
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let id = call
        .arguments
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    Ok(RuleWriteRequest {
        action,
        scope,
        title,
        content,
        globs,
        id,
    })
}

/// Builds the markdown body of a rule, with the frontmatter that decides how
/// the rule is applied.
pub(crate) fn render_rule(
    scope: RuleScope,
    title: &str,
    content: &str,
    globs: &[String],
) -> String {
    let mut frontmatter = String::from("---\n");
    if !title.trim().is_empty() {
        frontmatter.push_str(&format!("description: {}\n", title.trim()));
    }
    match scope {
        RuleScope::Always => frontmatter.push_str("alwaysApply: true\n"),
        RuleScope::Globbed => {
            frontmatter.push_str(&format!("globs:\n{}", globs_yaml(globs)));
        }
        RuleScope::OnDemand => {}
        RuleScope::Manual => frontmatter.push_str("alwaysApply: false\n"),
    }
    frontmatter.push_str("---\n");
    format!("{frontmatter}\n{}\n", content.trim())
}

fn globs_yaml(globs: &[String]) -> String {
    if globs.is_empty() {
        return "  - \"**/*\"\n".to_string();
    }
    globs
        .iter()
        .map(|glob| format!("  - \"{}\"\n", glob.replace('"', "\\\"")))
        .collect()
}

/// A stable id for a rule title, so saving the same title twice updates the
/// same rule instead of creating a duplicate.
fn rule_id(title: &str) -> String {
    let slug: String = title
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .take(48)
        .collect::<String>()
        .to_ascii_lowercase();
    let slug = if slug.is_empty() {
        "rule".to_string()
    } else {
        slug
    };
    format!("{LOCAL_ID_PREFIX}{slug}")
}

pub fn execute(root: &Path, call: &ToolCall) -> Result<ToolCompletion> {
    let request = parse(call)?;
    let store = RuleStore::open(root.to_path_buf())?;
    let (output, is_error) = match request.action {
        RuleAction::List => match store.list() {
            Ok(records) => {
                if records.is_empty() {
                    ("No rules stored yet.".to_string(), false)
                } else {
                    let lines = records
                        .iter()
                        .map(|record| {
                            format!(
                                "- {} ({}): {}",
                                record.id,
                                record.title,
                                first_line(&record.knowledge)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    (lines, false)
                }
            }
            Err(error) => (error.to_string(), true),
        },
        RuleAction::Delete => {
            let Some(id) = request.id.clone() else {
                return Ok(render(
                    call,
                    "Call RuleWrite with action \"delete\" and the id of the rule to remove."
                        .to_string(),
                    true,
                ));
            };

            match store.get(&id) {
                Ok(Some(record)) => match store.remove(&id) {
                    Ok(()) => {
                        let _ = store.record_remove(&id);
                        (format!("Removed rule {id} ({}).", record.title), false)
                    }
                    Err(error) => (error.to_string(), true),
                },
                Ok(None) => (format!("No rule with id {id}."), true),
                Err(error) => (error.to_string(), true),
            }
        }
        RuleAction::Save => {
            if request.title.trim().is_empty() {
                (
                    "Call RuleWrite with action \"save\" and a title naming the rule.".to_string(),
                    true,
                )
            } else if request.content.trim().is_empty() {
                (
                    "Call RuleWrite with action \"save\" and the content of the rule.".to_string(),
                    true,
                )
            } else if request.content.chars().count() > MAX_RULE_CHARS {
                (
                    format!(
                        "The rule content is longer than {MAX_RULE_CHARS} characters; keep it short."
                    ),
                    true,
                )
            } else if request.scope == RuleScope::Globbed && request.globs.is_empty() {
                (
                    "Call RuleWrite with scope \"glob\" and the globs that trigger the rule."
                        .to_string(),
                    true,
                )
            } else {
                let id = rule_id(&request.title);
                let knowledge = render_rule(
                    request.scope,
                    &request.title,
                    &request.content,
                    &request.globs,
                );
                let existed = store.get(&id).ok().flatten().is_some();
                let record = RuleRecord {
                    id: id.clone(),
                    knowledge,
                    title: request.title.clone(),
                    created_at: now_iso(),
                    is_generated: false,
                    git_origin: String::new(),
                };
                match store.upsert(&record) {
                    Ok(()) => {
                        let _ = if existed {
                            store.record_update(&id)
                        } else {
                            store.record_add(&id)
                        };
                        (
                            format!(
                                "{} rule {id} ({}). It is applied in later turns of this workspace.",
                                if existed { "Updated" } else { "Saved" },
                                request.title
                            ),
                            false,
                        )
                    }
                    Err(error) => (error.to_string(), true),
                }
            }
        }
    };
    Ok(render(call, output, is_error))
}

fn first_line(knowledge: &str) -> String {
    let line = knowledge
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("---"))
        .unwrap_or("");
    let mut text = line.to_string();
    if text.chars().count() > 120 {
        text = text.chars().take(120).collect::<String>() + "...";
    }
    text
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn render(call: &ToolCall, output: String, is_error: bool) -> ToolCompletion {
    let arguments = call
        .arguments
        .as_object()
        .map(codec::json_object_to_prost)
        .unwrap_or_default();
    let result = if is_error {
        pb::mcp_tool_result::Result::Error(pb::McpToolError {
            error: output.clone(),
            read_tool_def_reminder: String::new(),
        })
    } else {
        pb::mcp_tool_result::Result::Success(pb::McpSuccess {
            content: vec![pb::McpToolResultContentItem {
                content: Some(pb::mcp_tool_result_content_item::Content::Text(
                    pb::McpTextContent {
                        text: output.clone(),
                        output_location: None,
                    },
                )),
            }],
            is_error: false,
            structured_content: None,
        })
    };
    ToolCompletion::new(
        call,
        now_ms(),
        ToolResult {
            call_id: call.call_id.clone(),
            content: output,
            is_error,
            image: None,
        },
        pb::tool_call::Tool::McpToolCall(pb::McpToolCall {
            args: Some(pb::McpArgs {
                name: call.name.clone(),
                args: arguments,
                tool_call_id: call.call_id.clone(),
                provider_identifier: RULE_PROVIDER.into(),
                tool_name: call.name.clone(),
                server_identifier: RULE_PROVIDER.into(),
                ..Default::default()
            }),
            result: Some(pb::McpToolResult {
                result: Some(result),
            }),
            description: Some("Cursor user rule".into()),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-1".into(),
            name: "RuleWrite".into(),
            arguments_text: arguments.to_string(),
            arguments,
            argument_error: None,
        }
    }

    #[test]
    fn an_always_rule_carries_the_frontmatter_that_makes_it_load_everywhere() {
        let body = render_rule(RuleScope::Always, "Build", "Run cargo test.", &[]);
        assert!(body.contains("alwaysApply: true"), "{body}");
        assert!(body.contains("description: Build"), "{body}");
        assert!(body.contains("Run cargo test."), "{body}");
    }

    #[test]
    fn a_glob_rule_carries_its_globs_and_an_on_demand_rule_carries_only_a_description() {
        let glob = render_rule(
            RuleScope::Globbed,
            "Rust conventions",
            "Use anyhow for errors.",
            &["**/*.rs".to_string()],
        );
        assert!(glob.contains("globs:"), "{glob}");
        assert!(glob.contains("- \"**/*.rs\""), "{glob}");

        let on_demand = render_rule(RuleScope::OnDemand, "Deploy notes", "Steps to deploy.", &[]);
        assert!(
            on_demand.contains("description: Deploy notes"),
            "{on_demand}"
        );
        assert!(!on_demand.contains("alwaysApply"), "{on_demand}");
    }

    #[test]
    fn the_same_title_updates_one_rule() {
        let directory = tempfile::tempdir().unwrap();
        let first = call(serde_json::json!({
            "action": "save",
            "title": "Build command",
            "content": "Run cargo test."
        }));
        let completion = execute(directory.path(), &first).unwrap();
        assert!(!completion.result().is_error);
        assert!(
            completion.result().content.contains("Saved rule"),
            "{:?}",
            completion.result().content
        );

        let second = call(serde_json::json!({
            "action": "save",
            "title": "Build command",
            "content": "Run cargo test --workspace."
        }));
        let completion = execute(directory.path(), &second).unwrap();
        assert!(
            completion.result().content.contains("Updated rule"),
            "{:?}",
            completion.result().content
        );

        let store = RuleStore::open(directory.path().to_path_buf()).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn a_saved_rule_is_readable_and_removable() {
        let directory = tempfile::tempdir().unwrap();
        let save = call(serde_json::json!({
            "action": "save",
            "title": "Prefer Rust",
            "content": "This project is written in Rust."
        }));
        execute(directory.path(), &save).unwrap();

        let list = call(serde_json::json!({"action": "list"}));
        let completion = execute(directory.path(), &list).unwrap();
        assert!(
            completion.result().content.contains("Prefer Rust"),
            "{:?}",
            completion.result().content
        );

        let store = RuleStore::open(directory.path().to_path_buf()).unwrap();
        let id = store.list().unwrap()[0].id.clone();
        let delete = call(serde_json::json!({"action": "delete", "id": id}));
        let completion = execute(directory.path(), &delete).unwrap();
        assert!(
            completion.result().content.contains("Removed rule"),
            "{:?}",
            completion.result().content
        );
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn invalid_requests_explain_what_is_missing() {
        let directory = tempfile::tempdir().unwrap();

        let no_title = call(serde_json::json!({"action": "save", "content": "x"}));
        let completion = execute(directory.path(), &no_title).unwrap();
        assert!(completion.result().is_error);
        assert!(
            completion.result().content.contains("title"),
            "{:?}",
            completion.result().content
        );

        let no_content = call(serde_json::json!({"action": "save", "title": "T"}));
        let completion = execute(directory.path(), &no_content).unwrap();
        assert!(completion.result().is_error);
        assert!(
            completion.result().content.contains("content"),
            "{:?}",
            completion.result().content
        );

        let no_globs = call(serde_json::json!({
            "action": "save",
            "scope": "glob",
            "title": "T",
            "content": "x"
        }));
        let completion = execute(directory.path(), &no_globs).unwrap();
        assert!(completion.result().is_error);
        assert!(
            completion.result().content.contains("globs"),
            "{:?}",
            completion.result().content
        );

        let bad_scope = call(serde_json::json!({
            "action": "save",
            "scope": "sometimes",
            "title": "T",
            "content": "x"
        }));
        assert!(execute(directory.path(), &bad_scope).is_err());
    }
}
