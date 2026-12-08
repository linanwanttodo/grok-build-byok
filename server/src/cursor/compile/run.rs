//! Compiles an AgentRunRequest into a PreparedRun.
use std::collections::BTreeMap;

use uuid::Uuid;

use crate::{
    cursor::goal::{self, Continuation, GoalHandle},
    cursor::prompting::{Mode, PromptCompiler},
    cursor::{
        checkpoint::messages,
        checkpoint::CheckpointBuilder,
        protocol::proto::agent::v1 as pb,
        services::blob_sync::BlobSynchronizer,
        services::context_sync::RequestContextSynchronizer,
        tools::{
            auto_review::{AutoReviewContext, AutoReviewStates},
            runtime::{ExecContext, SubagentModel},
            subagent_models::SubagentModelRegistry,
        },
    },
    model::{
        CanonicalMessage, ContentPart, ConversationId, MessageContent, ModelLatency, ModelSpec,
        Origin, PreparedRun, PromptSpec, Role, RunAction, RunId, RunKind,
    },
    plugin::system_prompt::{self, SystemPromptOptions},
    store::{BlobId, Store},
    Error, Result,
};

use super::{break_messages, context, insert_messages, model};

struct ActionProjection {
    mode: i32,
    turn_user: Option<pb::UserMessage>,
    action_context: String,
    event_id: Option<String>,
    input_id: Option<String>,
    starts_turn: bool,
    compacting: bool,
    background_completion: bool,
}

pub struct CursorRunContext {
    pub request_id: String,
    pub mode: i32,
    pub turn_user: Option<pb::UserMessage>,
    pub exec: ExecContext,
    pub dynamic_tools: BTreeMap<String, pb::McpToolDefinition>,
    pub checkpoint_prompt: PromptSpec,
    pub compacting: bool,
    pub background_completion: bool,
    pub skip_model: bool,
}

pub(crate) struct PrepareDependencies<'a> {
    pub compiler: &'a PromptCompiler,
    pub store: &'a Store,
    pub checkpoint: &'a CheckpointBuilder,
    pub blob_sync: &'a BlobSynchronizer,
    pub context_sync: &'a RequestContextSynchronizer,
    pub local_rules_dir: Option<&'a std::path::Path>,
    pub subagent_models: &'a SubagentModelRegistry,
    /// Parent-selected variant for this run, looked up by parent tool call id.
    pub subagent_model: Option<&'a ModelSpec>,
    pub auto_review_states: &'a AutoReviewStates,
}

