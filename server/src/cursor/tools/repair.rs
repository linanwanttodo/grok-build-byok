//! Repairs tool calls that are almost correct.
//!
//! Models trained on other coding agents emit familiar-but-wrong names and
//! argument keys (`read_file`, `file_path`, `content`). Repairing them here
//! keeps the run alive instead of failing the turn, and the repair is
//! reported back to the model so it learns the expected shape.

use crate::model::ToolCall;

/// Tool names a model may use instead of the Cursor tool name.
const TOOL_ALIASES: [(&str, &str); 12] = [
    ("readfile", "Read"),
    ("read", "Read"),
    ("writefile", "Write"),
    ("write", "Write"),
    ("strreplace", "StrReplace"),
    ("editfile", "StrReplace"),
    ("edit", "StrReplace"),
    ("multiedit", "StrReplace"),
    ("applypatch", "StrReplace"),
    ("search", "Grep"),
    ("grepsearch", "Grep"),
    ("globsearch", "Glob"),
];

/// Argument keys a model may use instead of the Cursor argument name.
const ARGUMENT_ALIASES: [(&str, &str); 12] = [
    ("file_path", "path"),
    ("filepath", "path"),
    ("file", "path"),
    ("filename", "path"),
    ("absolute_path", "path"),
    ("content", "contents"),
    ("text", "contents"),
    ("body", "contents"),
    ("new_text", "new_string"),
    ("newtext", "new_string"),
    ("old_text", "old_string"),
    ("oldtext", "old_string"),
];

/// Repairs a call in place and returns a human-readable note when it changed
/// something, so the caller can tell the model what was fixed.
pub(crate) fn repair(call: &mut ToolCall) -> Option<String> {
    let original_name = call.name.clone();
    let original_arguments = call.arguments.clone();
    if call.argument_error.is_some() {
        return None;
    }
    if !call.arguments.is_object() {
        call.arguments = serde_json::json!({});
    }
    repair_tool_name(call);
    repair_argument_names(call);
    if call.name == original_name && call.arguments == original_arguments {
        return None;
    }
    Some(format!(
        "Normalized the call to {} with the arguments this server expects.",
        call.name
    ))
}

fn repair_tool_name(call: &mut ToolCall) {
    let normalized = normalize(&call.name);
    if known_tool_names().contains(&call.name.as_str()) {
        return;
    }
    for (alias, target) in TOOL_ALIASES {
        if normalized == alias {
            call.name = target.to_string();
            return;
        }
    }
}

/// The tool names this server serves. Kept in sync with the mode manifests.
fn known_tool_names() -> &'static [&'static str] {
    &[
        "Shell",
        "Grep",
        "Delete",
        "WebSearch",
        "WebFetch",
        "GenerateImage",
        "EditNotebook",
        "TodoWrite",
        "StrReplace",
        "Write",
        "Read",
        "ReadLints",
        "Glob",
        "AskQuestion",
        "Task",
        "GetMcpTools",
        "FetchMcpResource",
        "SwitchMode",
        "CallMcpTool",
        "SembleSearch",
        "SembleFindRelated",
        "CreateGoal",
        "UpdateGoal",
        "create-agent",
        "send-message-to-agent",
        "AWAIT",
        "CreatePlan",
        "UpdateCurrentStep",
    ]
}

fn repair_argument_names(call: &mut ToolCall) {
    let Some(arguments) = call.arguments.as_object_mut() else {
        return;
    };
    let mut renames = Vec::new();
    for (alias, target) in ARGUMENT_ALIASES {
        if arguments.contains_key(target) || !arguments.contains_key(alias) {
            continue;
        }
        if arguments
            .keys()
            .any(|key| normalize(key) == normalize(target))
        {
            continue;
        }
        renames.push((alias.to_string(), target.to_string()));
    }
    for (alias, target) in renames {
        if let Some(value) = arguments.remove(&alias) {
            arguments.insert(target, value);
        }
    }
}

fn normalize(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A readable error for a call whose arguments could not be parsed.
pub(crate) fn explain_argument_error(call: &ToolCall) -> String {
    let raw = call.arguments_text.trim();
    let Some(error) = &call.argument_error else {
        return String::new();
    };
    let expected = expected_arguments(&call.name);
    let mut message = error.to_string();
    if !expected.is_empty() {
        message.push_str(&format!(" {} expects: {expected}.", call.name));
    }
    if raw.len() > 200 {
        message.push_str(&format!(" Received {} bytes of arguments.", raw.len()));
    }
    message.push_str(" Send the arguments as a single JSON object.");
    message
}

fn expected_arguments(name: &str) -> &'static str {
    match normalize(name).as_str() {
        "read" => "path (absolute path), optional offset and limit",
        "write" => "path and contents",
        "strreplace" => "path, old_string and new_string",
        "shell" | "bash" => "command and description",
        "grep" => "query or pattern, optional path",
        "glob" => "query or pattern, optional path",
        "todowrite" => "todos and merge",
        _ => "",
    }
}

