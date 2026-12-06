//! ACP 宿主：拉起 ACP Agent 子进程，把 stdio JSON-RPC 桥接到手机网关。
//!
//! 阶段 1 范围（设计见 docs/superpowers/specs/2026-12-03-acp-mobile-design.md）：
//! - 一个时刻一个 Agent 子进程，由 `service_settings.acp_agent_command` 配置；
//! - stdio 帧格式为 ACP 规范的 `Content-Length` LSP 帧；
//! - 请求/响应按 id 配对，通知（session/update 等）广播给所有手机会话；
//! - 不做持久化：子进程退出即如实报告会话中断。

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{broadcast, mpsc, oneshot, Mutex};

use crate::{Error, Result};

pub mod api;
mod catalog;
mod custom;
mod detect;

static AGENT: OnceLock<mpsc::Sender<AgentCommand>> = OnceLock::new();
static EVENTS: OnceLock<broadcast::Sender<String>> = OnceLock::new();
/// 等待手机端答复的 Agent 请求 id（session/request_permission 等）。
static AGENT_REQUESTS: OnceLock<Mutex<HashSet<i64>>> = OnceLock::new();

fn agent_requests() -> &'static Mutex<HashSet<i64>> {
    AGENT_REQUESTS.get_or_init(|| Mutex::new(HashSet::new()))
}

enum AgentCommand {
    Start {
        command: String,
        reply: oneshot::Sender<Result<Value>>,
    },
    Request {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value>>,
    },
    /// 不带 id 的 JSON-RPC 通知（如 session/cancel），Agent 不会回响应。
    Notify {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<()>>,
    },
    /// 对 Agent 发来的客户端请求回错误，避免它一直等待。
    Reply {
        message: Value,
    },
    Stop {
        reply: oneshot::Sender<()>,
    },
}

fn agent_channel() -> mpsc::Sender<AgentCommand> {
    AGENT
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel(32);
            tokio::spawn(run_agent(rx));
            tx
        })
        .clone()
}

fn event_channel() -> broadcast::Sender<String> {
    EVENTS.get_or_init(|| broadcast::channel(4096).0).clone()
}

/// 订阅 Agent 通知流（每个手机会话一个接收端）。
pub fn subscribe_events() -> broadcast::Receiver<String> {
    event_channel().subscribe()
}

/// 用配置的命令启动 Agent 子进程。返回值即 ACP initialize 握手的结果。
pub async fn start(command: &str) -> Result<Value> {
    let (reply_tx, reply_rx) = oneshot::channel();
    agent_channel()
        .send(AgentCommand::Start {
            command: command.into(),
            reply: reply_tx,
        })
        .await
        .map_err(|_| Error::Config("ACP 宿主不可用".into()))?;
    reply_rx
        .await
        .map_err(|_| Error::Config("ACP 宿主响应丢失".into()))?
}

/// 透传一个 JSON-RPC 请求（session/new、session/prompt 等），等待响应。
pub async fn request(method: &str, params: Value) -> Result<Value> {
    let (reply_tx, reply_rx) = oneshot::channel();
    agent_channel()
        .send(AgentCommand::Request {
            method: method.into(),
            params,
            reply: reply_tx,
        })
        .await
        .map_err(|_| Error::Config("ACP 宿主不可用".into()))?;
    reply_rx
        .await
        .map_err(|_| Error::Config("ACP 宿主响应丢失".into()))?
}

/// 发送一个 JSON-RPC 通知（无 id，不需要等待响应）。
pub async fn notify(method: &str, params: Value) -> Result<()> {
    let (reply_tx, reply_rx) = oneshot::channel();
    agent_channel()
        .send(AgentCommand::Notify {
            method: method.into(),
            params,
            reply: reply_tx,
        })
        .await
        .map_err(|_| Error::Config("ACP 宿主不可用".into()))?;
    reply_rx
        .await
        .map_err(|_| Error::Config("ACP 宿主响应丢失".into()))?
}

/// 停止 Agent 子进程。
pub async fn stop() -> Result<()> {
    let (reply_tx, reply_rx) = oneshot::channel();
    agent_channel()
        .send(AgentCommand::Stop { reply: reply_tx })
        .await
        .map_err(|_| Error::Config("ACP 宿主不可用".into()))?;
    reply_rx
        .await
        .map_err(|_| Error::Config("ACP 宿主响应丢失".into()))
}

