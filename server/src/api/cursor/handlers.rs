//! Implements Cursor HTTP endpoints outside the Agent Run stream.
use std::sync::Arc;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{DefaultBodyLimit, Extension, State},
    http::{header, HeaderMap, HeaderValue, Request, Response, StatusCode},
    routing::{get, post},
    Router,
};
use bytes::Bytes as BytesBuffer;
use futures_util::StreamExt;
use tower_http::decompression::RequestDecompressionLayer;

use crate::{
    api::cursor::{
        bidi,
        proxy::{self, CursorProxy},
        run_http2, run_sse,
    },
    cursor::{
        inference::{
            decode_append,
            upstream_sse::{prepare_upstream_headers, UpstreamRewrite},
            upstream_wire, InferenceRoute, InferenceService,
        },
        protocol::{
            connect,
            proto::{agent::v1 as agent, aiserver::v1 as ai, inference},
        },
        services::{
            account, analytics, commit_message, compatibility, conversation_title,
            entitlement::FreeEntitlementCache, knowledge, model_catalog,
            official_catalog::OfficialCatalog, review, server_config, tab,
        },
        transport::{TransportParent, TransportRegistry},
    },
    Result,
};

const CURSOR_RENDERER_ORIGIN: &str = "vscode-file://vscode-app";
const MAX_REQUEST_BODY_BYTES: usize = 64 << 20;

/// Cursor's two HTTP entrances. They share one inference service, so a
/// conversation is routed to the same place whichever entrance it arrives on.
pub struct CursorRouters {
    /// The local port. Unknown calls go to `api2.cursor.sh`.
    pub main: Router,
    /// The HTTP/2 agent listener. Unknown calls go to `agentn.api5.cursor.sh`.
    pub agent: Router,
}

pub fn routers(
    registry: TransportRegistry,
    clients: crate::network::NetworkClients,
    store: crate::store::Store,
) -> Result<CursorRouters> {
    let proxy = CursorProxy::cursor(clients.clone());
    let knowledge = knowledge::KnowledgeService::managed()?;
    let (main, inference) = router_with_proxy(registry.clone(), proxy.clone(), knowledge, store);
    Ok(CursorRouters {
        main,
        agent: run_http2::router(registry, clients, (*inference).clone(), proxy),
    })
}