pub(crate) async fn prepare(
    request_id: &str,
    request: &pb::AgentRunRequest,
    dependencies: PrepareDependencies<'_>,
) -> Result<(PreparedRun, CursorRunContext)> {
    let PrepareDependencies {
        compiler,
        store,
        checkpoint,
        blob_sync,
        context_sync,
        local_rules_dir,
        subagent_models,
        subagent_model,
        auto_review_states,
    } = dependencies;
    checkpoint
        .import_prefetched(&request.pre_fetched_blobs)
        .await?;
    let conversation_id = ConversationId::new(
        request
            .conversation_id
            .clone()
            .unwrap_or_else(|| request_id.into()),
    );
    let run_id = execution_run_id(request_id);
    let mut base_messages = if request.conversation_state.is_some() {
        Some(
            checkpoint
                .hydrate_messages(request.conversation_state.as_ref())
                .await?,
        )
    } else {
        None
    };
    if let Some(trace) = blob_sync.trace() {
        let hydrated_messages = base_messages.as_deref().unwrap_or_default();
        let hydrated_images = hydrated_messages
            .iter()
            .map(|message| match &message.content {
                MessageContent::Parts { parts } => parts
                    .iter()
                    .filter(|part| matches!(part, ContentPart::Image { .. }))
                    .count(),
                _ => 0,
            })
            .sum::<usize>();
        let history = request
            .action
            .as_ref()
            .and_then(|action| action.action.as_ref())
            .and_then(|action| match action {
                pb::conversation_action::Action::UserMessageAction(action) => {
                    action.conversation_history.as_ref()
                }
                _ => None,
            });
        let summary = serde_json::json!({
            "checkpoint_root_count": request.conversation_state.as_ref().map_or(0, |state| state.root_prompt_messages_json.len()),
            "checkpoint_turn_count": request.conversation_state.as_ref().map_or(0, |state| state.turns.len()),
            "conversation_history_message_count": history.map_or(0, |history| history.messages.len()),
            "hydrated_message_count": hydrated_messages.len(),
            "hydrated_image_count": hydrated_images,
            "selected_source": "root_prompt_messages_json",
        });
        let encoded = serde_json::to_vec(&summary)?;
        trace.artifact("history_projection", "byok_server", &encoded, summary);
    }
    let mut request_context = context::hydrate(request, context_sync).await?;
    if let Some(rules_dir) = local_rules_dir {
        context::merge_local_rules(&mut request_context, rules_dir);
    }
    let request_context = request_context;
    let ActionProjection {
        mode: mode_number,
        mut turn_user,
        action_context,
        mut event_id,
        input_id,
        mut starts_turn,
        compacting,
        background_completion,
    } = action(request)?;
    let explicit_resume = matches!(
        request
            .action
            .as_ref()
            .and_then(|action| action.action.as_ref()),
        Some(pb::conversation_action::Action::ResumeAction(_))
    );
    let pending_tool_round = if !starts_turn && !compacting {
        match request
            .conversation_state
            .as_ref()
            .map(|state| state.pending_tool_calls.as_slice())
            .unwrap_or_default()
        {
            [] => None,
            [pending] => Some(messages::decode_pending(pending)?),
            pending => {
                return Err(Error::Protocol(format!(
                    "Cursor resume contains {} pending assistant messages",
                    pending.len()
                )));
            }
        }
    } else {
        None
    };
    let checkpoint_mode = if request.subagent_type_name.is_some() {
        Mode::Subagent
    } else {
        mode_from_proto(mode_number)?
    };
    let mut model = model::requested_model(request)?;
    if let Some(configured_model) = store.model(&model.model_id).await? {
        configured_model.configure(&mut model);
    }
    if let Some(selection) = subagent_model {
        // `configure` filled saved defaults; the parent's Task selection is
        // more specific and must win for the child run.
        apply_subagent_model(&mut model, selection);
    }
    let dynamic = context::dynamic_mcp(request, &request_context)?;
    // Compaction rewrites history rather than dispatching tools, so the
    // subagent catalog would only add noise to the summary prompt.
    let subagent_model_choices = if compacting {
        crate::cursor::tools::subagent_models::SubagentModelChoices::default()
    } else {
        let models = store.models().await?;
        crate::cursor::tools::subagent_models::SubagentModelChoices::from_models(&models)
    };
    let subagent_model_overrides = model::overrides(request)?;
    let subagents_disabled = !subagent_model_overrides.is_empty()
        && subagent_model_overrides.iter().all(|(_, selection)| {
            matches!(selection, crate::model::SubagentModelOverride::Disabled)
        });
    // Read the system-prompt plugin options before compiling, then inject them
    // after the prompt is built. The host has no middleware hook, so this is
    // where magpie's system-prompt middleware semantics are applied.
    let plugin_system_prompt = if checkpoint_mode != Mode::Compaction {
        match SystemPromptOptions::load_managed().await {
            Ok(options) => Some(options),
            Err(error) => {
                tracing::warn!(%error, "failed to load system-prompt plugin options");
                None
            }
        }
    } else {
        None
    };
    let agent_id = request
        .harness
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(system_prompt::HOST_AGENT_ID);
    let mut checkpoint_prompt = compiler.prompt_spec(
        checkpoint_mode,
        &model,
        &dynamic
            .values()
            .map(|(_, definition)| definition.clone())
            .collect::<Vec<_>>(),
        request.suppress_subagent_progress_update_tool == Some(true),
    )?;
    if checkpoint_mode != Mode::Compaction && context::meta_tools_enabled(&request_context) {
        compiler.ensure_mcp_discovery_tool(&mut checkpoint_prompt);
    }
    if subagents_disabled {
        checkpoint_prompt.tools.retain(|tool| tool.name != "Task");
    }
    if let Some(options) = plugin_system_prompt.as_ref() {
        apply_plugin_system_prompt(&mut checkpoint_prompt, options, agent_id, &model.model_id);
    }
    let prompt = if compacting {
        compiler.prompt_spec(Mode::Compaction, &model, &[], false)?
    } else {
        checkpoint_prompt.clone()
    };
    let mut skip_model = false;
    if is_goal_continuation(request) {
        let todo_tool = checkpoint_prompt
            .tools
            .iter()
            .find(|tool| tool.name == "TodoWrite")
            .map(|tool| tool.name.as_str());
        let update_tool = checkpoint_prompt
            .tools
            .iter()
            .find(|tool| tool.name == "UpdateGoal")
            .map(|tool| tool.name.as_str());
        match checkpoint.goal().begin_continuation(
            conversation_id.as_str(),
            request.agent_session_id.as_deref(),
            crate::cursor::tools::runtime::now_ms(),
        ) {
            Continuation::Continue(state) => {
                let message_id = Uuid::new_v4().to_string();
                let text = goal::continuation::prompt(&state, todo_tool, update_tool);
                turn_user = Some(pb::UserMessage {
                    text,
                    message_id: message_id.clone(),
                    mode: mode_number,
                    is_simulated_msg: Some(true),
                    simulated_msg_reason: Some(pb::SimulatedMsgReason::GoalContinuation as i32),
                    ..Default::default()
                });
                event_id = Some(message_id);
                starts_turn = true;
            }
            Continuation::Paused | Continuation::Unavailable => skip_model = true,
        }
    }
    let proposed_base_checkpoint_id = match base_messages.as_mut() {
        Some(messages) if !messages.is_empty() => {
            validate_prompt_root(messages)?;
            messages.retain(|message| {
                !(message.role == Role::System && message.origin == Origin::Prompt)
            });
            store.import_checkpoint(&conversation_id, messages).await?
        }
        Some(_) | None => store.ensure_conversation(&conversation_id).await?,
    };
    let base_checkpoint_id = match input_id.as_deref() {
        Some(input_id) => {
            store
                .anchor_input(&conversation_id, input_id, proposed_base_checkpoint_id)
                .await?
        }
        None => proposed_base_checkpoint_id,
    };
    let mut projected_user_context = if input_id.is_some() && !compacting && !background_completion
    {
        break_messages::compile_request_context_with_subagents(
            "identity",
            &request_context,
            base_messages.as_deref().unwrap_or_default(),
            model.context_window_tokens,
            &subagent_model_choices,
        )?
    } else {
        None
    };
    if event_id.is_none() {
        if let (Some(input_id), Some(user)) = (input_id.as_deref(), turn_user.as_ref()) {
            event_id = Some(
                break_messages::user_event_id(
                    input_id,
                    checkpoint_mode,
                    user,
                    &request_context,
                    &action_context,
                    projected_user_context
                        .as_ref()
                        .map(|message| &message.content),
                    compiler,
                    blob_sync,
                )
                .await?,
            );
        }
    }
    let existing_runtime = match event_id.as_deref() {
        Some(event_id) => {
            store
                .message(&conversation_id, &format!("runtime:{event_id}"))
                .await?
        }
        _ => None,
    };
    let request_context_message = match event_id.as_deref() {
        Some(event_id) if !compacting && !background_completion => {
            let message_id = format!("request-context:{event_id}");
            match store.message(&conversation_id, &message_id).await? {
                Some(message) => Some(message),
                None if input_id.is_some() => projected_user_context.take().map(|mut message| {
                    message.message_id = message_id;
                    message
                }),
                None => break_messages::compile_request_context_with_subagents(
                    event_id,
                    &request_context,
                    base_messages.as_deref().unwrap_or_default(),
                    model.context_window_tokens,
                    &subagent_model_choices,
                )?,
            }
        }
        _ => None,
    };
    let mut initial_messages = if compacting {
        Vec::new()
    } else {
        match (turn_user.clone(), event_id) {
            (Some(mut user), Some(event_id)) if background_completion => {
                let (message, text) = match existing_runtime {
                    Some(message) => {
                        let text = runtime_message_text(&message)?;
                        (message, text)
                    }
                    None => {
                        break_messages::compile_background(
                            event_id,
                            &user,
                            &request_context,
                            &action_context,
                            blob_sync,
                        )
                        .await?
                    }
                };
                user.text = text;
                turn_user = Some(user);
                vec![message]
            }
            (Some(user), Some(event_id)) => {
                let runtime = match existing_runtime {
                    Some(message) => message,
                    None => {
                        break_messages::compile(
                            event_id,
                            checkpoint_mode,
                            &user,
                            &request_context,
                            &action_context,
                            compiler,
                            blob_sync,
                        )
                        .await?
                    }
                };
                request_context_message
                    .into_iter()
                    .chain(std::iter::once(runtime))
                    .collect()
            }
            (None, None) => Vec::new(),
            _ => {
                return Err(Error::Protocol(
                    "Cursor action has an incomplete runtime event".into(),
                ));
            }
        }
    };
    if explicit_resume {
        let assistant_terminated = store
            .load_current_messages(&conversation_id)
            .await?
            .last()
            .is_some_and(|message| message.role == Role::Assistant);
        initial_messages.extend(compile_resume_messages(
            request_id,
            &request_context,
            base_messages.as_deref().unwrap_or_default(),
            pending_tool_round.is_some(),
            assistant_terminated,
            model.context_window_tokens,
        )?);
    }
    let (base_checkpoint_id, reused) = store
        .match_checkpoint_prefix(&conversation_id, base_checkpoint_id, &initial_messages)
        .await?;
    initial_messages.drain(..reused);
    let action = if compacting {
        RunAction::Compact
    } else if starts_turn {
        RunAction::Start
    } else {
        RunAction::Resume { pending_tool_round }
    };
    let auto_review_settings = store.auto_review_settings().await?;
    let auto_review = auto_review_states.resolve(
        conversation_id.as_str(),
        &request_context,
        &auto_review_settings,
        auto_review_settings
            .review_model_id()
            .unwrap_or(&model.model_id),
    );
    let exec = exec_context(
        request,
        &request_context,
        &conversation_id,
        &model,
        subagent_models.clone(),
        subagents_disabled,
        &subagent_model_overrides,
        &checkpoint_prompt.tools,
        subagent_model_choices.clone(),
        checkpoint.goal().clone(),
        auto_review,
        local_rules_dir,
    );
    Ok((
        PreparedRun {
            run_id,
            cursor_request_id: Some(request_id.into()),
            conversation_id,
            kind: RunKind::Root,
            model,
            prompt,
            initial_messages,
            action,
            base_checkpoint_id,
            hooks: exec.hooks.clone(),
        },
        CursorRunContext {
            request_id: request_id.into(),
            mode: mode_number,
            turn_user,
            exec,
            dynamic_tools: dynamic
                .into_iter()
                .map(|(name, (wire, _))| (name, wire))
                .collect(),
            checkpoint_prompt,
            compacting,
            background_completion,
            skip_model,
        },
    ))
}