/// 把手机端的权限审批结果回给 Agent。id 必须是此前转发的待审批请求。
pub async fn resolve_agent_request(id: i64, result: Value) -> bool {
    let pending = agent_requests().lock().await.remove(&id);
    if !pending {
        return false;
    }
    agent_channel()
        .send(AgentCommand::Reply {
            message: json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        })
        .await
        .is_ok()
}

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value>>>>>;

async fn run_agent(mut rx: mpsc::Receiver<AgentCommand>) {
    let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
    let running: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut child: Option<Child> = None;
    let mut writer: Option<ChildStdin> = None;
    let mut next_id = 0;
    while let Some(command) = rx.recv().await {
        match command {
            AgentCommand::Start { command, reply } => {
                if writer.is_some() {
                    let current = running.lock().await.clone();
                    let _ = reply.send(Ok(json!({
                        "status": "already-running",
                        "command": current,
                    })));
                    continue;
                }
                match spawn_agent(&command) {
                    Ok((mut new_child, mut new_writer)) => {
                        spawn_reader(
                            new_child.stdout.take().expect("ACP Agent stdout piped"),
                            pending.clone(),
                            running.clone(),
                        );
                        // initialize 握手：调用方 oneshot 直接注册为 pending，
                        // reader 收到响应后即回给调用方。
                        next_id += 1;
                        let id = next_id;
                        let frame = framed(&json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "method": "initialize",
                            "params": {
                                "protocolVersion": 1,
                                "clientCapabilities": {},
                            },
                        }));
                        // 先登记 pending 再写：Agent 回包很快时不能丢。
                        pending.lock().await.insert(id, reply);
                        let write_result = new_writer.write_all(frame.as_bytes()).await;
                        let flush_result = if write_result.is_ok() {
                            Some(new_writer.flush().await)
                        } else {
                            None
                        };
                        if let Some(error) = write_result
                            .err()
                            .or_else(|| flush_result.and_then(|result| result.err()))
                        {
                            if let Some(sender) = pending.lock().await.remove(&id) {
                                let _ = sender.send(Err(Error::Config(format!(
                                    "ACP Agent 初始化失败: {error}"
                                ))));
                            }
                            continue;
                        }
                        child = Some(new_child);
                        writer = Some(new_writer);
                        *running.lock().await = Some(command);
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            AgentCommand::Request {
                method,
                params,
                reply,
            } => {
                let Some(sin) = writer.as_mut() else {
                    let _ = reply.send(Err(Error::Config("ACP Agent 未启动".into())));
                    continue;
                };
                if pending.lock().await.len() >= MAX_PENDING_REQUESTS {
                    let _ = reply.send(Err(Error::Config("ACP pending request 容量已满".into())));
                    continue;
                }
                next_id += 1;
                let id = next_id;
                pending.lock().await.insert(id, reply);
                let frame = framed(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                }));
                let write_result = sin.write_all(frame.as_bytes()).await;
                let flush_result = if write_result.is_ok() {
                    Some(sin.flush().await)
                } else {
                    None
                };
                if let Some(error) = write_result
                    .err()
                    .or_else(|| flush_result.and_then(|result| result.err()))
                {
                    let sender = pending.lock().await.remove(&id);
                    if let Some(sender) = sender {
                        let _ =
                            sender.send(Err(Error::Config(format!("ACP 请求写入失败: {error}"))));
                    }
                    continue;
                }
            }
            AgentCommand::Notify {
                method,
                params,
                reply,
            } => {
                let Some(sin) = writer.as_mut() else {
                    let _ = reply.send(Err(Error::Config("ACP Agent 未启动".into())));
                    continue;
                };
                let frame = framed(&json!({
                    "jsonrpc": "2.0",
                    "method": method,
                    "params": params,
                }));
                let result = write_frame(sin, &frame).await;
                let _ = reply.send(result);
            }
            AgentCommand::Reply { message } => {
                if let Some(sin) = writer.as_mut() {
                    let _ = write_frame(sin, &framed(&message)).await;
                }
            }
            AgentCommand::Stop { reply } => {
                if let Some(child) = child.as_mut() {
                    let _ = child.kill().await;
                }
                child = None;
                writer = None;
                *running.lock().await = None;
                let _ = reply.send(());
            }
        }
    }
}