fn router_with_proxy(
    registry: TransportRegistry,
    proxy: CursorProxy,
    knowledge_service: knowledge::KnowledgeService,
    store: crate::store::Store,
) -> (Router, Arc<InferenceService>) {
    let free_entitlements = FreeEntitlementCache::default();
    let official_catalog = OfficialCatalog::new();
    let inference_service =
        InferenceService::new(registry.clone(), official_catalog.clone(), proxy.clone());
    let agent_route = run_http2::run_route(registry.clone(), proxy.network().clone());
    let router = Router::new()
        .route("/__byok-api__/healthz", get(health))
        .route("/agent.v1.AgentService/RunSSE", post(run_sse_handler))
        .route(
            "/aiserver.v1.InferenceService/RunInferenceSSE",
            post(run_inference_sse_handler),
        )
        .route(
            "/aiserver.v1.InferenceService/RunInference",
            post(run_inference_bidi),
        )
        .route("/aiserver.v1.BidiService/BidiAppend", post(bidi_handler))
        .route(
            "/aiserver.v1.AiService/StreamBugBotAgentic",
            post(review::stream_bug_bot_agentic_handler),
        )
        .route(
            "/aiserver.v1.AiService/StreamBugBotAgenticSSE",
            post(review::stream_bug_bot_agentic_sse_handler),
        )
        .route(
            "/aiserver.v1.AiService/StreamBugBotAgenticPoll",
            post(review::stream_bug_bot_agentic_poll_handler),
        )
        .route(
            "/aiserver.v1.AiService/AvailableDocs",
            post(compatibility::available_docs),
        )
        .route(
            "/aiserver.v1.DashboardService/GetEffectiveUserPlugins",
            post(compatibility::effective_user_plugins),
        )
        .route(
            "/aiserver.v1.DashboardService/GetTeamReposOrEmptyIfNotInTeam",
            post(compatibility::team_configuration),
        )
        .route(
            "/aiserver.v1.DashboardService/GetTeamAdminSettingsOrEmptyIfNotInTeam",
            post(compatibility::team_configuration),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserPrivacyMode",
            post(compatibility::user_privacy_mode),
        )
        .route(
            "/aiserver.v1.FileSyncService/FSIsEnabledForUser",
            post(compatibility::file_sync_enabled),
        )
        .route(
            "/aiserver.v1.AiService/CppEditHistoryStatus",
            post(compatibility::cpp_edit_history_status),
        )
        .route(
            "/agent.v1.AgentService/WarmUp",
            post(compatibility::warm_up),
        )
        .route(
            "/agent.v1.AgentService/ListLocalSubscriptionTools",
            post(compatibility::list_local_subscription_tools),
        )
        .route(
            "/agent.v1.AgentService/CallLocalSubscriptionTool",
            post(compatibility::call_local_subscription_tool),
        )
        .route(
            "/agent.v1.AgentService/StreamLocalAgentMailbox",
            post(compatibility::stream_local_agent_mailbox),
        )
        .route(
            "/agent.v1.AgentService/UpdateConversationMetadata",
            post(compatibility::update_conversation_metadata),
        )
        .route(
            "/aiserver.v1.AiService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.ServerConfigService/GetServerConfig",
            post(server_config::get),
        )
        .route(
            "/aiserver.v1.AiService/AvailableModels",
            post(model_catalog::available_models),
        )
        .route(
            "/agent.v1.AgentService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/GetUsableModels",
            post(model_catalog::usable_models),
        )
        .route(
            "/aiserver.v1.AiService/WriteGitCommitMessage",
            post(commit_message::write_git_commit_message),
        )
        .route(
            "/aiserver.v1.AiService/NameTab",
            post(conversation_title::name_tab),
        )
        .route(
            "/aiserver.v1.NetworkService/IsConnected",
            post(is_connected),
        )
        .route(
            "/agent.v1.AgentService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelForCli",
            post(model_catalog::default_model_for_cli),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModel",
            post(model_catalog::default_model),
        )
        .route(
            "/aiserver.v1.AiService/GetDefaultModelNudgeData",
            post(model_catalog::default_model_nudge),
        )
        .route(
            "/agent.v1.AgentService/GetAllowedModelIntents",
            post(model_catalog::get_allowed_model_intents),
        )
        .route(
            "/aiserver.v1.AuthService/GetEmail",
            post(account::get_email),
        )
        .route(
            "/aiserver.v1.AuthService/GetUserMeta",
            post(account::get_user_meta),
        )
        .route("/aiserver.v1.DashboardService/GetMe", post(account::get_me))
        .route(
            "/aiserver.v1.DashboardService/GetTeams",
            post(account::get_teams),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUserProfile",
            post(account::get_user_profile),
        )
        .route(
            "/aiserver.v1.DashboardService/GetCurrentPeriodUsage",
            post(account::current_period_usage),
        )
        .route(
            "/aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants",
            post(account::usage_limit_status),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseAdd",
            post(knowledge::add),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseList",
            post(knowledge::list),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseUpdate",
            post(knowledge::update),
        )
        .route(
            "/aiserver.v1.AiService/KnowledgeBaseRemove",
            post(knowledge::remove),
        )
        .route(
            analytics::BOOTSTRAP_STATSIG_PATH,
            post(analytics::bootstrap_statsig),
        )
        .route("/auth/full_stripe_profile", get(account::stripe_profile))
        .route("/auth/stripe_profile", get(account::stripe_profile))
        .merge(tab::router())
        .route_layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .route_layer(RequestDecompressionLayer::new())
        .fallback(proxy::forward)
        .method_not_allowed_fallback(proxy::forward)
        .layer(axum::middleware::from_fn(native_origin_gate))
        .layer(Extension(proxy))
        .layer(Extension(store))
        .layer(Extension(knowledge_service))
        .layer(Extension(free_entitlements))
        .layer(Extension(inference_service.clone()))
        .layer(Extension(official_catalog))
        .with_state(registry)
        .merge(agent_route);
    (router, Arc::new(inference_service))
}

async fn native_origin_gate(
    request: Request<Body>,
    next: axum::middleware::Next,
) -> Response<Body> {
    if allowed_native_origin(request.headers()) {
        return next.run(request).await;
    }
    let mut response = Response::new(Body::from(
        r#"{"code":"permission_denied","message":"BYOK requests must originate from the Cursor desktop application"}"#,
    ));
    *response.status_mut() = StatusCode::FORBIDDEN;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn allowed_native_origin(headers: &HeaderMap) -> bool {
    let origins = headers.get_all(header::ORIGIN).iter().collect::<Vec<_>>();
    if origins.is_empty() {
        // 浏览器不能自行设置 Sec-Fetch-Site;没有 Origin 时用它拦截跨站请求。
        return !headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("cross-site"));
    }
    origins.len() == 1 && origins[0].to_str().ok() == Some(CURSOR_RENDERER_ORIGIN)
}