const RESUME_PROMPT: &str = "<resume>\nContinue the unfinished task from the current conversation state. Use the latest workspace context, make concrete progress toward the user's request, and do not repeat work that is already complete.\n</resume>";

fn compile_resume_messages(
    request_id: &str,
    request_context: &pb::RequestContext,
    history: &[CanonicalMessage],
    has_pending_tool_round: bool,
    assistant_terminated: bool,
    context_window_tokens: Option<u64>,
) -> Result<Vec<CanonicalMessage>> {
    let event_id = format!("resume:{request_id}");
    let mut messages = break_messages::compile_request_context(
        &event_id,
        request_context,
        history,
        context_window_tokens,
    )?
    .into_iter()
    .collect::<Vec<_>>();
    // The run engine already appends a transient continuation tail when the
    // committed history ends with the assistant; only add the resume prompt
    // when that tail would not be produced.
    if !has_pending_tool_round && !assistant_terminated {
        messages.push(CanonicalMessage::text(
            format!("resume-prompt:{request_id}"),
            Role::User,
            Origin::Prompt,
            RESUME_PROMPT,
        ));
    }
    Ok(messages)
}

/// Applies the system-prompt plugin options to the compiled instructions.
/// Ported from magpie's middleware:
/// <https://github.com/magpie-community/plugins/tree/main/packages/system-prompt>
/// A request with no prompt gets ours. One that has its own keeps it unless
/// `override` is on, then ours is appended (default, preserving the agent's
/// cache prefix) or prepended.
fn apply_plugin_system_prompt(
    prompt: &mut PromptSpec,
    options: &SystemPromptOptions,
    agent: &str,
    model: &str,
) {
    if let Some(instructions) = options.apply(&prompt.instructions, agent, model) {
        prompt.instructions = instructions;
    }
}

