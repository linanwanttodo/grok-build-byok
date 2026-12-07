//! Guards one Run against unproductive tool loops and runaway budgets.
//!
//! The governor never rewrites committed history. Reminders are appended to
//! the tool result content once, at commit time, so the provider-visible
//! prefix stays append-only. Repeated identical *failing* calls terminate the
//! run with a readable reason instead of burning budget forever.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use crate::model::{ToolCall, ToolResult};

/// Identical failing results tolerated before the run is stopped.
const REPEAT_FAILURE_LIMIT: u32 = 3;
/// Identical failing results tolerated before a reminder is appended.
const REPEAT_REMINDER_AT: u32 = 2;
/// Identical successful results tolerated before a reminder is appended.
const IDLE_SUCCESS_REMINDER_AT: u32 = 4;
/// Verification reminders appended before an unverified final answer is accepted.
const MAX_VERIFICATION_REMINDERS: u32 = 2;

const FINGERPRINT_CONTENT_CHARS: usize = 512;
const MAX_TOOL_ROUNDS: u32 = 256;
const MAX_MODEL_CYCLES: u32 = 512;
const MAX_WALL_TIME: Duration = Duration::from_secs(6 * 60 * 60);

const REPEAT_FAILURE_REMINDER: &str = "<system_reminder>This exact tool call already failed with the same result. Do not repeat it unchanged: change the approach, gather different context, or report the blocker to the user.</system_reminder>";
const IDLE_SUCCESS_REMINDER: &str = "<system_reminder>This exact tool call already returned the same result. Do not repeat it unchanged; continue with the next step or change the approach.</system_reminder>";
const VERIFICATION_REMINDER: &str = "<system_reminder>You changed files but have not verified the changes. Run ReadLints on the edited paths and the project's build or test commands before finishing. If verification is impossible, say so in your final answer.</system_reminder>";

/// Keywords that mark a Shell call as a verification command. Heuristic on
/// purpose: a false positive only resets the reminder counter early.
const VERIFICATION_COMMAND_KEYWORDS: [&str; 12] = [
    "test",
    "lint",
    "build",
    "check",
    "typecheck",
    "clippy",
    "fmt",
    "pytest",
    "jest",
    "mvn",
    "gradle",
    "cargo",
];

#[derive(Clone, Copy, Debug)]
pub(super) struct GovernorLimits {
    pub max_tool_rounds: u32,
    pub max_model_cycles: u32,
    pub max_wall_time: Duration,
}

impl Default for GovernorLimits {
    fn default() -> Self {
        Self {
            max_tool_rounds: MAX_TOOL_ROUNDS,
            max_model_cycles: MAX_MODEL_CYCLES,
            max_wall_time: MAX_WALL_TIME,
        }
    }
}

pub(super) struct RunGovernor {
    limits: GovernorLimits,
    started_at: Instant,
    model_cycles: u32,
    tool_rounds: u32,
    results: HashMap<u64, u32>,
    edits_since_verification: u32,
    completion_reminders_sent: u32,
    /// The last verification command that failed, as a short label.
    last_failed_verification: Option<String>,
    /// Whether a PostToolUse hook reported a problem on the last edit.
    hook_reported_problem: bool,
    /// Todo items still open, keyed by id.
    todos: std::collections::HashMap<String, String>,
    reminders: u32,
    compactions: u32,
    model_retries: u32,
}

/// The part of the governor's state worth persisting on the Run row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunMetrics {
    pub tool_rounds: u32,
    pub model_cycles: u32,
    pub compactions: u32,
    pub model_retries: u32,
    pub governor_events: u32,
}

impl RunGovernor {
    pub(super) fn new(limits: GovernorLimits) -> Self {
        Self {
            limits,
            started_at: Instant::now(),
            model_cycles: 0,
            tool_rounds: 0,
            results: HashMap::new(),
            edits_since_verification: 0,
            completion_reminders_sent: 0,
            last_failed_verification: None,
            hook_reported_problem: false,
            todos: std::collections::HashMap::new(),
            reminders: 0,
            compactions: 0,
            model_retries: 0,
        }
    }