async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// `NetworkService/IsConnected` probe. Cursor's always-local extension checks
/// connectivity roughly 10s after any slow request starts; a 404/error here is
/// treated as "network disconnected" and aborts in-flight work (e.g. commit
/// message generation) even while the model is still streaming. Always answer
/// connected with an empty `IsConnectedResponse` so local BYOK generation is
/// never cancelled by this probe.
async fn is_connected() -> Result<Response<Body>> {
    let payload = connect::encode_message(&ai::IsConnectedResponse {})?;
    let mut response = Response::new(Body::from(payload));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/proto"),
    );
    Ok(response)
}

fn extract_sse_request_id(body: &[u8]) -> Result<String> {
    match connect::decode_unary::<agent::BidiRequestId>(body) {
        Ok(request) if !request.request_id.is_empty() => Ok(request.request_id),
        Ok(_) => upstream_wire::sniff_bidi_request_id(body)
            .ok_or_else(|| crate::Error::Protocol("SSE request_id is required".into())),
        Err(error) => upstream_wire::sniff_bidi_request_id(body).ok_or(error),
    }
}

async fn fail_open_upstream(
    inference_service: &InferenceService,
    registry: &TransportRegistry,
    request_id: &str,
) {
    inference_service.mark_upstream(request_id);
    registry.mark_upstream(request_id).await;
}

