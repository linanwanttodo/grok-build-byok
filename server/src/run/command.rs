//! Defines Run commands and their explicit delivery results.

use tokio::sync::oneshot;

use crate::model::{CanonicalMessage, ToolResult};

use super::HookId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandResult {
    Applied,
    Duplicate,
    RunClosing,
    RunEnded,
    StaleTarget,
}

#[derive(Debug)]
pub struct MessageBatch {
    pub event_id: String,
    pub messages: Vec<CanonicalMessage>,
    pub result: oneshot::Sender<CommandResult>,
}

impl MessageBatch {
    pub fn complete(self, result: CommandResult) {
        let _ = self.result.send(result);
    }
}

/// What the client answered for one hook request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookResponse {
    Stop {
        followup_message: Option<String>,
    },
    PreCompact {
        user_message: Option<String>,
    },
    PreToolUse {
        permission: Option<String>,
        user_message: Option<String>,
        agent_message: Option<String>,
        updated_input: Option<String>,
        additional_context: Option<String>,
    },
}

#[derive(Debug)]
pub struct HookResult {
    pub hook: HookId,
    pub response: Option<HookResponse>,
}

#[derive(Debug)]
pub enum RunCommand {
    ToolResult(ToolResult),
    HookResult(HookResult),
    InsertMessages(MessageBatch),
    BreakMessages(MessageBatch),
    Cancel,
}