    pub(super) fn begin_model_cycle(&mut self) -> Result<(), String> {
        self.model_cycles += 1;
        self.check_deadline()?;
        if self.model_cycles > self.limits.max_model_cycles {
            return Err(format!(
                "Run stopped by the loop governor: {} model cycles exceed the budget of {}",
                self.model_cycles, self.limits.max_model_cycles
            ));
        }
        Ok(())
    }

    pub(super) fn begin_tool_round(&mut self) -> Result<(), String> {
        self.tool_rounds += 1;
        self.check_deadline()?;
        if self.tool_rounds > self.limits.max_tool_rounds {
            return Err(format!(
                "Run stopped by the loop governor: {} tool rounds exceed the budget of {}",
                self.tool_rounds, self.limits.max_tool_rounds
            ));
        }
        Ok(())
    }

    fn check_deadline(&self) -> Result<(), String> {
        if self.started_at.elapsed() > self.limits.max_wall_time {
            return Err(format!(
                "Run stopped by the loop governor: wall time exceeded {:?}",
                self.limits.max_wall_time
            ));
        }
        Ok(())
    }

    /// Records one committed tool result. Appends a reminder to the result
    /// content when the same call and result repeat, and fails the run once
    /// identical failing calls keep coming.
    pub(super) fn observe_tool_result(
        &mut self,
        call: &ToolCall,
        result: &mut ToolResult,
    ) -> Result<(), String> {
        self.check_deadline()?;
        if is_verification_call(call) {
            if result.is_error {
                self.last_failed_verification = Some(failure_label(call, result));
            } else {
                self.last_failed_verification = None;
                self.edits_since_verification = 0;
            }
        } else if is_edit_tool(&call.name) && !result.is_error {
            self.edits_since_verification += 1;
            // A hook that reports a problem after an edit is verification
            // evidence the model has not acted on yet.
            self.hook_reported_problem = hook_reports_problem(&result.content);
        }
        self.observe_todos(call);

        let fingerprint = result_fingerprint(call, result);
        let count = self.results.entry(fingerprint).or_insert(0);
        *count += 1;
        let count = *count;
        if count >= REPEAT_FAILURE_LIMIT && result.is_error {
            return Err(format!(
                "Run stopped by the loop governor: {} returned the same failing result {} times",
                call.name, count
            ));
        }
        if (result.is_error && count == REPEAT_REMINDER_AT)
            || (!result.is_error && count == IDLE_SUCCESS_REMINDER_AT)
        {
            let reminder = if result.is_error {
                REPEAT_FAILURE_REMINDER
            } else {
                IDLE_SUCCESS_REMINDER
            };
            result.content.push_str(&format!("\n\n{reminder}"));
            self.reminders += 1;
        }
        Ok(())
    }

    /// Returns the reminder to append when the model wants to finish while the
    /// evidence says the work is not done, or `None` when the answer may be
    /// accepted. A failed verification is the strongest signal, then open
    /// todos, then unverified edits.
    pub(super) fn final_completion_reminder(&mut self) -> Option<String> {
        if self.completion_reminders_sent >= MAX_VERIFICATION_REMINDERS {
            return None;
        }
        let reminder = if let Some(failure) = &self.last_failed_verification {
            format!(
                "<system_reminder>Your last verification failed: {failure}. Fix the cause and run the check again before finishing. If it cannot be fixed, say so plainly in your final answer.</system_reminder>"
            )
        } else if self.open_todos() > 0 {
            format!(
                "<system_reminder>{} todo item(s) are still open. Finish them, or mark the ones you are dropping as cancelled, before reporting completion.</system_reminder>",
                self.open_todos()
            )
        } else if self.hook_reported_problem {
            "<system_reminder>A hook reported a problem with your last edit. Fix it before finishing; if it is not a real problem, say why in your final answer.</system_reminder>".to_string()
        } else if self.edits_since_verification > 0 {
            VERIFICATION_REMINDER.to_string()
        } else {
            return None;
        };
        self.completion_reminders_sent += 1;
        self.reminders += 1;
        Some(reminder)
    }

    pub(super) fn completion_reminders_sent(&self) -> u32 {
        self.completion_reminders_sent
    }

    fn open_todos(&self) -> usize {
        self.todos
            .values()
            .filter(|status| matches!(status.as_str(), "pending" | "in_progress"))
            .count()
    }