async fn run_sse_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let request_id = match extract_sse_request_id(&body) {
        Ok(request_id) => request_id,
        Err(error)
            if !body.is_empty()
                && !crate::local_app::request_uses_local_cursor_token(&parts.headers) =>
        {
            tracing::warn!(
                %error,
                "RunSSE request_id decode failed; failing open to Cursor upstream"
            );
            return proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    let route = tokio::time::timeout(
        // Cursor opens RunSSE and BidiAppend as separate requests. Under a
        // transient local stall the append can arrive well after 30s; waiting
        // longer avoids a spurious error and a client reconnect loop.
        std::time::Duration::from_secs(60),
        registry.wait_route(&request_id),
    )
    .await
    .map_err(|_| {
        crate::Error::Protocol(format!(
            "RunSSE {request_id} timed out waiting for the first BidiAppend"
        ))
    })?;
    let trace = registry.trace(&request_id);
    trace.resume();
    trace.request(
        "run_sse_request",
        body.clone(),
        serde_json::json!({"request_id": request_id}),
    );
    match route {
        crate::cursor::transport::TransportRoute::Local => {
            run_sse::stream(&registry, &request_id).await
        }
        crate::cursor::transport::TransportRoute::Upstream(generation) => {
            let response = proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await?;
            Ok(run_sse::upstream(registry, request_id, generation, response, Some(trace)).await)
        }
    }
}

async fn run_inference_sse_handler(
    State(registry): State<TransportRegistry>,
    Extension(inference_service): Extension<InferenceService>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let request_id = match extract_sse_request_id(&body) {
        Ok(request_id) => request_id,
        Err(error)
            if !body.is_empty()
                && !crate::local_app::request_uses_local_cursor_token(&parts.headers) =>
        {
            tracing::warn!(
                %error,
                "RunInferenceSSE request_id decode failed; failing open to Cursor upstream"
            );
            return proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
        }
        Err(error) => return Err(error),
    };
    match inference_service.wait_route(&request_id).await {
        InferenceRoute::Upstream => {
            let models = registry.store().models().await.unwrap_or_default();
            let token = OfficialCatalog::token_key(&parts.headers);
            let reserved = inference_service.catalog().slug_set(token);
            let byok = crate::cursor::tools::subagent_models::byok_policies(&models, &reserved);
            let mut request = Request::from_parts(parts, Body::from(body));
            prepare_upstream_headers(request.headers_mut());
            let upstream = proxy::forward(Extension(proxy.clone()), request).await?;
            let status = upstream.status();
            let headers = upstream.headers().clone();
            let mut rewrite =
                UpstreamRewrite::new(byok, inference_service.catalog().clone(), token);
            let stream = async_stream::stream! {
                let mut upstream = upstream.into_body().into_data_stream();
                while let Some(chunk) = upstream.next().await {
                    match chunk {
                        Ok(bytes) => {
                            match rewrite.ingest(bytes.clone()) {
                                Ok(frames) => {
                                    for frame in frames {
                                        yield Ok::<BytesBuffer, std::convert::Infallible>(frame);
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "upstream RunInference rewrite failed");
                                    yield Ok(bytes);
                                }
                            }
                        }
                        Err(error) => {
                            tracing::warn!(?error, "upstream RunInference stream ended with error");
                            return;
                        }
                    }
                }
            };
            let mut response = Response::new(Body::from_stream(stream));
            *response.status_mut() = status;
            *response.headers_mut() = headers;
            Ok(response)
        }
        InferenceRoute::Local(run) => {
            let (mut receiver, subscription) = inference_service.subscribe(request_id, &run);
            let stream = async_stream::stream! {
                let _subscription = subscription;
                while let Some(frame) = receiver.recv().await {
                    let complete = frame.first().is_some_and(|flag| flag & connect::END_STREAM_FLAG != 0);
                    yield Ok::<BytesBuffer, std::convert::Infallible>(frame);
                    if complete {
                        return;
                    }
                }
            };
            let mut response = Response::new(Body::from_stream(stream));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            response
                .headers_mut()
                .insert("connect-protocol-version", HeaderValue::from_static("1"));
            Ok(response)
        }
    }
}

static NEXT_BIDI_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Cursor's HTTP/2 agent transport streams `RunInferenceClientMessage` frames
/// on this bidi RPC. Start the run from the first frame, forward later client
/// frames, and stream the server frames the same way the SSE route does.
pub(super) async fn run_inference_bidi(
    Extension(inference_service): Extension<InferenceService>,
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = request.into_parts();
    let request_id = header_text(&parts.headers, "x-request-id")?
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "run-inference-{}-{}",
                std::process::id(),
                NEXT_BIDI_RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )
        });
    let mut body_stream = body.into_data_stream();
    let mut decoder = connect::FrameDecoder::new();
    let mut consumed: Vec<Bytes> = Vec::new();
    let first = loop {
        let Some(chunk) = body_stream.next().await else {
            return Err(crate::Error::Protocol(
                "RunInference body ended before the first frame".into(),
            ));
        };
        let chunk = chunk.map_err(|error| {
            crate::Error::Protocol(format!("RunInference body read failed: {error}"))
        })?;
        consumed.push(chunk.clone());
        let frames = decoder.push(chunk)?;
        if let Some((flags, payload, _)) = frames.into_iter().next() {
            if flags & connect::END_STREAM_FLAG != 0 {
                return Err(crate::Error::Protocol(
                    "RunInference stream ended before a run request".into(),
                ));
            }
            break connect::decompress_payload(flags, payload)?;
        }
    };
    let message = decode_append(&first)?;
    let route = inference_service
        .begin(&request_id, &message, &parts.headers)
        .await?;
    match route {
        InferenceRoute::Local(run) => {
            run.append(0, message).await?;
            let pump_run = run.clone();
            let mut pump_decoder = decoder;
            let mut seqno = 1_i64;
            tokio::spawn(async move {
                while let Some(chunk) = body_stream.next().await {
                    let Ok(chunk) = chunk else { break };
                    let Ok(frames) = pump_decoder.push(chunk) else {
                        break;
                    };
                    for (flags, payload, _) in frames {
                        if flags & connect::END_STREAM_FLAG != 0 {
                            continue;
                        }
                        let Ok(payload) = connect::decompress_payload(flags, payload) else {
                            return;
                        };
                        let Ok(message) = decode_append(&payload) else {
                            return;
                        };
                        if pump_run.append(seqno, message).await.is_err() {
                            return;
                        }
                        seqno += 1;
                    }
                }
            });
            let (mut receiver, subscription) = inference_service.subscribe(request_id, &run);
            let stream = async_stream::stream! {
                let _subscription = subscription;
                while let Some(frame) = receiver.recv().await {
                    let complete = frame
                        .first()
                        .is_some_and(|flag| flag & connect::END_STREAM_FLAG != 0);
                    yield Ok::<BytesBuffer, std::convert::Infallible>(frame);
                    if complete {
                        return;
                    }
                }
            };
            let mut response = Response::new(Body::from_stream(stream));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/connect+proto"),
            );
            Ok(response)
        }
        InferenceRoute::Upstream => {
            let stream = async_stream::stream! {
                for chunk in consumed {
                    yield Ok::<Bytes, std::io::Error>(chunk);
                }
                while let Some(chunk) = body_stream.next().await {
                    yield chunk.map_err(std::io::Error::other);
                }
            };
            let mut request = Request::from_parts(parts, Body::from_stream(stream));
            prepare_upstream_headers(request.headers_mut());
            proxy::forward(Extension(proxy), request).await
        }
    }
}

