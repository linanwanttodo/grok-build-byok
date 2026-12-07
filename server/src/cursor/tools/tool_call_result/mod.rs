//! Converts completed Tool work into canonical Tool results.
mod exec;
mod gate;

/// Applies the model-visible size gate and the untrusted fence to a completed
/// tool call. Exposed so behavior tests drive the same path the runtime does.
pub fn gate_completion(tool_name: &str, tool: &mut pb::tool_call::Tool, content: &mut String) {
    gate::tool_completion(tool_name, tool, content);
}
mod goal;
mod interaction;
mod local;
mod mcp;
mod mcp_state;
mod search;

use std::sync::Arc;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::{
    cursor::protocol::proto::agent::v1 as pb,
    model::{ToolCall, ToolImageReference, ToolResult},
    store::BlobId,
    Error, Result,
};

use super::runtime::now_ms;

/// Hook output is user-authored but can be large; keep it bounded like any
/// other tool result.
const MAX_HOOK_CONTEXT_CHARS: usize = 4_000;

pub(crate) use exec::{edit_failure, from_exec};
pub(crate) use interaction::{complete_web_fetch, complete_web_search, from_interaction};
pub(crate) use local::{local, project_todo_completion, subagents_disabled, todo_items};
pub(crate) use mcp::failure as mcp_failure;
pub(crate) use search::complete as semble;

#[derive(Clone, Debug)]
pub struct ToolCompletion {
    result: ToolResult,
    tool_call: pb::ToolCall,
    read_image: Option<ReadImage>,
    edit_snapshot: Option<Arc<EditSnapshot>>,
}

#[derive(Debug)]
pub(crate) struct EditSnapshot {
    pub(crate) path: String,
    pub(crate) before: String,
    pub(crate) after: String,
}

