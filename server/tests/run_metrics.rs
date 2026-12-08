//! Run metrics are persisted so the Calls page can show what the loop did.

use cursor_server::{
    model::{
        CanonicalMessage, ConversationId, ModelSpec, Origin, PreparedRun, PromptSpec, Role,
        RunAction, RunId, RunKind,
    },
    provider::{FinishReason, ModelEvent},
    run::{channel, RunEngine, RunEvent, RunMetrics, RunOutcome},
    store::Store,
};

#[path = "support/fake_provider.rs"]
mod fake_provider;
use fake_provider::FakeProvider;

#[tokio::test]
async fn a_run_persists_its_loop_metrics() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::connect(&format!(
        "sqlite://{}",
        directory.path().join("metrics.db").display()
    ))
    .await
    .unwrap();
    let conversation_id = ConversationId::new("metrics-conversation");
    let base = store.ensure_conversation(&conversation_id).await.unwrap();
    let prepared = PreparedRun {
        run_id: RunId::new("metrics-run"),
        cursor_request_id: None,
        conversation_id: conversation_id.clone(),
        kind: RunKind::Root,
        model: ModelSpec::new("model"),
        prompt: PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        },
        initial_messages: vec![CanonicalMessage::text(
            "user-1",
            Role::User,
            Origin::User,
            "Say hello.",
        )],
        action: RunAction::Start,
        base_checkpoint_id: base,
        hooks: Vec::new(),
    };

    let provider = FakeProvider::default();
    provider.push(vec![
        ModelEvent::Start {
            model_call_id: "m".into(),
        },
        ModelEvent::TextStart,
        ModelEvent::TextDelta("hello".into()),
        ModelEvent::TextEnd,
        ModelEvent::Done(FinishReason::Stop),
    ]);

    let (port, mut session, _handle) = channel(RunId::new("metrics-run"), 256);
    let engine = RunEngine::new(store.clone(), std::sync::Arc::new(provider));
    let task = tokio::spawn(async move {
        engine
            .run(prepared, port, tokio_util::sync::CancellationToken::new())
            .await
    });
    while let Some(event) = session.events.recv().await {
        if let RunEvent::MessagesCommitted(committed) = event {
            committed.barrier.complete(Ok(()));
        }
    }
    assert_eq!(task.await.unwrap(), RunOutcome::Completed);

    let run = store
        .run_metrics("metrics-run")
        .await
        .expect("run metrics")
        .expect("run row");
    // A single text turn: one model cycle, no tool rounds, no compaction.
    assert_eq!(
        run,
        RunMetrics {
            tool_rounds: 0,
            model_cycles: 1,
            compactions: 0,
            model_retries: 0,
            governor_events: 0
        }
    );
}

#[test]
fn default_metrics_are_zero() {
    assert_eq!(
        RunMetrics::default(),
        RunMetrics {
            tool_rounds: 0,
            model_cycles: 0,
            compactions: 0,
            model_retries: 0,
            governor_events: 0,
        }
    );
}