struct ParsedBidiEnvelope {
    request_id: String,
    append_seqno: i64,
    payload: Vec<u8>,
}

enum EnvelopeParse {
    Parsed(ParsedBidiEnvelope),
    FailOpenUpstream(crate::Error),
}

fn parse_bidi_envelope(body: &[u8], can_fail_open: bool) -> Result<EnvelopeParse> {
    match connect::decode_unary::<ai::BidiAppendRequest>(body) {
        Ok(request) => {
            let request_id = request
                .request_id
                .as_ref()
                .map(|id| id.request_id.as_str())
                .filter(|id| !id.is_empty());
            let Some(request_id) = request_id else {
                if can_fail_open
                    && !body.is_empty()
                    && request.data.is_empty()
                    && request.data_binary.is_empty()
                    && request.append_seqno == 0
                {
                    return Ok(EnvelopeParse::FailOpenUpstream(crate::Error::Protocol(
                        "BidiAppend request_id missing on unrecognized envelope".into(),
                    )));
                }
                return Err(crate::Error::Protocol(
                    "BidiAppend request_id is required".into(),
                ));
            };
            let payload = match (request.data.is_empty(), request.data_binary.is_empty()) {
                (true, false) => request.data_binary,
                (false, true) => hex::decode(&request.data).map_err(|error| {
                    crate::Error::Protocol(format!("invalid BidiAppend hex: {error}"))
                })?,
                (true, true) => {
                    return Err(crate::Error::Protocol(
                        "BidiAppend contains no AgentClientMessage".into(),
                    ));
                }
                (false, false) => {
                    return Err(crate::Error::Protocol(
                        "BidiAppend contains both data and data_binary".into(),
                    ));
                }
            };
            Ok(EnvelopeParse::Parsed(ParsedBidiEnvelope {
                request_id: request_id.to_owned(),
                append_seqno: request.append_seqno,
                payload,
            }))
        }
        Err(error) => {
            if let Some(sniffed) = upstream_wire::sniff_bidi_append_envelope(body) {
                return Ok(EnvelopeParse::Parsed(ParsedBidiEnvelope {
                    request_id: sniffed.request_id,
                    append_seqno: 0,
                    payload: sniffed.payload,
                }));
            }
            if can_fail_open && !body.is_empty() {
                Ok(EnvelopeParse::FailOpenUpstream(error))
            } else {
                Err(error)
            }
        }
    }
}

fn decode_agent_append(
    request_id: &str,
    append_seqno: i64,
    payload: &[u8],
) -> Result<bidi::DecodedAppend> {
    use prost::Message;
    let message = agent::AgentClientMessage::decode(payload)?;
    Ok(bidi::DecodedAppend {
        request_id: request_id.to_owned(),
        seqno: append_seqno,
        payload_len: payload.len(),
        message,
    })
}

