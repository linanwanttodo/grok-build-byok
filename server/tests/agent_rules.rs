//! Rules as the agent's durable memory: a rule the agent saves is injected
//! into the request context of later turns, exactly like a hand-written rule.

use std::path::Path;

use cursor_server::cursor::{
    compile::merge_local_rules, protocol::proto::agent::v1 as pb, tools::rule_write,
};

fn call(arguments: serde_json::Value) -> cursor_server::model::ToolCall {
    cursor_server::model::ToolCall {
        index: 0,
        call_id: "call-1".into(),
        model_call_id: "model-1".into(),
        name: "RuleWrite".into(),
        arguments_text: arguments.to_string(),
        arguments,
        argument_error: None,
    }
}

fn save_rule(root: &Path, title: &str, content: &str) -> String {
    let completion = rule_write::execute(
        root,
        &call(serde_json::json!({
            "action": "save",
            "title": title,
            "content": content,
        })),
    )
    .expect("rule saved");
    assert!(
        !completion.result().is_error,
        "{:?}",
        completion.result().content
    );
    completion.result().content.clone()
}

#[test]
fn a_saved_rule_is_injected_into_the_next_request_context() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();

    let message = save_rule(root, "Build command", "Run cargo test --workspace.");
    assert!(message.contains("Saved rule"), "{message}");

    // The next turn compiles the local rules into the request context.
    let mut context = pb::RequestContext::default();
    merge_local_rules(&mut context, root);

    let contents = context
        .non_file_rules
        .iter()
        .map(|rule| rule.content.as_str())
        .collect::<Vec<_>>();
    assert_eq!(contents.len(), 1, "{contents:?}");
    assert!(contents[0].contains("alwaysApply: true"), "{contents:?}");
    assert!(
        contents[0].contains("Run cargo test --workspace."),
        "{contents:?}"
    );
}

#[test]
fn a_saved_rule_is_applied_once_per_turn() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    save_rule(root, "Convention", "Use snake_case for functions.");

    let mut context = pb::RequestContext::default();
    merge_local_rules(&mut context, root);
    // A second merge in the same turn must not duplicate the rule.
    merge_local_rules(&mut context, root);

    assert_eq!(context.non_file_rules.len(), 1);
}

#[test]
fn a_glob_scoped_rule_keeps_its_globs() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();

    rule_write::execute(
        root,
        &call(serde_json::json!({
            "action": "save",
            "scope": "glob",
            "title": "Rust conventions",
            "content": "Use anyhow for errors.",
            "globs": ["src/**/*.rs"],
        })),
    )
    .expect("rule saved");

    let mut context = pb::RequestContext::default();
    merge_local_rules(&mut context, root);
    let content = &context.non_file_rules[0].content;
    assert!(content.contains("globs:"), "{content}");
    assert!(content.contains("src/**/*.rs"), "{content}");
    assert!(content.contains("Use anyhow for errors."), "{content}");
}

#[test]
fn a_removed_rule_is_gone_from_the_next_request_context() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    save_rule(root, "Temporary", "Only for this task.");

    let store = cursor_server::cursor::services::knowledge::RuleStore::open(root.to_path_buf())
        .expect("rule store");
    let id = store.list().unwrap()[0].id.clone();

    let completion = rule_write::execute(
        root,
        &call(serde_json::json!({"action": "delete", "id": id})),
    )
    .expect("rule deleted");
    assert!(completion.result().content.contains("Removed rule"));

    let mut context = pb::RequestContext::default();
    merge_local_rules(&mut context, root);
    assert!(context.non_file_rules.is_empty());
}