fn runtime_message_text(message: &CanonicalMessage) -> Result<String> {
    let MessageContent::Parts { parts } = &message.content else {
        return Err(Error::Protocol(
            "stored runtime message does not contain parts".into(),
        ));
    };
    let Some(ContentPart::Text { text }) = parts.first() else {
        return Err(Error::Protocol(
            "stored runtime message does not start with text".into(),
        ));
    };
    Ok(text.clone())
}

fn validate_prompt_root(messages: &[CanonicalMessage]) -> Result<()> {
    let prompts = messages
        .iter()
        .filter(|message| message.role == Role::System && message.origin == Origin::Prompt)
        .collect::<Vec<_>>();
    let [prompt] = prompts.as_slice() else {
        return Err(Error::Protocol(format!(
            "Cursor history contains {} system prompt roots",
            prompts.len()
        )));
    };
    let MessageContent::Parts { parts } = &prompt.content else {
        return Err(Error::Protocol(
            "Cursor system prompt root is not textual content".into(),
        ));
    };
    let [ContentPart::Text { .. }] = parts.as_slice() else {
        return Err(Error::Protocol(
            "Cursor system prompt root is not one text part".into(),
        ));
    };
    Ok(())
}

fn execution_run_id(request_id: &str) -> RunId {
    let execution_id = Uuid::new_v4().simple().to_string();
    RunId::new(format!("{request_id}:{}", &execution_id[..8]))
}