impl EditSnapshot {
    fn from_tool(tool: &pb::tool_call::Tool) -> Option<Self> {
        let pb::tool_call::Tool::EditToolCall(edit) = tool else {
            return None;
        };
        let pb::edit_result::Result::Success(success) = edit.result.as_ref()?.result.as_ref()?
        else {
            return None;
        };
        Some(Self {
            path: success.path.clone(),
            before: success.before_full_file_content.clone()?,
            after: success.after_full_file_content.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ReadImage {
    pub(crate) data: Vec<u8>,
    pub(crate) mime_type: String,
    pub(crate) path: String,
}

impl ToolCompletion {
    pub fn result(&self) -> &ToolResult {
        &self.result
    }

    pub fn tool_call(&self) -> &pb::ToolCall {
        &self.tool_call
    }

    pub(super) fn with_read_image(mut self, image: Option<ReadImage>) -> Self {
        self.read_image = image;
        self
    }

    pub(crate) fn edit_snapshot(&self) -> Option<&Arc<EditSnapshot>> {
        self.edit_snapshot.as_ref()
    }

    pub(crate) fn take_read_image(&mut self) -> Option<ReadImage> {
        self.read_image.take()
    }

    pub(crate) fn persist_read_image(&mut self, blob_id: &BlobId, image: &ReadImage) -> Result<()> {
        self.result.content = format!("Read image file: {}", image.path);
        self.result.image = Some(ToolImageReference {
            blob_id: blob_id.to_base64(),
            mime_type: image.mime_type.clone(),
            path: image.path.clone(),
        });
        let Some(pb::tool_call::Tool::ReadToolCall(call)) = self.tool_call.tool.as_mut() else {
            return Err(Error::Protocol(
                "Read image completion has no Read tool state".into(),
            ));
        };
        let Some(pb::read_tool_result::Result::Success(success)) = call
            .result
            .as_mut()
            .and_then(|result| result.result.as_mut())
        else {
            return Err(Error::Protocol(
                "Read image completion has no success state".into(),
            ));
        };
        success.output = Some(pb::read_tool_success::Output::DataBlobId(
            blob_id.as_bytes().to_vec(),
        ));
        Ok(())
    }

    pub(crate) fn new(
        call: &ToolCall,
        started_at_ms: u64,
        mut result: ToolResult,
        mut tool: pb::tool_call::Tool,
    ) -> Self {
        // File review needs the complete snapshots, independently of the
        // bounded tool result used by history and provider projections.
        let edit_snapshot = EditSnapshot::from_tool(&tool).map(Arc::new);
        // Apply the model-visible size gate once, at the tool completion
        // boundary. Canonical history and every provider projection then
        // carry the same bounded result without reprocessing it.
        gate::tool_completion(&call.name, &mut tool, &mut result.content);
        Self {
            result,
            tool_call: pb::ToolCall {
                tool_call_id: Some(call.call_id.clone()),
                started_at_ms: Some(started_at_ms),
                completed_at_ms: Some(now_ms()),
                tool: Some(tool),
                hook_additional_contexts: Vec::new(),
            },
            read_image: None,
            edit_snapshot,
        }
    }

    /// Attaches the hook contexts Cursor produced for this tool call.
    ///
    /// Hooks are user scripts the client runs around a tool call; their output
    /// is part of what the model should see, so it is appended to the bounded
    /// result and also kept on the wire tool call for the UI.
    pub(crate) fn apply_hook_contexts(&mut self, contexts: &[pb::HookAdditionalContext]) {
        if contexts.is_empty() {
            return;
        }
        let mut appended = String::new();
        for context in contexts {
            let content = context.content.trim();
            if content.is_empty() {
                continue;
            }
            let event = context.hook_event_name.trim();
            let event = if event.is_empty() { "hook" } else { event };
            let mut content = content.to_string();
            if content.chars().count() > MAX_HOOK_CONTEXT_CHARS {
                content = content
                    .chars()
                    .take(MAX_HOOK_CONTEXT_CHARS)
                    .collect::<String>()
                    + "...";
            }
            appended.push_str(&format!(
                "\n\n<hook_context event=\"{}\">\n{}\n</hook_context>",
                event.replace('"', ""),
                content
            ));
        }
        if appended.is_empty() {
            return;
        }
        self.result.content.push_str(&appended);
        self.tool_call.hook_additional_contexts = contexts.to_vec();
    }

    pub(super) fn from_rendered(
        call: &ToolCall,
        started_at_ms: u64,
        output: String,
        is_error: bool,
        rendered: pb::ToolCall,
    ) -> Result<Self> {
        let tool = rendered.tool.ok_or_else(|| {
            Error::Protocol(format!("tool {} has no Cursor representation", call.name))
        })?;
        Ok(Self::new(
            call,
            started_at_ms,
            ToolResult {
                call_id: call.call_id.clone(),
                content: output,
                is_error,
                image: None,
            },
            tool,
        ))
    }
}

#[derive(Clone)]
pub struct ToolResultSender(mpsc::UnboundedSender<Result<ToolCompletion>>);
pub struct ToolResultReceiver(mpsc::UnboundedReceiver<Result<ToolCompletion>>);

pub fn tool_result_channel() -> (ToolResultSender, ToolResultReceiver) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (ToolResultSender(sender), ToolResultReceiver(receiver))
}

impl ToolResultSender {
    pub fn send(&self, result: ToolCompletion) {
        let _ = self.0.send(Ok(result));
    }

    pub fn send_error(&self, error: Error) {
        let _ = self.0.send(Err(error));
    }
}

impl ToolResultReceiver {
    pub async fn recv(&mut self) -> Option<Result<ToolCompletion>> {
        self.0.recv().await
    }
}

pub(super) fn prost_json(value: &prost_types::Value) -> Value {
    use prost_types::value::Kind;
    match value.kind.as_ref() {
        None | Some(Kind::NullValue(_)) => Value::Null,
        Some(Kind::NumberValue(value)) => serde_json::Number::from_f64(*value)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        Some(Kind::StringValue(value)) => Value::String(value.clone()),
        Some(Kind::BoolValue(value)) => Value::Bool(*value),
        Some(Kind::StructValue(value)) => Value::Object(
            value
                .fields
                .iter()
                .map(|(key, value)| (key.clone(), prost_json(value)))
                .collect(),
        ),
        Some(Kind::ListValue(value)) => Value::Array(value.values.iter().map(prost_json).collect()),
    }
}

#[cfg(test)]
mod hook_context_tests {
    use super::*;

    fn shell_completion() -> ToolCompletion {
        let call = ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-1".into(),
            name: "Shell".into(),
            arguments_text: r#"{"command":"cargo test"}"#.into(),
            arguments: serde_json::json!({"command": "cargo test"}),
            argument_error: None,
        };
        ToolCompletion::new(
            &call,
            1,
            crate::model::ToolResult {
                call_id: "call-1".into(),
                content: "test result: ok".into(),
                is_error: false,
                image: None,
            },
            pb::tool_call::Tool::ShellToolCall(pb::ShellToolCall::default()),
        )
    }

    #[test]
    fn hook_output_reaches_the_model_visible_result() {
        let mut completion = shell_completion();
        completion.apply_hook_contexts(&[pb::HookAdditionalContext {
            hook_event_name: "PostToolUse".into(),
            content: "lint: 2 warnings in src/lib.rs".into(),
        }]);

        let content = &completion.result().content;
        assert!(content.starts_with("test result: ok"), "{content}");
        assert!(
            content.contains("<hook_context event=\"PostToolUse\">"),
            "{content}"
        );
        assert!(content.contains("2 warnings"), "{content}");
        assert_eq!(
            completion.tool_call().hook_additional_contexts.len(),
            1,
            "the wire tool call keeps the hook context for the UI"
        );
    }

    #[test]
    fn empty_hook_output_is_ignored() {
        let mut completion = shell_completion();
        completion.apply_hook_contexts(&[pb::HookAdditionalContext {
            hook_event_name: "PostToolUse".into(),
            content: "   ".into(),
        }]);
        assert_eq!(completion.result().content, "test result: ok");
        assert!(completion.tool_call().hook_additional_contexts.is_empty());
    }

    #[test]
    fn oversized_hook_output_is_bounded() {
        let mut completion = shell_completion();
        completion.apply_hook_contexts(&[pb::HookAdditionalContext {
            hook_event_name: "PostToolUse".into(),
            content: "x".repeat(10_000),
        }]);
        assert!(
            completion.result().content.len() < 6_000,
            "hook output must be bounded: {}",
            completion.result().content.len()
        );
    }
}

#[cfg(test)]
mod edit_snapshot_tests {
    use super::*;

    fn edit_tool(before: Option<&str>, after: &str) -> pb::tool_call::Tool {
        pb::tool_call::Tool::EditToolCall(pb::EditToolCall {
            args: None,
            result: Some(pb::EditResult {
                result: Some(pb::edit_result::Result::Success(pb::EditSuccess {
                    path: "/workspace/file.rs".into(),
                    lines_added: None,
                    lines_removed: None,
                    diff_string: None,
                    before_full_file_content: before.map(str::to_owned),
                    after_full_file_content: after.into(),
                    message: None,
                })),
            }),
        })
    }

    #[test]
    fn successful_edit_keeps_complete_before_and_after_snapshots() {
        let snapshot = EditSnapshot::from_tool(&edit_tool(Some("old"), "new")).unwrap();
        assert_eq!(snapshot.path, "/workspace/file.rs");
        assert_eq!(snapshot.before, "old");
        assert_eq!(snapshot.after, "new");
    }

    #[test]
    fn missing_before_content_is_not_a_review_snapshot() {
        assert!(EditSnapshot::from_tool(&edit_tool(None, "new")).is_none());
    }
}
