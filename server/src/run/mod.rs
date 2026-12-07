//! Exposes the provider-independent Agent Run loop.

mod command;
mod compaction;
mod engine;
mod event;
mod governor;
mod handle;
mod history;
mod messages;
mod model_cycle;
mod model_retry;
mod port;
mod tool_round;

pub use command::*;
pub use engine::*;
pub use event::*;
pub use governor::RunMetrics;
pub use handle::*;
pub use model_cycle::*;
pub use port::*;

/// Deterministic compaction fallback, exposed for behavior tests.
pub fn fallback_summary_for_test(messages: &[crate::model::CanonicalMessage]) -> String {
    compaction::fallback_summary(messages)
}
