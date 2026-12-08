//! Hook behavior: a Stop follow-up re-enters the model loop, the restart
//! count stays capped, and a PreCompact hook can shape the compaction
//! instructions.

#[path = "support/fake_provider.rs"]
mod fake_provider;

use std::sync::Arc;

use fake_provider::FakeProvider;
use tokio_util::sync::CancellationToken;

use cursor_server::{
    model::{
        CanonicalMessage, ContentPart, ConversationId, MessageContent, ModelSpec, Origin,
        PreparedRun, PromptSpec, Role, RunAction, RunId, RunKind,
    },
    provider::{FinishReason, ModelEvent},
    run::{channel, CommandResult, HookResponse, RunEngine, RunEvent, RunOutcome},
    store::Store,
};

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
    CanonicalMessage::text("user-1", Role::User, Origin::User, "Summarize the change.")
}

async fn prepared_run(store: &Store) -> PreparedRun {
    let conversation_id = ConversationId::new("conversation-stop-hook");
    let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
    PreparedRun {
        run_id: RunId::new("run-stop-hook"),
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
        hooks: vec!["stop".into()],
    }
}

async fn compact_run(store: &Store) -> PreparedRun {
    let conversation_id = ConversationId::new("conversation-precompact");
    let base_checkpoint_id = store.ensure_conversation(&conversation_id).await.unwrap();
    PreparedRun {
        run_id: RunId::new("run-precompact"),
        cursor_request_id: None,
        conversation_id,
        kind: RunKind::Root,
        model: ModelSpec::new("model"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        initial_messages: vec![
            CanonicalMessage::text("user-1", Role::User, Origin::User, "Summarize the change."),
            CanonicalMessage::text(
                "assistant-1",
                Role::Assistant,
                Origin::Assistant,
                "Earlier work happened here.",
            ),
        ],
        action: RunAction::Compact,
        base_checkpoint_id,
        hooks: vec!["precompact".into()],
    }
}

async fn temp_store() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}",
        directory.path().join("stop-hook.db").display()
    );
    let store = Store::connect(&url).await.unwrap();
    (directory, store)
}

