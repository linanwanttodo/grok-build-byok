//! Run-level governor behavior: repeated failing calls stop the run, and
//! unverified edits earn an append-only verification reminder.

#[path = "support/fake_provider.rs"]
mod fake_provider;

use std::sync::Arc;

use fake_provider::FakeProvider;
use tokio_util::sync::CancellationToken;

use cursor_server::{
    model::{
        CanonicalMessage, ContentPart, ConversationId, MessageContent, ModelSpec, Origin,
        PreparedRun, PromptSpec, Role, RunAction, RunId, RunKind, ToolResult,
    },
    provider::{FinishReason, ModelEvent},
    run::{channel, RunEngine, RunEvent, RunFailure, RunOutcome},
    store::Store,
};

fn tool_result_text(message: &CanonicalMessage) -> Option<&str> {
    let MessageContent::ToolResult(result) = &message.content else {
        return None;
    };
    Some(&result.content)
}

fn tool_call_events(call_id: &str, name: &str, arguments: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::Start {
            model_call_id: "model-call".into(),
        },
        ModelEvent::ToolCallStart {
            index: 0,
            call_id: call_id.into(),
            name: name.into(),
        },
        ModelEvent::ToolCallArgumentsDelta {
            index: 0,
            delta: arguments.into(),
        },
        ModelEvent::ToolCallEnd { index: 0 },
        ModelEvent::Done(FinishReason::ToolUse),
    ]
}

fn text_events(text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::Start {
            model_call_id: "model-call".into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta(text.into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]
}

fn user_message() -> CanonicalMessage {
    CanonicalMessage::text(
        "user-1",
        Role::User,
        Origin::User,
        "Run the tests and fix what breaks.",
    )
}

async fn prepared_run(store: &Store) -> PreparedRun {
    let conversation_id = ConversationId::new("conversation-governor");
    let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
    PreparedRun {
        run_id: RunId::new("run-governor"),
        cursor_request_id: None,
        conversation_id,
        kind: RunKind::Root,
        model: ModelSpec::new("model"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        initial_messages: vec![user_message()],
        action: RunAction::Start,
        base_checkpoint_id,
        hooks: Vec::new(),
    }
}

#[tokio::test]
async fn repeated_identical_failing_tool_calls_stop_the_run() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    for _ in 0..3 {
        provider.push(tool_call_events(
            "call-1",
            "Shell",
            r#"{"command":"cargo test"}"#,
        ));
    }

    let (port, mut session, handle) = channel(RunId::new("run-governor"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = prepared_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    let mut results_sent = 0_u32;
    while let Some(event) = session.events.recv().await {
        match event {
            // The real client acknowledges each commit before the run continues.
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteToolRound { .. } => {
                results_sent += 1;
                let _ = handle
                    .tool_result(ToolResult {
                        call_id: "call-1".into(),
                        content: "error: build failed".into(),
                        is_error: true,
                        image: None,
                    })
                    .await;
            }
            _ => {}
        }
    }
    let outcome = engine_task.await.unwrap();
    assert_eq!(results_sent, 3);
    match &outcome {
        RunOutcome::Failed(RunFailure::Protocol(message)) => {
            assert!(message.contains("loop governor"), "{message}");
            assert!(message.contains("Shell"), "{message}");
        }
        other => panic!("expected a governor failure, got {other:?}"),
    }

    let messages = store
        .load_current_messages(&ConversationId::new("conversation-governor"))
        .await
        .unwrap();
    let reminders = messages
        .iter()
        .filter_map(tool_result_text)
        .filter(|text| text.contains("already failed with the same result"))
        .count();
    assert_eq!(
        reminders, 1,
        "the second failure earns exactly one reminder"
    );
    drop(directory);
}

#[tokio::test]
async fn unverified_edits_earn_two_reminders_then_complete() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    provider.push(tool_call_events(
        "call-1",
        "Write",
        r#"{"path":"/repo/src/main.rs"}"#,
    ));
    for _ in 0..3 {
        provider.push(text_events("Work is complete."));
    }

    let (port, mut session, handle) = channel(RunId::new("run-governor"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = prepared_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    let mut result_sent = false;
    while let Some(event) = session.events.recv().await {
        match event {
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteToolRound { .. } if !result_sent => {
                result_sent = true;
                let _ = handle
                    .tool_result(ToolResult {
                        call_id: "call-1".into(),
                        content: "wrote 10 lines".into(),
                        is_error: false,
                        image: None,
                    })
                    .await;
            }
            _ => {}
        }
    }
    let outcome = engine_task.await.unwrap();
    assert_eq!(outcome, RunOutcome::Completed);

    let messages = store
        .load_current_messages(&ConversationId::new("conversation-governor"))
        .await
        .unwrap();
    let reminders = messages
        .iter()
        .filter(|message| message.message_id.starts_with("runtime:governor-verify:"))
        .count();
    assert_eq!(reminders, 2, "unverified edits are reminded at most twice");
    drop(directory);
}

async fn temp_store() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("governor.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    (directory, store)
}

#[tokio::test]
async fn a_failed_verification_blocks_completion_with_evidence() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    provider.push(tool_call_events(
        "call-1",
        "Write",
        r#"{"path":"/repo/src/main.rs"}"#,
    ));
    provider.push(tool_call_events(
        "call-2",
        "Shell",
        r#"{"command":"cargo test --workspace"}"#,
    ));
    for _ in 0..3 {
        provider.push(text_events("Everything is done."));
    }

    let (port, mut session, handle) = channel(RunId::new("run-governor"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = prepared_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    let mut round = 0_u32;
    while let Some(event) = session.events.recv().await {
        match event {
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteToolRound { .. } => {
                round += 1;
                let result = if round == 1 {
                    ToolResult {
                        call_id: "call-1".into(),
                        content: "wrote 10 lines".into(),
                        is_error: false,
                        image: None,
                    }
                } else {
                    ToolResult {
                        call_id: "call-2".into(),
                        content: "error[E0425]: cannot find value `config`".into(),
                        is_error: true,
                        image: None,
                    }
                };
                let _ = handle.tool_result(result).await;
            }
            _ => {}
        }
    }
    let outcome = engine_task.await.unwrap();
    assert_eq!(outcome, RunOutcome::Completed);

    let messages = store
        .load_current_messages(&ConversationId::new("conversation-governor"))
        .await
        .unwrap();
    let blocking = messages
        .iter()
        .filter_map(|message| {
            let MessageContent::Parts { parts } = &message.content else {
                return None;
            };
            let ContentPart::Text { text } = parts.first()? else {
                return None;
            };
            text.contains("last verification failed").then_some(text)
        })
        .collect::<Vec<_>>();
    assert_eq!(blocking.len(), 2, "the failure is reminded at most twice");
    assert!(blocking[0].contains("cargo test"), "{}", blocking[0]);
    assert!(blocking[0].contains("E0425"), "{}", blocking[0]);
    drop(directory);
}