async fn bidi_handler(
    State(registry): State<TransportRegistry>,
    Extension(proxy): Extension<CursorProxy>,
    Extension(inference_service): Extension<InferenceService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let can_fail_open = !crate::local_app::request_uses_local_cursor_token(&parts.headers);
    let ParsedBidiEnvelope {
        request_id,
        append_seqno,
        payload,
    } = match parse_bidi_envelope(&body, can_fail_open)? {
        EnvelopeParse::Parsed(parsed) => parsed,
        EnvelopeParse::FailOpenUpstream(error) => {
            tracing::warn!(%error, "BidiAppend outer decode failed; failing open to Cursor upstream");
            return proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
        }
    };

    // Fast-path 0: the review protocol claimed this request ID (review start
    // or client exec result). Claimed review requests keep their route even
    // when review settings change mid-stream.
    if review::review_bidi_append(&request_id, append_seqno, &payload).await? {
        let mut response = Response::new(Body::empty());
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/proto"),
        );
        return Ok(response);
    }

    // Fast-path 1: already routed on InferenceService.
    match inference_service.route(&request_id) {
        Some(InferenceRoute::Local(run)) => {
            let message = decode_append(&payload)?;
            run.append(append_seqno, message).await?;
            let mut response = Response::new(Body::empty());
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/proto"),
            );
            return Ok(response);
        }
        Some(InferenceRoute::Upstream) => {
            inference_service.mark_upstream(&request_id);
            let finished = upstream_wire::sniff_client_finish_run(&payload);
            let response = proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
            if finished {
                inference_service.finish(&request_id);
            }
            return response;
        }
        None => {}
    }

    // Fast-path 2: already routed on the legacy TransportRegistry.
    if registry.local(&request_id).await.is_some() {
        let decoded = decode_agent_append(&request_id, append_seqno, &payload)?;
        let trace_metadata = decoded.trace_metadata();
        let trace = registry.trace(&decoded.request_id);
        trace.resume();
        let parent = match parent_headers(&parts.headers) {
            Ok(parent) => parent,
            Err(error) => {
                trace.request(
                    "bidi_request",
                    body,
                    trace_outcome(
                        trace_metadata,
                        false,
                        "invalid_parent",
                        Some(error.to_string()),
                    ),
                );
                return Err(error);
            }
        };
        match bidi::append(&registry, decoded, parent).await {
            Ok(_) => trace.request(
                "bidi_request",
                body,
                trace_outcome(trace_metadata, true, "local", None),
            ),
            Err(error) => {
                trace.request(
                    "bidi_request",
                    body,
                    trace_outcome(
                        trace_metadata,
                        false,
                        "command_rejected",
                        Some(error.to_string()),
                    ),
                );
                return Err(error);
            }
        }
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::OK;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/proto"),
        );
        return Ok(response);
    }

    if registry.upstream(&request_id).await {
        registry.mark_upstream(&request_id).await;
        let trace = registry.trace(&request_id);
        trace.resume();
        let trace_metadata = decode_agent_append(&request_id, append_seqno, &payload)
            .map(|decoded| decoded.trace_metadata())
            .unwrap_or_else(|_| {
                serde_json::json!({
                    "append_seqno": append_seqno,
                    "message_type": "raw_upstream_passthrough",
                })
            });
        trace.request(
            "bidi_request",
            body.clone(),
            trace_outcome(trace_metadata, true, "upstream", None),
        );
        return proxy::forward(
            Extension(proxy),
            Request::from_parts(parts, Body::from(body)),
        )
        .await;
    }

    // Route discovery for a new request_id.
    let inference_decode = decode_append(&payload);
    if let Ok(message) = &inference_decode {
        let starts_inference = matches!(
            message.message.as_ref(),
            Some(inference::run_inference_client_message::Message::RunRequest(run))
                if !run.conversation_id.is_empty()
                    && run.requested_model.as_ref().is_some_and(|model| !model.model_id.is_empty())
        );
        if starts_inference {
            let route = inference_service
                .begin(&request_id, message, &parts.headers)
                .await?;
            match route {
                InferenceRoute::Local(run) => {
                    run.append(append_seqno, message.clone()).await?;
                    let mut response = Response::new(Body::empty());
                    response.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/proto"),
                    );
                    return Ok(response);
                }
                InferenceRoute::Upstream => {
                    return proxy::forward(
                        Extension(proxy),
                        Request::from_parts(parts, Body::from(body)),
                    )
                    .await;
                }
            }
        }
    }

    if let Ok(mut decoded) = decode_agent_append(&request_id, append_seqno, &payload) {
        if let Some(requested) = decoded.model_id().map(str::to_owned) {
            let conversation_id = decoded.conversation_id().map(str::to_owned);
            let trace_metadata = decoded.trace_metadata();
            let trace = registry.trace(&decoded.request_id);
            let routing = registry.store().auto_routing_settings().await?;
            let resolved = if routing.auto_uses_custom {
                match resolve_agent_intent(registry.store(), registry.plugins(), &decoded.message)
                    .await
                {
                    Ok(resolved) => resolved,
                    Err(error) => {
                        trace.request(
                            "bidi_request",
                            body,
                            trace_outcome(
                                trace_metadata,
                                false,
                                "unresolved_auto",
                                Some(error.to_string()),
                            ),
                        );
                        return Err(error);
                    }
                }
            } else {
                None
            };
            let model_id = resolved.clone().unwrap_or(requested.clone());
            if let Some(resolved) = resolved.as_deref() {
                rewrite_agent_run_model(&mut decoded.message, &requested, resolved);
            }
            let local = is_local_model(registry.store(), &model_id).await?;
            if local {
                tracing::info!(
                    request_id = decoded.request_id,
                    model_id,
                    "routing Cursor Run to BYOK provider"
                );
            } else {
                tracing::info!(
                    request_id = decoded.request_id,
                    model_id,
                    "routing Cursor Run to Cursor upstream"
                );
            }
            trace.begin(
                conversation_id.as_deref(),
                if local {
                    "local_byok"
                } else {
                    "cursor_official"
                },
                Some(model_id.as_str()),
            );
            if !local {
                registry.mark_upstream(&decoded.request_id).await;
                trace.request(
                    "bidi_request",
                    body.clone(),
                    trace_outcome(trace_metadata, true, "upstream", None),
                );
                return proxy::forward(
                    Extension(proxy),
                    Request::from_parts(parts, Body::from(body)),
                )
                .await;
            }
            let parent = match parent_headers(&parts.headers) {
                Ok(parent) => parent,
                Err(error) => {
                    trace.request(
                        "bidi_request",
                        body,
                        trace_outcome(
                            trace_metadata,
                            false,
                            "invalid_parent",
                            Some(error.to_string()),
                        ),
                    );
                    return Err(error);
                }
            };
            match bidi::append(&registry, decoded, parent).await {
                Ok(_) => trace.request(
                    "bidi_request",
                    body,
                    trace_outcome(trace_metadata, true, "local", None),
                ),
                Err(error) => {
                    trace.request(
                        "bidi_request",
                        body,
                        trace_outcome(
                            trace_metadata,
                            false,
                            "command_rejected",
                            Some(error.to_string()),
                        ),
                    );
                    return Err(error);
                }
            }
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::OK;
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/proto"),
            );
            return Ok(response);
        }
    }

    // Tier 2: prost failed to decode a modified RunRequest, inspect model_id via raw TLV scan.
    if let Some(sniffed) = upstream_wire::sniff_client_run_start(&payload) {
        let is_local = inference_service
            .is_local_model(&sniffed.model_id, &parts.headers)
            .await
            .unwrap_or(false);
        if is_local {
            let reason = inference_decode
                .err()
                .map(|err| err.to_string())
                .unwrap_or_else(|| "incomplete RunRequest".into());
            return Err(crate::Error::Protocol(format!(
                "RunRequest for local BYOK model '{}' failed protobuf decode: {reason}",
                sniffed.model_id
            )));
        }
        if can_fail_open {
            tracing::warn!(
                request_id,
                model_id = %sniffed.model_id,
                "client RunRequest prost decode failed; TLV sniffer failing open to Cursor upstream"
            );
            fail_open_upstream(&inference_service, &registry, &request_id).await;
            return proxy::forward(
                Extension(proxy),
                Request::from_parts(parts, Body::from(body)),
            )
            .await;
        }
    }

    // Tier 3: ultimate fail-open for unrecognized or pre-start upstream BidiAppend payloads.
    if can_fail_open {
        tracing::warn!(
            request_id,
            payload_len = payload.len(),
            "unrecognized or non-start BidiAppend on new request_id; failing open to Cursor upstream"
        );
        fail_open_upstream(&inference_service, &registry, &request_id).await;
        return proxy::forward(
            Extension(proxy),
            Request::from_parts(parts, Body::from(body)),
        )
        .await;
    }

    let trace = registry.trace(&request_id);
    trace.resume();
    trace.request(
        "bidi_request",
        body,
        trace_outcome(
            serde_json::json!({
                "append_seqno": append_seqno,
                "message_type": "unrecognized",
            }),
            false,
            "missing_transport",
            None,
        ),
    );
    Err(crate::Error::Protocol(
        "first BidiAppend message must select a model".into(),
    ))
}

