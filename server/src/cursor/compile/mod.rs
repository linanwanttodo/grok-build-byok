//! Compiles Cursor requests and actions into provider-independent Run inputs.

mod action;
mod break_messages;
mod context;
mod globs;
mod images;
mod insert_messages;
mod model;
pub mod policy;
mod rules;
mod run;
mod skills;
#[cfg(test)]
mod testing;
mod turn;

pub use action::*;
pub(crate) use break_messages::{
    compile_injection, compile_user_message_action, user_message_id, RuntimeAction,
};
pub use context::merge_local_rules;

/// Compiles the request context with the section budgets applied, exposed for
/// behavior tests.
pub fn compile_context_public(
    context: &crate::cursor::protocol::proto::agent::v1::RequestContext,
    today: &str,
    context_window_tokens: Option<u64>,
) -> String {
    context::compile_context(context, today, context_window_tokens)
}
pub use run::*;
