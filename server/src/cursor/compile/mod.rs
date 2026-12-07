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
pub use run::*;