fn spawn_agent(command: &str) -> Result<(Child, ChildStdin)> {
    let mut child = tokio::process::Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| Error::Config(format!("ACP Agent 启动失败: {error}")))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::Config("ACP Agent stdin 不可用".into()))?;
    Ok((child, stdin))
}

fn spawn_reader(
    stdout: tokio::process::ChildStdout,
    pending: PendingMap,
    running: Arc<Mutex<Option<String>>>,
) {
    tokio::spawn(async move {
        let events = event_channel();
        let mut reader = BufReader::new(stdout);
        loop {
            let frame = match read_message(&mut reader).await {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(%error, "ACP stdout read failed");
                    break;
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(&frame) else {
                continue;
            };
            if message.get("id").is_none() {
                // 通知（如 session/update）：广播给所有手机会话。
                let _ = events.send(serde_json::to_string(&message).unwrap_or_default());
                continue;
            }
            // 带 id 又带 method 的是 Agent 发来的请求（权限、fs、terminal 等），
            // 不能当成我们请求的响应，否则可能顶掉同号 pending 并提前结束一轮。
            // 权限请求转发给手机端审批，其余暂不支持。
            if message.get("method").is_some() {
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                let method = message
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if method == "session/request_permission" {
                    if let Some(request_id) = id.as_i64() {
                        agent_requests().lock().await.insert(request_id);
                        let _ = events.send(
                            serde_json::to_string(&json!({
                                "type": "acp_agent_request",
                                "data": {
                                    "id": request_id,
                                    "method": method,
                                    "params": message.get("params").cloned().unwrap_or(Value::Null),
                                },
                            }))
                            .unwrap_or_default(),
                        );
                        continue;
                    }
                }
                let _ = agent_channel()
                    .send(AgentCommand::Reply {
                        message: json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32601,
                                "message": "手机网关暂不支持 Agent 发起的请求",
                            },
                        }),
                    })
                    .await;
                continue;
            }
            let Some(id) = message.get("id").and_then(Value::as_i64) else {
                continue;
            };
            let resolved = match message.get("error") {
                Some(error) => Err(Error::Protocol(format!("ACP 错误: {error}"))),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            if let Some(pending) = pending.lock().await.remove(&id) {
                let _ = pending.send(resolved);
            }
        }
        // 子进程结束：如实关闭所有等待中的请求。
        *running.lock().await = None;
        for (_, pending) in pending.lock().await.drain() {
            let _ = pending.send(Err(Error::Protocol(
                "ACP Agent 进程已退出，会话中断".into(),
            )));
        }
    });
}

/// 读取一行 NDJSON；流结束返回 None。超长行（超过 ACP SDK 的 32MiB 限制）
/// 视为协议错误，避免无界内存增长。
async fn read_message(
    reader: &mut BufReader<tokio::process::ChildStdout>,
) -> Result<Option<String>> {
    let mut line = String::new();
    let read = reader.read_line(&mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    let trimmed = line.trim_end_matches(['\n', '\r']);
    if trimmed.len() > MAX_LINE_BYTES {
        return Err(Error::Protocol("ACP 行超出长度上限".into()));
    }
    Ok(Some(trimmed.to_owned()))
}

/// ACP 规范帧：NDJSON（一行一个 JSON-RPC 消息）。
fn framed(message: &Value) -> String {
    format!("{}\n", serde_json::to_string(message).unwrap_or_default())
}

async fn write_frame(writer: &mut ChildStdin, frame: &str) -> Result<()> {
    writer.write_all(frame.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

/// 与 Orca 一致的限制：行上限 31MiB（ACP SDK 的 stdin 限制是 32MiB，
/// 留出余量避免杀死 Agent），pending 上限 128。
const MAX_LINE_BYTES: usize = 31 * 1024 * 1024;
const MAX_PENDING_REQUESTS: usize = 128;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_ndjson_lines() {
        let frame = framed(&json!({ "jsonrpc": "2.0", "id": 1 }));
        // serde_json 默认按键名排序（BTreeMap）。
        assert_eq!(frame, "{\"id\":1,\"jsonrpc\":\"2.0\"}\n");
    }
}