    /// Tracks TodoWrite state so the completion gate can see open work.
    fn observe_todos(&mut self, call: &ToolCall) {
        if normalized_tool_name(&call.name) != "todowrite" {
            return;
        }
        let Some(items) = call
            .arguments
            .get("todos")
            .and_then(|value| value.as_array())
        else {
            return;
        };
        let merge = call
            .arguments
            .get("merge")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !merge {
            self.todos.clear();
        }
        for item in items {
            let Some(id) = item.get("id").and_then(|value| value.as_str()) else {
                continue;
            };
            let Some(status) = item.get("status").and_then(|value| value.as_str()) else {
                continue;
            };
            self.todos.insert(id.to_string(), status.to_string());
        }
    }

    /// Counters for the Run's persisted metrics.
    pub(super) fn metrics(&self) -> RunMetrics {
        RunMetrics {
            tool_rounds: self.tool_rounds,
            model_cycles: self.model_cycles,
            compactions: self.compactions,
            model_retries: self.model_retries,
            governor_events: self.reminders,
        }
    }

    pub(super) fn record_compaction(&mut self) {
        self.compactions += 1;
    }

    pub(super) fn record_model_retry(&mut self) {
        self.model_retries += 1;
    }
}

/// A short, readable label for a failed verification result.
fn failure_label(call: &ToolCall, result: &ToolResult) -> String {
    let detail = result
        .content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output");
    let mut detail = detail.to_string();
    if detail.chars().count() > 200 {
        detail = detail.chars().take(200).collect::<String>() + "...";
    }
    let command = call
        .arguments
        .get("command")
        .and_then(|value| value.as_str())
        .map(|command| format!(" `{}`", command.trim()))
        .unwrap_or_default();
    format!("{}{command}: {detail}", call.name)
}

/// Whether hook output attached to a tool result flags a problem.
///
/// Hooks are user scripts, so the signal is deliberately narrow: a hook block
/// that mentions an error, warning, or failing check.
fn hook_reports_problem(content: &str) -> bool {
    if !content.contains("<hook_context") {
        return false;
    }
    let lowered = content.to_ascii_lowercase();
    ["error", "warning", "failed", "failure", "violation"]
        .iter()
        .any(|marker| lowered.contains(marker))
}

fn is_edit_tool(name: &str) -> bool {
    matches!(
        normalized_tool_name(name).as_str(),
        "write" | "strreplace" | "editnotebook" | "patchedit" | "patcheditlines" | "patcheditspan"
    )
}

fn is_verification_call(call: &ToolCall) -> bool {
    match normalized_tool_name(&call.name).as_str() {
        "readlints" => true,
        "shell" | "bash" => call
            .arguments
            .get("command")
            .and_then(|value| value.as_str())
            .is_some_and(|command| {
                let command = command.to_ascii_lowercase();
                VERIFICATION_COMMAND_KEYWORDS
                    .iter()
                    .any(|keyword| command.contains(keyword))
            }),
        _ => false,
    }
}