fn trace_outcome(
    mut metadata: serde_json::Value,
    accepted: bool,
    route_outcome: &str,
    error: Option<String>,
) -> serde_json::Value {
    if let Some(metadata) = metadata.as_object_mut() {
        metadata.insert("accepted".into(), accepted.into());
        metadata.insert("route_outcome".into(), route_outcome.into());
        if let Some(error) = error {
            metadata.insert("error".into(), error.into());
        }
    }
    metadata
}

async fn buffered(request: Request<Body>) -> Result<(axum::http::request::Parts, Bytes)> {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, MAX_REQUEST_BODY_BYTES)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read request body: {error}")))?;
    Ok((parts, body))
}

#[cfg(test)]
#[path = "handlers/run_inference_tests.rs"]
mod run_inference_tests;

/// Rewrites a Cursor Agent Run's model IDs after resolving an Auto/tier intent.
/// Variant parameters are preserved so Cursor still sends its requested context
/// and effort settings to the configured provider.
pub(crate) fn rewrite_agent_run_model(
    message: &mut agent::AgentClientMessage,
    requested: &str,
    resolved: &str,
) {
    let Some(agent::agent_client_message::Message::RunRequest(request)) = message.message.as_mut()
    else {
        return;
    };
    if is_auto_intent(requested) {
        if let Some(model) = request.requested_model.as_mut() {
            model.is_variant_string_representation = false;
            model.model_id = resolved.to_owned();
            model.parameters.clear();
        }
        if let Some(model) = request.model_details.as_mut() {
            model.model_id = resolved.to_owned();
            model.display_model_id = resolved.to_owned();
        }
    }
}