#[tokio::test]
async fn a_stop_hook_followup_restarts_the_model_loop() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    provider.push(text_events("The change is summarized."));
    provider.push(text_events("The changelog entry is added."));

    let (port, mut session, handle) = channel(RunId::new("run-stop-hook"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = prepared_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    let mut hook_answers = Vec::from([Some("Also add a changelog entry.".to_string()), None]);
    let mut insertions = 1;
    let mut pending_inserts = Vec::new();
    while let Some(event) = session.events.recv().await {
        match event {
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteHook { hook, .. } => {
                let insert = (insertions > 0).then(|| {
                    insertions -= 1;
                    let handle = handle.clone();
                    tokio::spawn(async move {
                        let mut message = CanonicalMessage::text(
                            "mid-turn-message",
                            Role::User,
                            Origin::User,
                            "One more thing while you are at it.",
                        );
                        message.runtime_event_id = Some("mid-turn".into());
                        handle
                            .insert_messages("mid-turn".into(), vec![message])
                            .await
                    })
                });
                if insert.is_some() {
                    // Let the insert command reach the engine while it waits
                    // inside the hook, before the hook answer unblocks it.
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                let followup = if hook_answers.is_empty() {
                    None
                } else {
                    hook_answers.remove(0)
                };
                handle
                    .hook_result(
                        hook,
                        followup.map(|followup_message| HookResponse::Stop {
                            followup_message: Some(followup_message),
                        }),
                    )
                    .await;
                // The commit of the inserted message raises its own barrier,
                // so the answer is collected after the event loop drains.
                pending_inserts.extend(insert);
            }
            _ => {}
        }
    }
    for insert in pending_inserts {
        assert_eq!(insert.await.unwrap(), CommandResult::Applied);
    }
    assert_eq!(engine_task.await.unwrap(), RunOutcome::Completed);
    assert_eq!(
        provider.requests().len(),
        2,
        "the follow-up earns exactly one extra model cycle"
    );

    let messages = store
        .load_current_messages(&ConversationId::new("conversation-stop-hook"))
        .await
        .unwrap();
    let followups: Vec<_> = messages
        .iter()
        .filter(|message| message.message_id.starts_with("runtime:stop-hook:"))
        .collect();
    assert_eq!(followups.len(), 1);
    let MessageContent::Parts { parts } = &followups[0].content else {
        panic!("expected a text follow-up");
    };
    assert_eq!(
        parts,
        &vec![ContentPart::Text {
            text: "Also add a changelog entry.".into()
        }]
    );
    assert_eq!(followups[0].role, Role::User);
    let mid_turn = messages
        .iter()
        .position(|message| message.message_id == "mid-turn-message")
        .expect("the message accepted during the hook wait survives");
    let followup = messages
        .iter()
        .position(|message| message.message_id.starts_with("runtime:stop-hook:"))
        .unwrap();
    assert!(
        mid_turn < followup,
        "the mid-turn message is committed before the follow-up"
    );
    drop(directory);
}

#[tokio::test]
async fn the_stop_hook_restart_count_is_capped() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    for _ in 0..8 {
        provider.push(text_events("Still not done."));
    }

    let (port, mut session, handle) = channel(RunId::new("run-stop-hook"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = prepared_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    let mut hooks = 0_u32;
    while let Some(event) = session.events.recv().await {
        match event {
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteHook { hook, .. } => {
                hooks += 1;
                handle
                    .hook_result(
                        hook,
                        Some(HookResponse::Stop {
                            followup_message: Some("Keep going.".into()),
                        }),
                    )
                    .await;
            }
            _ => {}
        }
    }
    assert_eq!(engine_task.await.unwrap(), RunOutcome::Completed);
    assert_eq!(
        hooks, 3,
        "the Stop hook restarts the loop at most three times"
    );
    assert_eq!(provider.requests().len(), 4);

    let messages = store
        .load_current_messages(&ConversationId::new("conversation-stop-hook"))
        .await
        .unwrap();
    let followups = messages
        .iter()
        .filter(|message| message.message_id.starts_with("runtime:stop-hook:"))
        .count();
    assert_eq!(followups, 3);
    drop(directory);
}

#[tokio::test]
async fn a_precompact_hook_extends_the_summary_instructions() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    provider.push(text_events("## Goal\nKeep the refactor scoped."));

    let (port, mut session, handle) = channel(RunId::new("run-precompact"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = compact_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    while let Some(event) = session.events.recv().await {
        match event {
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteHook { hook, .. } => {
                handle
                    .hook_result(
                        hook,
                        Some(HookResponse::PreCompact {
                            user_message: Some("Keep the API names verbatim.".into()),
                        }),
                    )
                    .await;
            }
            _ => {}
        }
    }
    assert_eq!(engine_task.await.unwrap(), RunOutcome::Completed);

    let requests = provider.requests();
    assert_eq!(requests.len(), 1, "manual compaction makes one model call");
    let instruction = requests[0]
        .history
        .last()
        .and_then(|message| match &message.content {
            cursor_server::model::ProjectedContent::Parts(parts) => Some(parts),
            _ => None,
        })
        .expect("the compaction instruction closes the history");
    let text = instruction
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert!(
        text.contains("Keep the API names verbatim."),
        "hook guidance must reach the summary prompt: {text}"
    );

    let messages = store
        .load_current_messages(&ConversationId::new("conversation-precompact"))
        .await
        .unwrap();
    assert!(messages.iter().any(|message| {
        let MessageContent::Parts { parts } = &message.content else {
            return false;
        };
        parts.iter().any(|part| {
            matches!(part, ContentPart::Text { text } if text.contains("<conversation_summary>"))
        })
    }));
    drop(directory);
}

#[tokio::test]
async fn a_silent_stop_hook_ends_the_run_immediately() {
    let (directory, store) = temp_store().await;
    let provider = FakeProvider::default();
    provider.push(text_events("Done."));

    let (port, mut session, handle) = channel(RunId::new("run-stop-hook"), 512);
    let engine = RunEngine::new(store.clone(), Arc::new(provider.clone()));
    let prepared = prepared_run(&store).await;
    let engine_task =
        tokio::spawn(async move { engine.run(prepared, port, CancellationToken::new()).await });

    let mut hooks = 0_u32;
    while let Some(event) = session.events.recv().await {
        match event {
            RunEvent::MessagesCommitted(committed) => committed.barrier.complete(Ok(())),
            RunEvent::ExecuteHook { hook, .. } => {
                hooks += 1;
                handle.hook_result(hook, None).await;
            }
            _ => {}
        }
    }
    assert_eq!(engine_task.await.unwrap(), RunOutcome::Completed);
    assert_eq!(hooks, 1);
    assert_eq!(provider.requests().len(), 1);
    drop(directory);
}