fn action(request: &pb::AgentRunRequest) -> Result<ActionProjection> {
    let conversation_mode = request
        .conversation_state
        .as_ref()
        .and_then(|state| state.mode);
    let mode = conversation_mode.unwrap_or(pb::AgentMode::Agent as i32);
    let Some(action) = request
        .action
        .as_ref()
        .and_then(|action| action.action.as_ref())
    else {
        return Ok(ActionProjection {
            mode,
            turn_user: None,
            action_context: String::new(),
            event_id: None,
            input_id: None,
            starts_turn: false,
            compacting: false,
            background_completion: false,
        });
    };
    match action {
        pb::conversation_action::Action::UserMessageAction(action) => {
            let mut user = action.user_message.clone().ok_or_else(|| {
                Error::Protocol("Cursor user message action has no UserMessage".into())
            })?;
            if user.message_id.is_empty() {
                // Subagent kickoff actions arrive without a message id. Derive a
                // stable one so retries of the same action dedupe instead of failing.
                user.message_id = super::user_message_id(&user);
            }
            let mode = if user.mode == pb::AgentMode::Unspecified as i32 {
                conversation_mode.unwrap_or(user.mode)
            } else {
                user.mode
            };
            if user.text.trim() == "/summarize" {
                return Ok(ActionProjection {
                    mode,
                    turn_user: Some(user),
                    action_context: String::new(),
                    event_id: None,
                    input_id: None,
                    starts_turn: false,
                    compacting: true,
                    background_completion: false,
                });
            }
            let mut context = action
                .prepend_user_messages
                .iter()
                .map(|message| message.text.trim())
                .filter(|text| !text.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>();
            context.extend(
                user.subagent_system_reminder
                    .iter()
                    .filter(|text| !text.is_empty())
                    .cloned(),
            );
            let input_id = format!("cursor:user:{}", user.message_id);
            Ok(ActionProjection {
                mode,
                turn_user: Some(user),
                action_context: context.join("\n\n"),
                event_id: None,
                input_id: Some(input_id),
                starts_turn: true,
                compacting: false,
                background_completion: false,
            })
        }
        pb::conversation_action::Action::BackgroundTaskCompletionAction(action) => {
            let projection = insert_messages::project(action, mode)?;
            let event_id = projection.turn_user.message_id.clone();
            Ok(ActionProjection {
                mode,
                action_context: projection.context,
                event_id: Some(event_id),
                input_id: None,
                turn_user: Some(projection.turn_user),
                starts_turn: true,
                compacting: false,
                background_completion: true,
            })
        }
        pb::conversation_action::Action::ExecutePlanAction(action) => execute_plan(action),
        pb::conversation_action::Action::SummarizeAction(_) => Ok(ActionProjection {
            mode,
            turn_user: None,
            action_context: String::new(),
            event_id: None,
            input_id: None,
            starts_turn: false,
            compacting: true,
            background_completion: false,
        }),
        _ => Ok(ActionProjection {
            mode,
            turn_user: None,
            action_context: String::new(),
            event_id: None,
            input_id: None,
            starts_turn: false,
            compacting: false,
            background_completion: false,
        }),
    }
}

fn execute_plan(action: &pb::ExecutePlanAction) -> Result<ActionProjection> {
    let plan = action
        .plan_file_content
        .as_deref()
        .or_else(|| action.plan.as_ref().map(|plan| plan.plan.as_str()))
        .filter(|plan| !plan.trim().is_empty())
        .ok_or_else(|| Error::Protocol("ExecutePlan is missing plan content".into()))?;
    let source = action
        .plan_file_uri
        .as_deref()
        .or(action.plan_file_path.as_deref())
        .filter(|source| !source.is_empty());
    let action_context = match source {
        Some(source) => {
            format!("<approved_plan>\n<plan_file>{source}</plan_file>\n{plan}\n</approved_plan>")
        }
        None => format!("<approved_plan>\n{plan}\n</approved_plan>"),
    };
    let identity = BlobId::digest(
        format!(
            "{}\0{}\0{}\0{}\0{}",
            action.execution_mode,
            action.plan_id.as_deref().unwrap_or_default(),
            action.kickoff_message_id.as_deref().unwrap_or_default(),
            source.unwrap_or_default(),
            plan,
        )
        .as_bytes(),
    )
    .to_base64();
    let event_id = format!("execute-plan:{identity}");
    Ok(ActionProjection {
        mode: action.execution_mode,
        turn_user: Some(pb::UserMessage {
            text: "Execute the approved plan.".into(),
            message_id: event_id.clone(),
            mode: action.execution_mode,
            ..Default::default()
        }),
        action_context,
        event_id: Some(event_id),
        input_id: None,
        starts_turn: true,
        compacting: false,
        background_completion: false,
    })
}

pub(super) fn mode_from_proto(mode: i32) -> Result<Mode> {
    let mode = pb::AgentMode::try_from(mode)
        .map_err(|_| Error::Protocol(format!("unknown Cursor agent mode: {mode}")))?;
    match mode {
        pb::AgentMode::Agent => Ok(Mode::Agent),
        pb::AgentMode::Ask => Ok(Mode::Ask),
        pb::AgentMode::Plan => Ok(Mode::Plan),
        pb::AgentMode::Debug => Ok(Mode::Debug),
        pb::AgentMode::Multitask => Ok(Mode::Multitask),
        pb::AgentMode::Project => Ok(Mode::Projects),
        mode => Err(Error::Protocol(format!(
            "unsupported Cursor agent mode: {}",
            mode.as_str_name()
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_context(
    request: &pb::AgentRunRequest,
    request_context: &pb::RequestContext,
    conversation_id: &ConversationId,
    model: &ModelSpec,
    subagent_models: SubagentModelRegistry,
    subagents_disabled: bool,
    overrides: &[(
        crate::model::SubagentKind,
        crate::model::SubagentModelOverride,
    )],
    tools: &[crate::model::ToolDefinition],
    subagent_model_choices: crate::cursor::tools::subagent_models::SubagentModelChoices,
    goal: GoalHandle,
    auto_review: Option<AutoReviewContext>,
    local_rules_dir: Option<&std::path::Path>,
) -> ExecContext {
    let subagent_overrides = overrides
        .iter()
        .map(|(kind, value)| {
            let selection = match value {
                crate::model::SubagentModelOverride::Explicit(model) => {
                    SubagentModel::Model(model.clone())
                }
                crate::model::SubagentModelOverride::Inherit => SubagentModel::Model(model.clone()),
                crate::model::SubagentModelOverride::Disabled => SubagentModel::Disabled,
            };
            (kind.clone(), selection)
        })
        .collect();
    ExecContext {
        conversation_id: conversation_id.to_string(),
        root_conversation_id: request
            .conversation_group_id
            .clone()
            .unwrap_or_else(|| conversation_id.to_string()),
        local_rules_dir: local_rules_dir.map(std::path::PathBuf::from),
        default_subagent_model: model.model_id.clone(),
        subagent_overrides,
        subagent_model_choices,
        subagent_models,
        allow_subagents: request.subagent_type_name.is_none() && !subagents_disabled,
        subagents_disabled,
        terminals_folder: request_context
            .env
            .as_ref()
            .map(|env| env.terminals_folder.clone())
            .unwrap_or_default(),
        admin_command_denylist: request_context.admin_command_denylist.clone(),
        hooks: request_context
            .hooks_config
            .as_ref()
            .map(|config| config.configured_steps.clone())
            .unwrap_or_default(),
        mcp_routes: context::meta_mcp_routes(request_context),
        auto_review,
        tool_schemas: tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.parameters.clone()))
            .collect(),
        agent_session_id: request.agent_session_id.clone(),
        goal,
    }
}

fn is_goal_continuation(request: &pb::AgentRunRequest) -> bool {
    matches!(
        request
            .action
            .as_ref()
            .and_then(|action| action.action.as_ref()),
        Some(pb::conversation_action::Action::GoalContinuationAction(_))
    )
}

fn apply_subagent_model(model: &mut ModelSpec, selection: &ModelSpec) {
    if selection.model_id != model.model_id {
        tracing::debug!(
            child_model = %model.model_id,
            parent_model = %selection.model_id,
            "subagent variant targets a different model; not applying it"
        );
        return;
    }
    tracing::info!(
        model_id = %model.model_id,
        context_window_tokens = ?selection.context_window_tokens,
        reasoning_effort = ?selection.reasoning.effort,
        fast = selection.latency == ModelLatency::Fast,
        "applied parent subagent model variant"
    );
    if selection.context_window_tokens.is_some() {
        model.context_window_tokens = selection.context_window_tokens;
    }
    if selection.reasoning.effort.is_some() {
        model.reasoning.effort = selection.reasoning.effort.clone();
        model.reasoning.enabled = true;
    } else if selection.reasoning.enabled {
        model.reasoning.enabled = true;
    }
    if selection.latency == ModelLatency::Fast {
        model.latency = ModelLatency::Fast;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(
        prompt: &str,
        override_prompt: bool,
        position: system_prompt::SystemPromptPosition,
    ) -> SystemPromptOptions {
        SystemPromptOptions {
            system_prompt: prompt.into(),
            override_prompt,
            position,
            ..Default::default()
        }
    }

    #[test]
    fn plugin_system_prompt_uses_ours_when_the_agent_has_none() {
        let mut prompt = PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        };
        apply_plugin_system_prompt(
            &mut prompt,
            &options("Be brief.", false, Default::default()),
            "cursor",
            "m",
        );
        assert_eq!(prompt.instructions, "Be brief.");
    }

    #[test]
    fn plugin_system_prompt_keeps_the_agents_own_without_override() {
        let mut prompt = PromptSpec {
            instructions: "You code.".into(),
            tools: Vec::new(),
        };
        apply_plugin_system_prompt(
            &mut prompt,
            &options("Be brief.", false, Default::default()),
            "cursor",
            "m",
        );
        assert_eq!(prompt.instructions, "You code.");
    }

    #[test]
    fn plugin_system_prompt_override_appends_after_the_agents_own() {
        let mut prompt = PromptSpec {
            instructions: "You code.".into(),
            tools: Vec::new(),
        };
        apply_plugin_system_prompt(
            &mut prompt,
            &options("Be brief.", true, Default::default()),
            "cursor",
            "m",
        );
        assert_eq!(prompt.instructions, "You code.\nBe brief.");
    }

    #[test]
    fn plugin_system_prompt_override_prepends_before_the_agents_own() {
        let mut prompt = PromptSpec {
            instructions: "You code.".into(),
            tools: Vec::new(),
        };
        apply_plugin_system_prompt(
            &mut prompt,
            &options(
                "Be brief.",
                true,
                system_prompt::SystemPromptPosition::Prepend,
            ),
            "cursor",
            "m",
        );
        assert_eq!(prompt.instructions, "Be brief.\nYou code.");
    }

    #[test]
    fn plugin_system_prompt_respects_agent_and_model_filters() {
        let mut prompt = PromptSpec {
            instructions: String::new(),
            tools: Vec::new(),
        };
        let mut filtered = options("Be brief.", false, Default::default());
        filtered.agents = vec!["claude".into()];
        filtered.models = vec!["gemini-3.8-flash".into()];

        apply_plugin_system_prompt(&mut prompt, &filtered, "cursor", "google/gemini-3.8-flash");
        assert_eq!(prompt.instructions, "");

        apply_plugin_system_prompt(&mut prompt, &filtered, "claude", "google/gemini-3.8-pro");
        assert_eq!(prompt.instructions, "");

        apply_plugin_system_prompt(&mut prompt, &filtered, "claude", "google/Gemini-3.8-Flash");
        assert_eq!(prompt.instructions, "Be brief.");
    }

    #[test]
    fn blank_plugin_system_prompt_leaves_instructions_untouched() {
        let mut prompt = PromptSpec {
            instructions: "base instructions".into(),
            tools: Vec::new(),
        };
        apply_plugin_system_prompt(
            &mut prompt,
            &options("", true, Default::default()),
            "cursor",
            "m",
        );
        assert_eq!(prompt.instructions, "base instructions");
    }

    fn user_message_request(
        subagent_type_name: Option<&str>,
        run_id: Option<&str>,
        message_id: &str,
    ) -> pb::AgentRunRequest {
        pb::AgentRunRequest {
            subagent_type_name: subagent_type_name.map(str::to_string),
            run_id: run_id.map(str::to_string),
            action: Some(pb::ConversationAction {
                action: Some(pb::conversation_action::Action::UserMessageAction(
                    pb::UserMessageAction {
                        user_message: Some(pb::UserMessage {
                            text: "Inspect the workspace".into(),
                            message_id: message_id.into(),
                            mode: pb::AgentMode::Agent as i32,
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                )),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn subagent_message_without_id_falls_back_to_content_digest() {
        let request = user_message_request(Some("explore"), Some("child-run-1"), "");
        for _ in 0..2 {
            let projection = action(&request).expect("subagent request should start");
            let message_id = projection.turn_user.unwrap().message_id;
            assert!(message_id.starts_with("derived:"));
            assert_eq!(
                projection.input_id.as_deref(),
                Some(format!("cursor:user:{message_id}").as_str())
            );
        }
    }

    #[test]
    fn missing_root_message_id_falls_back_to_content_digest() {
        let request = user_message_request(None, Some("root-run-1"), "");
        let projection = action(&request).expect("content digest should anchor the message");
        assert!(projection
            .turn_user
            .unwrap()
            .message_id
            .starts_with("derived:"));
    }

    #[test]
    fn subagent_without_message_or_run_id_still_starts() {
        let request = user_message_request(Some("explore"), None, "");
        let projection = action(&request).expect("content digest should anchor the message");
        assert!(projection
            .turn_user
            .unwrap()
            .message_id
            .starts_with("derived:"));
    }

    #[test]
    fn supplied_subagent_message_id_is_preserved() {
        let request = user_message_request(Some("explore"), Some("child-run-1"), "message-1");
        assert_eq!(
            action(&request).unwrap().turn_user.unwrap().message_id,
            "message-1"
        );
    }
}

#[cfg(test)]
mod subagent_variant_tests {
    use super::*;
    use crate::model::ReasoningSpec;

    fn selection(
        model_id: &str,
        context_window_tokens: Option<u64>,
        effort: Option<&str>,
        latency: ModelLatency,
    ) -> ModelSpec {
        ModelSpec {
            model_id: model_id.into(),
            display_name: None,
            reasoning: ReasoningSpec {
                enabled: effort.is_some(),
                effort: effort.map(str::to_string),
            },
            latency,
            max_output_tokens: None,
            context_window_tokens,
            supports_image_generation: false,
            extra_params: serde_json::json!({}),
        }
    }

    #[test]
    fn parent_selection_overrides_configured_child_defaults() {
        let mut child = selection(
            "model-hash",
            Some(256_000),
            Some("high"),
            ModelLatency::Standard,
        );
        let parent = selection(
            "model-hash",
            Some(1_000_000),
            Some("max"),
            ModelLatency::Fast,
        );

        apply_subagent_model(&mut child, &parent);

        assert_eq!(child.context_window_tokens, Some(1_000_000));
        assert_eq!(child.reasoning.effort.as_deref(), Some("max"));
        assert!(child.reasoning.enabled);
        assert_eq!(child.latency, ModelLatency::Fast);
    }

    #[test]
    fn selection_for_a_different_model_is_ignored() {
        let mut child = selection(
            "model-a",
            Some(256_000),
            Some("high"),
            ModelLatency::Standard,
        );
        let parent = selection("model-b", Some(1_000_000), Some("max"), ModelLatency::Fast);

        apply_subagent_model(&mut child, &parent);

        assert_eq!(child.model_id, "model-a");
        assert_eq!(child.context_window_tokens, Some(256_000));
        assert_eq!(child.reasoning.effort.as_deref(), Some("high"));
        assert_eq!(child.latency, ModelLatency::Standard);
    }

    #[test]
    fn unspecified_parent_fields_do_not_clear_child_defaults() {
        let mut child = selection(
            "model-hash",
            Some(256_000),
            Some("high"),
            ModelLatency::Fast,
        );
        let parent = selection("model-hash", None, None, ModelLatency::Standard);

        apply_subagent_model(&mut child, &parent);

        assert_eq!(child.context_window_tokens, Some(256_000));
        assert_eq!(child.reasoning.effort.as_deref(), Some("high"));
        assert_eq!(child.latency, ModelLatency::Fast);
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;

    fn resume_request() -> pb::AgentRunRequest {
        pb::AgentRunRequest {
            action: Some(pb::ConversationAction {
                action: Some(pb::conversation_action::Action::ResumeAction(
                    pb::ResumeAction {
                        request_context: Some(pb::RequestContext {
                            env: Some(pb::RequestContextEnv {
                                shell: "pwsh".into(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                    },
                )),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn resume_action_context_and_continuation_reach_history() {
        let request = resume_request();
        let request_context =
            context::request_context(&request).expect("resume context must be consumable");
        assert_eq!(request_context.env.as_ref().unwrap().shell, "pwsh");

        let messages =
            compile_resume_messages("resume-request", request_context, &[], false, false, None)
                .unwrap();
        assert!(messages
            .iter()
            .any(|message| message.message_id == "request-context:resume:resume-request"));
        assert_eq!(
            messages.last().unwrap().message_id,
            "resume-prompt:resume-request"
        );

        let pending =
            compile_resume_messages("resume-request", request_context, &[], true, false, None)
                .unwrap();
        assert!(!pending
            .iter()
            .any(|message| message.message_id.starts_with("resume-prompt:")));

        let assistant_terminated = [CanonicalMessage::text(
            "assistant",
            Role::Assistant,
            Origin::Assistant,
            "done",
        )];
        let tail = compile_resume_messages(
            "resume-request",
            request_context,
            &assistant_terminated,
            false,
            true,
            None,
        )
        .unwrap();
        assert!(!tail
            .iter()
            .any(|message| message.message_id.starts_with("resume-prompt:")));
    }
}