pub(crate) fn is_auto_intent(model_id: &str) -> bool {
    // `default` is the Glass picker's Auto entry id.
    matches!(
        model_id,
        "default" | "auto" | "fast" | "balanced" | "reasoning"
    )
}

pub(crate) async fn resolve_agent_intent(
    store: &crate::store::Store,
    plugins: Option<&crate::plugin::PluginRegistry>,
    message: &agent::AgentClientMessage,
) -> Result<Option<String>> {
    use crate::cursor::protocol::proto::agent::v1 as agent;
    let Some(agent::agent_client_message::Message::RunRequest(request)) = message.message.as_ref()
    else {
        return Ok(None);
    };
    let Some(requested) = request
        .requested_model
        .as_ref()
        .map(|model| model.model_id.as_str())
        .filter(|model| !model.is_empty())
        .or_else(|| {
            request
                .model_details
                .as_ref()
                .map(|model| model.model_id.as_str())
                .filter(|model| !model.is_empty())
        })
    else {
        return Ok(None);
    };
    if !is_auto_intent(requested) {
        return Ok(None);
    }
    let candidates =
        crate::cursor::services::auto_router::configured_model_ids(store, plugins).await?;
    let settings = store.auto_routing_settings().await?;
    if candidates.is_empty() && settings.auto_uses_custom {
        return Err(crate::Error::Config(format!(
            "Cursor Auto intent '{requested}' has no configured model"
        )));
    }
    let signals = crate::cursor::services::auto_router::signals_for_agent_request(request);
    crate::cursor::services::auto_router::resolve_model_intent(store, plugins, requested, signals)
        .await
}

/// Configured models, plugin adapters and model aliases are served locally.
pub(crate) async fn is_local_model(store: &crate::store::Store, model_id: &str) -> Result<bool> {
    let model_id = crate::model::base_model_id(model_id);
    // 插件模型 ID 只在本地有意义,永远不转发到 Cursor 官方上游。
    Ok(model_id.starts_with(crate::plugin::ADAPTER_ID_PREFIX)
        || store.model(model_id).await?.is_some()
        || store.is_alias_name(model_id).await?)
}

pub(crate) fn parent_headers(headers: &HeaderMap) -> Result<Option<TransportParent>> {
    let request_id = header_text(headers, "x-parent-request-id")?;
    let tool_call_id = header_text(headers, "x-parent-agent-tool-call-id")?;
    match (request_id, tool_call_id) {
        (None, None) => Ok(None),
        // Cursor emits these headers independently. A subagent can carry only
        // its parent tool call ID (or only its parent request ID).
        (request_id, tool_call_id) => Ok(Some(TransportParent {
            request_id: request_id.map(str::to_owned),
            tool_call_id: tool_call_id.map(str::to_owned),
        })),
    }
}

pub(crate) fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    headers
        .get(name)
        .map(|value| value.to_str())
        .transpose()
        .map_err(|error| crate::Error::Protocol(format!("invalid {name} header: {error}")))
}

#[cfg(test)]
mod origin_tests {
    use super::*;

    fn headers(origin: Option<&str>, sec_fetch_site: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        if let Some(site) = sec_fetch_site {
            headers.insert("sec-fetch-site", HeaderValue::from_str(site).unwrap());
        }
        headers
    }

    #[test]
    fn requests_without_origin_are_allowed_unless_cross_site() {
        assert!(allowed_native_origin(&headers(None, None)));
        assert!(allowed_native_origin(&headers(None, Some("same-origin"))));
        assert!(!allowed_native_origin(&headers(None, Some("cross-site"))));
    }

    #[test]
    fn only_the_cursor_renderer_origin_is_allowed() {
        assert!(allowed_native_origin(&headers(
            Some(CURSOR_RENDERER_ORIGIN),
            Some("cross-site")
        )));
        assert!(!allowed_native_origin(&headers(
            Some("https://attacker.example"),
            None
        )));
        assert!(!allowed_native_origin(&headers(Some("null"), None)));
    }

    #[test]
    fn duplicate_origins_are_rejected() {
        let mut headers = headers(Some(CURSOR_RENDERER_ORIGIN), None);
        headers.append(
            header::ORIGIN,
            HeaderValue::from_static("https://attacker.example"),
        );
        assert!(!allowed_native_origin(&headers));
    }
}