/// Whether the call has the arguments the server needs to run it.
pub(crate) fn missing_required_arguments(call: &ToolCall) -> Option<String> {
    if call.argument_error.is_some() {
        return None;
    }
    let Some(arguments) = call.arguments.as_object() else {
        return Some("the arguments must be a JSON object".into());
    };
    let missing = match normalize(&call.name).as_str() {
        // The codec already reports a precise error for these tools, so the
        // repair only covers the tools whose arguments have no schema check.
        "read" | "delete" | "write" | "strreplace" | "shell" | "bash" => Vec::new(),
        "grep" | "glob" => {
            let has_query = arguments.contains_key("query")
                || arguments.contains_key("pattern")
                || arguments.contains_key("regex");
            if has_query {
                Vec::new()
            } else {
                vec!["query".to_string()]
            }
        }
        _ => Vec::new(),
    };
    if missing.is_empty() {
        return None;
    }
    let expected = expected_arguments(&call.name);
    Some(format!(
        "{} is missing required argument{}: {}. {}",
        call.name,
        if missing.len() == 1 { "" } else { "s" },
        missing.join(", "),
        expected
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn tool_call(name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            index: 0,
            call_id: "call-1".into(),
            model_call_id: "model-1".into(),
            name: name.into(),
            arguments_text: arguments.to_string(),
            arguments,
            argument_error: None,
        }
    }

    #[test]
    fn a_familiar_tool_name_is_repaired_to_the_cursor_name() {
        let mut call = tool_call("read_file", serde_json::json!({"file_path": "/repo/a.rs"}));

        let note = repair(&mut call).expect("repair note");

        assert_eq!(call.name, "Read");
        assert_eq!(call.arguments["path"], "/repo/a.rs");
        assert!(note.contains("Normalized the call to Read"), "{note}");
    }

    #[test]
    fn a_known_tool_name_is_left_alone() {
        let mut call = tool_call("Read", serde_json::json!({"path": "/repo/a.rs"}));

        assert!(repair(&mut call).is_none());
        assert_eq!(call.name, "Read");
        assert_eq!(call.arguments["path"], "/repo/a.rs");
    }

    #[test]
    fn an_unknown_tool_name_is_not_guessed() {
        let mut call = tool_call("DeployToProduction", serde_json::json!({}));

        assert!(repair(&mut call).is_none());
        assert_eq!(call.name, "DeployToProduction");
    }

    #[test]
    fn alias_arguments_are_renamed_without_overwriting_existing_keys() {
        let mut call = tool_call(
            "StrReplace",
            serde_json::json!({"path": "/repo/a.rs", "old_text": "a", "new_text": "b"}),
        );

        repair(&mut call);

        assert_eq!(call.arguments["old_string"], "a");
        assert_eq!(call.arguments["new_string"], "b");
        assert_eq!(call.arguments["path"], "/repo/a.rs");

        let mut call = tool_call(
            "Write",
            serde_json::json!({"path": "/repo/a.rs", "contents": "keep", "content": "ignore"}),
        );
        repair(&mut call);
        assert_eq!(call.arguments["contents"], "keep");
    }

    #[test]
    fn missing_required_arguments_name_the_missing_keys() {
        let call = tool_call("Grep", serde_json::json!({"path": "/repo"}));
        let error = missing_required_arguments(&call).expect("missing arguments");
        assert!(error.contains("query"), "{error}");

        let call = tool_call("Grep", serde_json::json!({"query": "config"}));
        assert!(missing_required_arguments(&call).is_none());

        // The codec validates these tools itself and reports the precise error.
        let call = tool_call("Write", serde_json::json!({"path": "/repo/a.rs"}));
        assert!(missing_required_arguments(&call).is_none());
    }

    #[test]
    fn a_broken_argument_payload_explains_the_expected_shape() {
        let mut call = tool_call("Read", serde_json::json!({}));
        call.arguments_text = "{not json".into();
        call.argument_error = Some("Read arguments are not valid JSON".into());

        let message = explain_argument_error(&call);

        assert!(message.contains("not valid JSON"), "{message}");
        assert!(message.contains("path (absolute path)"), "{message}");
        assert!(message.contains("single JSON object"), "{message}");
        assert!(repair(&mut call).is_none());
    }
}