fn normalized_tool_name(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn result_fingerprint(call: &ToolCall, result: &ToolResult) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    normalized_tool_name(&call.name).hash(&mut hasher);
    serde_json::to_string(&call.arguments)
        .unwrap_or_default()
        .hash(&mut hasher);
    result.is_error.hash(&mut hasher);
    result
        .content
        .chars()
        .take(FINGERPRINT_CONTENT_CHARS)
        .collect::<String>()
        .hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            index: 0,
            call_id: format!("call:{name}"),
            model_call_id: "model".into(),
            name: name.into(),
            arguments_text: arguments.to_string(),
            arguments,
            argument_error: None,
        }
    }

    fn failing_result(call: &ToolCall, content: &str) -> ToolResult {
        ToolResult {
            call_id: call.call_id.clone(),
            content: content.into(),
            is_error: true,
            image: None,
        }
    }

    fn ok_result(call: &ToolCall, content: &str) -> ToolResult {
        ToolResult {
            call_id: call.call_id.clone(),
            content: content.into(),
            is_error: false,
            image: None,
        }
    }

    #[test]
    fn a_second_identical_failing_call_appends_one_reminder() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let shell = call("Shell", json!({"command": "cargo test"}));

        let mut first = failing_result(&shell, "error: build failed");
        governor.observe_tool_result(&shell, &mut first).unwrap();
        assert!(!first.content.contains("system_reminder"));

        let mut second = failing_result(&shell, "error: build failed");
        governor.observe_tool_result(&shell, &mut second).unwrap();
        assert!(second
            .content
            .contains("already failed with the same result"));
        assert_eq!(second.content.matches("<system_reminder>").count(), 1);
    }

    #[test]
    fn a_third_identical_failing_call_stops_the_run() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let shell = call("Shell", json!({"command": "cargo test"}));
        for _ in 0..2 {
            let mut result = failing_result(&shell, "error: build failed");
            governor.observe_tool_result(&shell, &mut result).unwrap();
        }
        let mut third = failing_result(&shell, "error: build failed");
        let error = governor
            .observe_tool_result(&shell, &mut third)
            .unwrap_err();
        assert!(error.contains("Shell returned the same failing result 3 times"));
    }

    #[test]
    fn different_results_and_successes_do_not_trip_the_failure_limit() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let shell = call("Shell", json!({"command": "cargo test"}));
        for attempt in 0..5 {
            let mut result = failing_result(&shell, &format!("error: attempt {attempt}"));
            governor
                .observe_tool_result(&shell, &mut result)
                .unwrap_or_else(|error| panic!("distinct failures must not stop the run: {error}"));
        }
        let mut ok = ok_result(&shell, "done");
        governor.observe_tool_result(&shell, &mut ok).unwrap();
        assert!(!ok.content.contains("system_reminder"));
    }

    #[test]
    fn an_idle_successful_repeat_is_reminded_without_stopping_the_run() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let grep = call("Grep", json!({"pattern": "config"}));
        for _ in 0..(IDLE_SUCCESS_REMINDER_AT - 1) {
            let mut result = ok_result(&grep, "no matches");
            governor.observe_tool_result(&grep, &mut result).unwrap();
        }
        let mut last = ok_result(&grep, "no matches");
        governor.observe_tool_result(&grep, &mut last).unwrap();
        assert!(last.content.contains("already returned the same result"));
    }

    #[test]
    fn edits_require_verification_before_the_final_answer() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let write = call("Write", json!({"path": "/repo/src/main.rs"}));
        let mut result = ok_result(&write, "wrote 10 lines");
        governor.observe_tool_result(&write, &mut result).unwrap();

        assert!(governor.final_completion_reminder().is_some());
        assert!(governor.final_completion_reminder().is_some());
        assert!(governor.final_completion_reminder().is_none());

        let lint = call("ReadLints", json!({}));
        let mut lint_result = ok_result(&lint, "no diagnostics");
        governor
            .observe_tool_result(&lint, &mut lint_result)
            .unwrap();
        assert!(governor.final_completion_reminder().is_none());
    }

    #[test]
    fn a_verification_shell_command_resets_the_pending_edits() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let write = call("Write", json!({"path": "/repo/src/main.rs"}));
        let mut result = ok_result(&write, "wrote 10 lines");
        governor.observe_tool_result(&write, &mut result).unwrap();

        let test = call("Shell", json!({"command": "cargo test --workspace"}));
        let mut test_result = ok_result(&test, "test result: ok");
        governor
            .observe_tool_result(&test, &mut test_result)
            .unwrap();
        assert!(governor.final_completion_reminder().is_none());

        let ls = call("Shell", json!({"command": "ls src"}));
        let mut ls_result = ok_result(&ls, "main.rs");
        governor.observe_tool_result(&ls, &mut ls_result).unwrap();
        assert!(governor.final_completion_reminder().is_none());

        let rewrite = call("Write", json!({"path": "/repo/src/lib.rs"}));
        let mut rewrite_result = ok_result(&rewrite, "wrote 4 lines");
        governor
            .observe_tool_result(&rewrite, &mut rewrite_result)
            .unwrap();
        assert!(governor.final_completion_reminder().is_some());
    }

    #[test]
    fn a_failed_verification_is_named_before_the_answer_is_accepted() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let test = call("Shell", json!({"command": "cargo test"}));
        let mut failed = ToolResult {
            call_id: test.call_id.clone(),
            content: "error[E0425]: cannot find value `config`".into(),
            is_error: true,
            image: None,
        };
        governor.observe_tool_result(&test, &mut failed).unwrap();

        let reminder = governor
            .final_completion_reminder()
            .expect("failed verification must be reminded");
        assert!(reminder.contains("last verification failed"), "{reminder}");
        assert!(reminder.contains("cargo test"), "{reminder}");
        assert!(reminder.contains("E0425"), "{reminder}");

        // A later passing check clears the failure.
        let mut passed = ok_result(&test, "test result: ok");
        governor.observe_tool_result(&test, &mut passed).unwrap();
        assert!(governor.final_completion_reminder().is_none());
    }

    #[test]
    fn open_todos_block_completion_until_they_are_closed() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let todos = call(
            "TodoWrite",
            json!({
                "merge": false,
                "todos": [
                    {"id": "1", "content": "write test", "status": "completed"},
                    {"id": "2", "content": "fix bug", "status": "in_progress"}
                ]
            }),
        );
        let mut result = ok_result(&todos, "todos updated");
        governor.observe_tool_result(&todos, &mut result).unwrap();

        let reminder = governor
            .final_completion_reminder()
            .expect("open todo must be reminded");
        assert!(
            reminder.contains("1 todo item(s) are still open"),
            "{reminder}"
        );

        // Marking it done releases the gate.
        let done = call(
            "TodoWrite",
            json!({
                "merge": true,
                "todos": [{"id": "2", "content": "fix bug", "status": "completed"}]
            }),
        );
        let mut result = ok_result(&done, "todos updated");
        governor.observe_tool_result(&done, &mut result).unwrap();
        assert!(governor.final_completion_reminder().is_none());
    }

    #[test]
    fn a_hook_that_reports_a_problem_blocks_completion() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let write = call("Write", json!({"path": "/repo/src/main.rs"}));
        let mut result = ok_result(
            &write,
            "wrote 10 lines\n\n<hook_context event=\"PostToolUse\">\nerror: unused import\n</hook_context>",
        );
        governor.observe_tool_result(&write, &mut result).unwrap();

        let reminder = governor
            .final_completion_reminder()
            .expect("a hook-reported problem must be reminded");
        assert!(reminder.contains("hook reported a problem"), "{reminder}");
    }

    #[test]
    fn a_clean_hook_report_does_not_block_completion() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let write = call("Write", json!({"path": "/repo/src/main.rs"}));
        let mut result = ok_result(
            &write,
            "wrote 10 lines\n\n<hook_context event=\"PostToolUse\">\nformatted 1 file\n</hook_context>",
        );
        governor.observe_tool_result(&write, &mut result).unwrap();

        // The edit is still unverified, so the plain verification reminder
        // applies; the hook itself must not be blamed.
        let reminder = governor.final_completion_reminder().unwrap();
        assert!(!reminder.contains("hook reported a problem"), "{reminder}");
    }

    #[test]
    fn a_clean_run_is_accepted_without_a_reminder() {
        let mut governor = RunGovernor::new(GovernorLimits::default());
        let read = call("Read", json!({"path": "/repo/a.rs"}));
        let mut result = ok_result(&read, "contents");
        governor.observe_tool_result(&read, &mut result).unwrap();
        assert!(governor.final_completion_reminder().is_none());
    }

    #[test]
    fn budgets_stop_the_run_with_readable_reasons() {
        let mut governor = RunGovernor::new(GovernorLimits {
            max_tool_rounds: 1,
            max_model_cycles: 1,
            max_wall_time: Duration::from_secs(3600),
        });
        governor.begin_model_cycle().unwrap();
        governor.begin_tool_round().unwrap();
        assert!(governor
            .begin_tool_round()
            .unwrap_err()
            .contains("tool rounds"));
        assert!(governor
            .begin_model_cycle()
            .unwrap_err()
            .contains("model cycles"));

        let mut governor = RunGovernor::new(GovernorLimits {
            max_tool_rounds: 10,
            max_model_cycles: 10,
            max_wall_time: Duration::ZERO,
        });
        let error = governor.begin_model_cycle().unwrap_err();
        assert!(error.contains("wall time"));
    }
}
