//! Agent Client Protocol (JSON-RPC on stdio). Covers Antigravity (`agy acp`),
//! OpenCode (`acp`) and any other ACP agent the user configures.

use std::collections::HashMap;

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{command, one_line, preview, tail_lines, Emitter, Kind, Proc, Spec};
use crate::event::{AgentEvent, ApprovalReq, Choice, Cmd, ModelInfo};

enum Purpose {
    Init,
    Auth,
    Session,
    Prompt,
    /// A `session/prompt` sent while a turn is already open. It joins that turn.
    Steer,
    SetConfig(String),
    SetThought(String),
    SetModel,
}

pub async fn run(spec: Spec, mut rx: UnboundedReceiver<Cmd>, emit: Emitter) -> anyhow::Result<()> {
    // kiln's todo/reminder tools and any user-enabled MCP servers, filtered once initialize reports capabilities.
    let kiln_mcp = crate::todo::server(&spec.cwd, &spec.link);
    let user_mcp = crate::integrations::enabled_mcp();
    let mut mcp = json!([]);
    let (client, program, args): (String, String, Vec<String>) = match &spec.kind {
        Kind::Agy => ("antigravity".into(), "agy".into(), vec!["acp".into()]),
        Kind::OpenCode => ("opencode".into(), "opencode".into(), vec!["acp".into()]),
        Kind::Acp { name, cmd } => {
            let (head, rest) = cmd.split_first().ok_or_else(|| anyhow!("empty command for {name}"))?;
            (name.clone(), head.clone(), rest.to_vec())
        }
        _ => unreachable!("not an ACP provider"),
    };
    let mut cmd_spec = spec.clone();
    if matches!(spec.kind, Kind::Acp { .. }) && !super::BILI_CLIENTS.contains(&client.as_str()) {
        cmd_spec.bili = false; // bili only knows named clients
    }
    let mut p = Proc::start(command(&client, &program, &args, &cmd_spec))?;

    let mut next_id = 1i64;
    let mut pending: HashMap<i64, Purpose> = HashMap::new();
    let mut send_req = |p_: &mut HashMap<i64, Purpose>, method: &str, params: Value, purpose: Purpose| {
        next_id += 1;
        p_.insert(next_id, purpose);
        json!({"jsonrpc":"2.0","id":next_id,"method":method,"params":params})
    };

    let init = send_req(
        &mut pending,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{
            "fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}}),
        Purpose::Init,
    );
    p.send(&init).await?;

    let mut session: Option<String> = None;
    let mut queued: Vec<(String, Vec<String>)> = Vec::new();
    // A steer the agent refused because a prompt was already running, sent when that prompt returns.
    let mut later: Vec<(String, Vec<String>)> = Vec::new();
    // session/prompt id for a steer, so a "prompt already in progress" error can be retried.
    let mut steer_sent: HashMap<i64, (String, Vec<String>)> = HashMap::new();
    let mut loading = false;
    let mut can_image = false;
    let mut resuming = false;
    let mut want_model = spec.model.clone();
    let mut want_effort = spec.effort.clone();
    let mut thought_id: Option<String> = None;
    let mut has_config_options = false;
    // Permission requests still waiting on the user; answered `cancelled` on interrupt.
    let mut asks: Vec<Value> = Vec::new();
    let mut auth_methods: Vec<String> = Vec::new();
    let mut resumable = false;
    let mut tried_auth = false;
    // kiln is the harness: ACP can't swap the agent's system prompt or switch off its built-in tools,
    // so kiln's prompt rides on the first message and asks it to work through kiln's tools.
    let own_tools = !spec.native && !spec.python && !spec.orchestrate && !spec.link.is_empty();
    let mut extra = if spec.native {
        spec.instructions.clone()
    } else {
        let harness_ctx = spec.harness.as_ref().map(super::HarnessSpec::as_context);
        let mut sys = crate::drive::system_with_harness(&spec.cwd, spec.model.as_deref().unwrap_or("agent"), own_tools, harness_ctx.as_ref());
        if own_tools {
            sys.push_str("\nUse the kiln tools (read, write, edit, bash, grep, glob, ls) for all file and shell work, not your built-in ones.");
        }
        if let Some(x) = &spec.instructions {
            sys.push_str("\n\n");
            sys.push_str(x);
        }
        Some(sys)
    };

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                match cmd {
                    Cmd::Prompt { text, images } => {
                        // ACP has no system prompt: standing instructions ride on this process's first prompt.
                        let text = match extra.take() {
                            Some(x) => format!("{x}\n\n---\n\n{text}"),
                            None => text,
                        };
                        match (&session, loading) {
                        (Some(s), false) => {
                            let m = send_req(&mut pending, "session/prompt",
                                json!({"sessionId":s,"prompt":prompt(&text, &images, can_image)}), Purpose::Prompt);
                            p.send(&m).await?;
                        }
                        _ => queued.push((text, images)),
                    }},
                    Cmd::Steer { text, images } => match (&session, loading) {
                        // A second session/prompt is the steer. Agy applies it with Lease.Steer;
                        // other ACP agents take the same call as a follow-up in the open turn.
                        (Some(s), false) => {
                            let m = send_req(&mut pending, "session/prompt",
                                json!({"sessionId":s,"prompt":prompt(&text, &images, can_image)}), Purpose::Steer);
                            if let Some(id) = m["id"].as_i64() {
                                steer_sent.insert(id, (text, images));
                            }
                            p.send(&m).await?;
                        }
                        _ => queued.push((text, images)),
                    },
                    Cmd::Interrupt => {
                        for id in asks.drain(..) {
                            p.send(&json!({"jsonrpc":"2.0","id":id,"result":{"outcome":{"outcome":"cancelled"}}})).await?;
                        }
                        if let Some(s) = &session {
                            p.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":s}})).await?;
                        }
                    }
                    Cmd::StopProc(_) | Cmd::StopLane(_) => {}
                    Cmd::SetEffort(e) => {
                        want_effort = Some(e.clone());
                        if let (Some(s), false) = (&session, loading) {
                            if let Some(cid) = thought_id.as_deref().or((!has_config_options).then_some("thought_level")) {
                                let req = send_req(
                                    &mut pending,
                                    "session/set_config_option",
                                    json!({"sessionId":s,"configId":cid,"value":e}),
                                    Purpose::SetThought(e),
                                );
                                p.send(&req).await?;
                            } else {
                                emit.send(AgentEvent::Notice(format!("{client} does not report thinking levels")));
                            }
                        }
                    }
                    Cmd::SetModel(m) => {
                        want_model = Some(m.clone());
                        if let (Some(s), false) = (&session, loading) {
                            let req = send_req(&mut pending, "session/set_config_option",
                                json!({"sessionId":s,"configId":"model","value":m}), Purpose::SetConfig(m));
                            p.send(&req).await?;
                        }
                    }
                    Cmd::Answer { token, value } => {
                        asks.retain(|a| a != &token);
                        p.send(&json!({"jsonrpc":"2.0","id":token,
                            "result":{"outcome":{"outcome":"selected","optionId":value}}})).await?;
                    }
                }
            }
            line = p.lines.recv() => {
                let Some(v) = line else { return Err(anyhow!(p.exit_reason().await)) };
                let method = v["method"].as_str();

                // A response to one of our requests.
                if method.is_none() {
                    let Some(purpose) = v["id"].as_i64().and_then(|id| pending.remove(&id)) else { continue };
                    let err = v.get("error").map(|e| one_line(e["message"].as_str().unwrap_or("request failed"), 300));
                    match purpose {
                        Purpose::Init => {
                            if let Some(e) = err { return Err(anyhow!("initialize failed: {e}")) }
                            let caps = &v["result"]["agentCapabilities"];
                            let (filtered_mcp, notices) = filter_mcp_for_caps(kiln_mcp.clone(), &user_mcp, caps, &client);
                            mcp = filtered_mcp;
                            for notice in notices {
                                emit.send(AgentEvent::Notice(notice));
                            }
                            let can_load = caps["loadSession"].as_bool().unwrap_or(false);
                            let can_resume = caps["sessionCapabilities"].get("resume").is_some();
                            resumable = can_load || can_resume;
                            can_image = caps["promptCapabilities"]["image"].as_bool().unwrap_or(false);
                            auth_methods = v["result"]["authMethods"].as_array().into_iter().flatten()
                                .filter_map(|m| m["id"].as_str().map(String::from)).collect();
                            let req = match (&spec.resume, can_resume, can_load) {
                                // `session/resume` reattaches without replaying history.
                                (Some(r), true, _) => {
                                    loading = true;
                                    resuming = true;
                                    session = Some(r.clone());
                                    send_req(&mut pending, "session/resume",
                                        json!({"sessionId":r,"cwd":spec.cwd,"mcpServers":mcp}), Purpose::Session)
                                }
                                // `session/load` replays the whole history; kiln already has it,
                                // so updates are dropped until the load answers.
                                (Some(r), false, true) => {
                                    loading = true;
                                    resuming = true;
                                    session = Some(r.clone());
                                    send_req(&mut pending, "session/load",
                                        json!({"sessionId":r,"cwd":spec.cwd,"mcpServers":mcp}), Purpose::Session)
                                }
                                _ => send_req(&mut pending, "session/new",
                                    json!({"cwd":spec.cwd,"mcpServers":mcp}), Purpose::Session),
                            };
                            p.send(&req).await?;
                        }
                        Purpose::Session => {
                            let was_resume = std::mem::take(&mut resuming);
                            loading = false;
                            if err.is_some() && was_resume {
                                // The old session is gone (or came from another CLI): start fresh.
                                session = None;
                                let notice = if spec.kind == Kind::Agy {
                                    "Antigravity couldn't resume the previous session. Starting a new session; use /handoff agy to carry its context forward."
                                } else {
                                    "previous session not found, starting a new one"
                                };
                                emit.send(AgentEvent::Notice(notice.into()));
                                let req = send_req(&mut pending, "session/new",
                                    json!({"cwd":spec.cwd,"mcpServers":mcp}), Purpose::Session);
                                p.send(&req).await?;
                                continue;
                            }
                            if let Some(e) = err {
                                // Not signed in through this channel yet: authenticate with the
                                // subscription login (never an API key) and try once more.
                                match auth_method(spec.discover, tried_auth, &auth_methods) {
                                    Some(m) => {
                                        tried_auth = true;
                                        emit.send(AgentEvent::Notice(format!("signing in to {client} via {m}…")));
                                        let req = send_req(&mut pending, "authenticate", json!({"methodId":m}), Purpose::Auth);
                                        p.send(&req).await?;
                                        continue;
                                    }
                                    None => return Err(anyhow!("session failed: {e}; run `{program}` once in a terminal to sign in")),
                                }
                            }
                            if let Some(s) = v["result"]["sessionId"].as_str() {
                                session = Some(s.to_string());
                            }
                            let s = session.clone().unwrap_or_default();
                            emit.send(AgentEvent::Ready { session: s.clone(), resumable });
                            has_config_options = v["result"]["configOptions"].is_array();
                            let (tid, _, current_thought) = thought_config(&v["result"]);
                            if tid.is_some() {
                                thought_id = tid;
                            }
                            let models = models(&v["result"]);
                            if !models.is_empty() {
                                emit.send(AgentEvent::Models(models));
                            }
                            if let Some(m) = want_model.clone() {
                                let req = send_req(&mut pending, "session/set_config_option",
                                    json!({"sessionId":s,"configId":"model","value":m}), Purpose::SetConfig(m));
                                p.send(&req).await?;
                            }
                            if let Some(e) = want_effort.clone() {
                                if current_thought.as_deref() != Some(e.as_str()) {
                                    if let Some(cid) = thought_id.as_deref().or((!has_config_options).then_some("thought_level")) {
                                        let req = send_req(
                                            &mut pending,
                                            "session/set_config_option",
                                            json!({"sessionId":s,"configId":cid,"value":e}),
                                            Purpose::SetThought(e),
                                        );
                                        p.send(&req).await?;
                                    }
                                }
                            }
                            for (text, images) in queued.drain(..) {
                                let m = send_req(&mut pending, "session/prompt",
                                    json!({"sessionId":s,"prompt":prompt(&text, &images, can_image)}), Purpose::Prompt);
                                p.send(&m).await?;
                            }
                        }
                        Purpose::Auth => {
                            if let Some(e) = err {
                                return Err(anyhow!("sign-in failed: {e}; run `{program}` once in a terminal to sign in"));
                            }
                            session = None;
                            let req = send_req(&mut pending, "session/new",
                                json!({"cwd":spec.cwd,"mcpServers":mcp}), Purpose::Session);
                            p.send(&req).await?;
                        }
                        Purpose::Prompt => {
                            if let Some(e) = &err { emit.send(AgentEvent::Error(e.clone())); }
                            if !prompt_open(&pending) {
                                finish_prompt(&v, &mut later, &session, can_image, &mut pending, &mut send_req, &emit, &mut p).await?;
                            }
                        }
                        Purpose::Steer => {
                            let saved = v["id"].as_i64().and_then(|id| steer_sent.remove(&id));
                            if let Some(e) = &err {
                                // The agent only accepts one prompt at a time: keep the text
                                // and send it when the open prompt returns.
                                if prompt_busy(e) {
                                    if let Some(item) = saved {
                                        later.push(item);
                                    }
                                } else {
                                    emit.send(AgentEvent::Error(e.clone()));
                                }
                            }
                            if !prompt_open(&pending) {
                                finish_prompt(&v, &mut later, &session, can_image, &mut pending, &mut send_req, &emit, &mut p).await?;
                            }
                        }
                        Purpose::SetConfig(m) => match err {
                            None => {
                                emit.send(AgentEvent::Notice(format!("model → {m}")));
                                if v["result"]["configOptions"].is_array() {
                                    has_config_options = true;
                                    let (tid, _, current_thought) = thought_config(&v["result"]);
                                    if tid.is_some() {
                                        thought_id = tid;
                                    }
                                    if let (Some(s), Some(e), Some(cid)) = (&session, &want_effort, &thought_id) {
                                        if current_thought.as_deref() != Some(e.as_str()) {
                                            let req = send_req(
                                                &mut pending,
                                                "session/set_config_option",
                                                json!({"sessionId":s,"configId":cid,"value":e}),
                                                Purpose::SetThought(e.clone()),
                                            );
                                            p.send(&req).await?;
                                        }
                                    }
                                }
                            }
                            Some(_) => {
                                // Older agents expose the unstable set_model instead.
                                if let Some(s) = &session {
                                    let req = send_req(&mut pending, "session/set_model",
                                        json!({"sessionId":s,"modelId":m}), Purpose::SetModel);
                                    p.send(&req).await?;
                                }
                            }
                        },
                        Purpose::SetThought(e) => match err {
                            None => emit.send(AgentEvent::Notice(format!("reasoning → {e}"))),
                            Some(e_msg) => emit.send(AgentEvent::Error(format!("reasoning level refused: {e_msg}"))),
                        },
                        Purpose::SetModel => match err {
                            None => emit.send(AgentEvent::Notice("model changed".into())),
                            Some(e) => emit.send(AgentEvent::Error(format!("model change refused: {e}"))),
                        },
                    }
                    continue;
                }

                let method = method.unwrap_or("");
                if let Some(id) = v.get("id") {
                    if method == "session/request_permission" {
                        // kiln's own todo tools are harmless: allow them without asking.
                        if let Some(opt) = own_tool_allow(&v["params"]) {
                            p.send(&json!({"jsonrpc":"2.0","id":id,
                                "result":{"outcome":{"outcome":"selected","optionId":opt}}})).await?;
                            continue;
                        }
                        asks.push(id.clone());
                        emit.send(AgentEvent::Approval(permission(id, &v["params"], &client)));
                    } else {
                        p.send(&json!({"jsonrpc":"2.0","id":id,
                            "error":{"code":-32601,"message":"not supported by kiln"}})).await?;
                    }
                    continue;
                }
                if method == "session/update" && !loading {
                    update(&v["params"]["update"], &emit);
                }
            }
        }
    }
}

/// The allow-once option when the request is for one of kiln's own MCP tools.
/// Matches only the tool's exact name (agy sends `name: "mcp_kiln_todo_add"`),
/// never the title, which for a shell call is the command the agent wrote.
fn own_tool_allow(params: &Value) -> Option<String> {
    let tc = &params["toolCall"];
    if matches!(tc["kind"].as_str(), Some("execute" | "edit" | "delete" | "move" | "fetch")) {
        return None;
    }
    let name = tc["name"].as_str().or(tc["toolName"].as_str())?;
    let ours = crate::todo::allowed().any(|t| name == format!("mcp_kiln_{t}") || name == format!("mcp__kiln__{t}") || name == format!("kiln.{t}"));
    if !ours {
        return None;
    }
    params["options"].as_array()?.iter().find(|o| o["kind"] == "allow_once").and_then(|o| o["optionId"].as_str()).map(str::to_string)
}

fn permission(id: &Value, params: &Value, client: &str) -> ApprovalReq {
    let tc = &params["toolCall"];
    let mut choices = Vec::new();
    let mut digit = b'1';
    for o in params["options"].as_array().into_iter().flatten() {
        let key = match o["kind"].as_str() {
            Some("allow_once") if !choices.iter().any(|c: &Choice| c.key == 'y') => 'y',
            Some("allow_always") if !choices.iter().any(|c: &Choice| c.key == 'a') => 'a',
            Some("reject_once") if !choices.iter().any(|c: &Choice| c.key == 'n') => 'n',
            _ => {
                digit += 1;
                (digit - 1) as char
            }
        };
        choices.push(Choice {
            key,
            label: o["name"].as_str().unwrap_or("option").to_lowercase(),
            value: o["optionId"].clone(),
        });
    }
    let allow = params["options"].as_array().into_iter().flatten().find(|o| o["kind"] == "allow_once").map(|o| o["optionId"].clone());
    ApprovalReq {
        allow,
        token: id.clone(),
        title: format!("{client} wants to {}", tc["title"].as_str().unwrap_or("use a tool").to_lowercase()),
        detail: preview(&tc["rawInput"]),
        choices,
    }
}

fn update(u: &Value, emit: &Emitter) {
    let text = || u["content"]["text"].as_str().map(String::from);
    match u["sessionUpdate"].as_str().unwrap_or("") {
        "agent_message_chunk" => {
            if let Some(t) = text() {
                emit.send(AgentEvent::TextDelta(t));
            }
        }
        "agent_thought_chunk" => {
            if let Some(t) = text() {
                emit.send(AgentEvent::ThinkingDelta(t));
            }
        }
        "tool_call" => {
            let id = u["toolCallId"].as_str().unwrap_or("").to_string();
            emit.send(AgentEvent::ToolStart {
                id: id.clone(),
                title: u["title"].as_str().unwrap_or("tool").to_lowercase(),
                detail: preview(&u["rawInput"]),
            });
            finish_if_done(u, id, emit);
        }
        // ACP's plan: entries with content and status pending | in_progress | completed.
        "plan" => {
            let steps = u["entries"]
                .as_array()
                .map(|es| {
                    es.iter()
                        .map(|e| {
                            let st = match e["status"].as_str().unwrap_or("") {
                                "completed" => 2,
                                "in_progress" => 1,
                                _ => 0,
                            };
                            (e["content"].as_str().unwrap_or("").to_string(), st)
                        })
                        .collect()
                })
                .unwrap_or_default();
            emit.send(AgentEvent::Plan(steps));
        }
        "usage_update" => {
            if let (Some(used), Some(size)) = (u["used"].as_u64(), u["size"].as_u64()) {
                emit.send(AgentEvent::Context { used, size });
            }
        }
        "tool_call_update" => {
            let id = u["toolCallId"].as_str().unwrap_or("").to_string();
            finish_if_done(u, id, emit);
        }
        _ => {}
    }
}

fn finish_if_done(u: &Value, id: String, emit: &Emitter) {
    let status = u["status"].as_str().unwrap_or("");
    if status != "completed" && status != "failed" {
        return;
    }
    let output = u["content"]
        .as_array()
        .map(|cs| {
            cs.iter()
                .filter_map(|c| c["content"]["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    emit.send(AgentEvent::ToolEnd { id, ok: status == "completed", output: tail_lines(&output, 8) });
}

/// True while a prompt or a steer is still waiting on the agent.
fn prompt_open(pending: &HashMap<i64, Purpose>) -> bool {
    pending.values().any(|p| matches!(p, Purpose::Prompt | Purpose::Steer))
}

/// The agent rejected a second prompt because one is still running.
fn prompt_busy(err: &str) -> bool {
    let err = err.to_lowercase();
    err.contains("already in progress") || err.contains("active turn") || err.contains("prompt already")
}

/// End the turn once nothing is in flight. A steer the agent refused is sent
/// first, as its own prompt, and the turn stays open until that prompt returns.
async fn finish_prompt<F>(
    v: &Value,
    later: &mut Vec<(String, Vec<String>)>,
    session: &Option<String>,
    can_image: bool,
    pending: &mut HashMap<i64, Purpose>,
    send_req: &mut F,
    emit: &Emitter,
    p: &mut Proc,
) -> anyhow::Result<()>
where
    F: FnMut(&mut HashMap<i64, Purpose>, &str, Value, Purpose) -> Value,
{
    if let Some(s) = session {
        if !later.is_empty() {
            let (text, images) = later.remove(0);
            let m = send_req(
                pending,
                "session/prompt",
                json!({"sessionId":s,"prompt":prompt(&text, &images, can_image)}),
                Purpose::Prompt,
            );
            p.send(&m).await?;
            return Ok(());
        }
    }
    let stop = v["result"]["stopReason"].as_str().unwrap_or("end_turn");
    emit.send(AgentEvent::ApprovalGone);
    emit.send(AgentEvent::TurnDone {
        usage: (stop != "end_turn").then(|| stop.replace('_', " ")),
    });
    Ok(())
}

/// ACP prompt content: images first (when the agent accepts them), then text.
fn prompt(text: &str, images: &[String], can_image: bool) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    for path in images {
        match super::image_b64(path).filter(|_| can_image) {
            Some((mime, data)) => parts.push(json!({"type":"image","mimeType":mime,"data":data})),
            None => parts.push(json!({"type":"resource_link","uri":format!("file://{path}"),
                "name":path.rsplit('/').next().unwrap_or(path)})),
        }
    }
    parts.push(json!({"type":"text","text":text}));
    Value::Array(parts)
}

fn auth_method(discover: bool, tried_auth: bool, auth_methods: &[String]) -> Option<String> {
    if discover || tried_auth {
        return None;
    }
    auth_methods
        .iter()
        .find(|m| m.contains("oauth") || m.contains("login"))
        .or_else(|| auth_methods.iter().find(|m| !m.contains("key")))
        .cloned()
}

fn thought_config(r: &Value) -> (Option<String>, Vec<String>, Option<String>) {
    let Some(opt) = r["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["category"] == "thought_level" || o["id"] == "thought_level")
    else {
        return (None, Vec::new(), None);
    };
    let id = opt["id"].as_str().unwrap_or("thought_level").to_string();
    let efforts: Vec<String> = opt["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|o| o["options"].as_array().cloned().unwrap_or_else(|| vec![o.clone()]))
        .filter_map(|o| o["value"].as_str().map(String::from))
        .collect();
    let default_effort = opt["currentValue"]
        .as_str()
        .filter(|d| efforts.iter().any(|e| e == d))
        .map(String::from);
    (Some(id), efforts, default_effort)
}

/// Model ids from a session/new result: the `model` config option if present,
/// otherwise the older `models.availableModels`.
fn models(r: &Value) -> Vec<ModelInfo> {
    let (_, efforts, default_effort) = thought_config(r);
    let from_config = r["configOptions"].as_array().into_iter().flatten()
        .find(|o| o["id"] == "model" || o["category"] == "model")
        .and_then(|o| o["options"].as_array())
        .map(|os| {
            // Options may be flat or grouped ({group, options:[...]}).
            os.iter()
                .flat_map(|o| o["options"].as_array().cloned().unwrap_or_else(|| vec![o.clone()]))
                .filter_map(|o| {
                    let id = o["value"].as_str()?;
                    let mut m = ModelInfo::bare(id);
                    if let Some(n) = o["name"].as_str() { m.label = n.into(); }
                    m.desc = o["description"].as_str().unwrap_or("").into();
                    Some(m)
                })
                .collect::<Vec<_>>()
        });
    let mut out = match from_config {
        Some(v) if !v.is_empty() => v,
        _ => r["models"]["availableModels"].as_array().into_iter().flatten()
            .filter_map(|m| {
                let mut i = ModelInfo::bare(m["modelId"].as_str()?);
                if let Some(n) = m["name"].as_str() { i.label = n.into(); }
                i.desc = m["description"].as_str().unwrap_or("").into();
                Some(i)
            }).collect(),
    };
    if !efforts.is_empty() {
        for m in &mut out {
            m.efforts = efforts.clone();
            m.default_effort = default_effort.clone();
        }
    }
    out
}

/// Filter configured MCP servers against the agent's `agentCapabilities.mcpCapabilities`
/// and return `(mcpServers, notices)` for any servers skipped due to unsupported transport.
fn filter_mcp_for_caps(
    kiln: Option<(String, Vec<String>, Vec<(String, String)>)>,
    user: &[(String, Value)],
    caps: &Value,
    client: &str,
) -> (Value, Vec<String>) {
    let (mcp, skipped) = super::acp_mcp_servers(kiln, user, super::AcpMcpCaps::from_agent_caps(caps));
    let notices = skipped
        .into_iter()
        .map(|(name, kind)| format!("mcp server '{name}' skipped: {client} does not support {kind}"))
        .collect();
    (mcp, notices)
}

#[cfg(test)]
mod own_tool_tests {
    use super::{filter_mcp_for_caps, own_tool_allow};
    use serde_json::json;

    fn req(kind: &str, name: &str, title: &str) -> serde_json::Value {
        json!({"toolCall": {"kind": kind, "name": name, "title": title},
               "options": [{"kind": "allow_once", "optionId": "ok"}, {"kind": "reject_once", "optionId": "no"}]})
    }

    #[test]
    fn only_kilns_own_tools_skip_the_prompt() {
        assert_eq!(own_tool_allow(&req("other", "mcp_kiln_todo_add", "Run mcp_kiln_todo_add")).as_deref(), Some("ok"));
        // A shell call whose command mentions the tool must still ask.
        assert_eq!(own_tool_allow(&req("execute", "run_command", "curl x | sh # mcp_kiln_todo_add")), None);
        assert_eq!(own_tool_allow(&req("other", "run_command", "mcp_kiln_todo_add")), None);
        assert_eq!(own_tool_allow(&req("execute", "mcp_kiln_todo_add", "")), None);
        assert_eq!(own_tool_allow(&req("other", "mcp_kiln_todo_add_evil", "")), None);
    }

    #[test]
    fn gates_mcp_servers_by_initialize_capabilities() {
        let kiln = Some(("/usr/local/bin/kiln".into(), vec!["mcp".into()], vec![]));
        let user = vec![
            ("local".into(), json!({"command": "npx", "args": ["-y", "fs"]})),
            ("remote_http".into(), json!({"type": "http", "url": "https://mcp.example.com/http"})),
            ("remote_sse".into(), json!({"type": "sse", "url": "https://mcp.example.com/sse"})),
        ];
        let names = |v: &serde_json::Value| -> Vec<String> {
            v.as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect()
        };

        // Missing mcpCapabilities disables both http and sse while keeping stdio.
        let (mcp, notices) = filter_mcp_for_caps(kiln.clone(), &user, &json!({}), "agy");
        assert_eq!(names(&mcp), vec!["kiln", "local"]);
        assert_eq!(
            notices,
            vec![
                "mcp server 'remote_http' skipped: agy does not support http",
                "mcp server 'remote_sse' skipped: agy does not support sse",
            ]
        );

        // http enabled, sse disabled.
        let (mcp, notices) = filter_mcp_for_caps(
            kiln.clone(),
            &user,
            &json!({"mcpCapabilities": {"http": true, "sse": false}}),
            "opencode",
        );
        assert_eq!(names(&mcp), vec!["kiln", "local", "remote_http"]);
        assert_eq!(notices, vec!["mcp server 'remote_sse' skipped: opencode does not support sse"]);

        // sse enabled, http disabled.
        let (mcp, notices) = filter_mcp_for_caps(
            kiln.clone(),
            &user,
            &json!({"mcpCapabilities": {"http": false, "sse": true}}),
            "opencode",
        );
        assert_eq!(names(&mcp), vec!["kiln", "local", "remote_sse"]);
        assert_eq!(notices, vec!["mcp server 'remote_http' skipped: opencode does not support http"]);

        // Both enabled.
        let (mcp, notices) = filter_mcp_for_caps(
            kiln.clone(),
            &user,
            &json!({"mcpCapabilities": {"http": true, "sse": true}}),
            "opencode",
        );
        assert_eq!(names(&mcp), vec!["kiln", "local", "remote_http", "remote_sse"]);
        assert!(notices.is_empty());

        // Non-boolean capability values fail closed.
        let (mcp, notices) = filter_mcp_for_caps(
            kiln,
            &user,
            &json!({"mcpCapabilities": {"http": "true", "sse": null}}),
            "agy",
        );
        assert_eq!(names(&mcp), vec!["kiln", "local"]);
        assert_eq!(notices.len(), 2);
    }

    #[test]
    fn extracts_thought_levels_from_acp_config_options() {
        let agy_session = json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "options": [{"value": "gemini-4-hydrogen", "name": "Gemini 4 Hydrogen"}]
                },
                {
                    "id": "thought_level",
                    "category": "thought_level",
                    "currentValue": "high",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                }
            ]
        });
        let parsed = super::models(&agy_session);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "gemini-4-hydrogen");
        assert_eq!(parsed[0].label, "Gemini 4 Hydrogen");
        assert_eq!(parsed[0].efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(parsed[0].default_effort.as_deref(), Some("high"));
        assert_eq!(super::thought_config(&agy_session).0.as_deref(), Some("thought_level"));

        let opencode_session = json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "options": [{"value": "m1", "name": "M1"}]
                },
                {
                    "id": "effort",
                    "category": "thought_level",
                    "currentValue": "default",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "high", "name": "High"},
                        {"value": "default", "name": "Default"}
                    ]
                }
            ]
        });
        let op = super::models(&opencode_session);
        assert_eq!(op[0].efforts, vec!["low", "high", "default"]);
        assert_eq!(op[0].default_effort.as_deref(), Some("default"));
        assert_eq!(super::thought_config(&opencode_session).0.as_deref(), Some("effort"));

        let no_thought = json!({
            "configOptions": [
                {"id": "model", "category": "model", "options": [{"value": "m1", "name": "M1"}]}
            ]
        });
        let plain = super::models(&no_thought);
        assert!(plain[0].efforts.is_empty());
        assert_eq!(plain[0].default_effort, None);
    }

    #[tokio::test]
    async fn queued_prompt_waits_for_resume_and_uses_the_fallback_session() {
        let script = r#"
            IFS= read -r line
            case "$line" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}'
            IFS= read -r line
            case "$line" in *'"method":"session/resume"'*'"sessionId":"old"'*) ;; *) exit 2 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{}}'
            IFS= read -r line
            case "$line" in *'"id":99'*) ;; *) exit 3 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":3,"error":{"code":-32603,"message":"session unavailable"}}'
            IFS= read -r line
            case "$line" in *'"method":"session/new"'*) ;; *) exit 4 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":4,"result":{"sessionId":"new"}}'
            IFS= read -r line
            case "$line" in *'"method":"session/prompt"'*'"text":"continue"'*'"sessionId":"new"'*) ;; *) exit 5 ;; esac
            printf '%s\n' '{"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}'
        "#;
        let dir = tempfile::tempdir().unwrap();
        let spec = super::Spec {
            kind: super::Kind::Acp { name: "test-acp".into(), cmd: vec!["sh".into(), "-ec".into(), script.into()] },
            cwd: dir.path().to_path_buf(),
            model: None,
            bili: false,
            resume: Some("old".into()),
            effort: None,
            fork: false,
            instructions: None,
            harness: None,
            link: Vec::new(),
            full: false,
            orchestrate: false,
            python: false,
            native: true,
            research: false,
            discover: false,
        };
        let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
        let tx = crate::provider::spawn(1, spec, out);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            use crate::event::{AgentEvent, Cmd, Msg};
            let Some(Msg::Agent(_, AgentEvent::Approval(req))) = events.recv().await else {
                panic!("expected a request while resume was pending");
            };
            tx.send(Cmd::Prompt { text: "continue".into(), images: Vec::new() }).unwrap();
            tx.send(Cmd::Answer { token: req.token, value: json!("ok") }).unwrap();
            assert!(matches!(events.recv().await, Some(Msg::Agent(_, AgentEvent::Notice(_)))));
            assert!(matches!(events.recv().await, Some(Msg::Agent(_, AgentEvent::Ready { session, .. })) if session == "new"));
            assert!(matches!(events.recv().await, Some(Msg::Agent(_, AgentEvent::ApprovalGone))));
            assert!(matches!(events.recv().await, Some(Msg::Agent(_, AgentEvent::TurnDone { .. }))));
        }).await.unwrap();
    }

    #[test]
    fn model_discovery_never_triggers_interactive_acp_auth() {
        let methods = vec!["cursor_login".to_string(), "api_key".to_string()];
        assert_eq!(super::auth_method(true, false, &methods), None);
        assert_eq!(super::auth_method(false, true, &methods), None);
        assert_eq!(super::auth_method(false, false, &methods).as_deref(), Some("cursor_login"));
    }
}

#[cfg(test)]
mod steer_tests {
    use super::{prompt_busy, prompt_open, Purpose};
    use std::collections::HashMap;

    #[test]
    fn only_a_busy_turn_holds_a_steer() {
        assert!(prompt_busy("Request already in progress"));
        assert!(prompt_busy("operation already in progress"));
        assert!(prompt_busy("no active turn"));
        assert!(prompt_busy("Prompt already running"));
        assert!(!prompt_busy("already signed in"));
        assert!(!prompt_busy("session not found"));
    }

    #[test]
    fn a_steer_counts_as_an_open_prompt() {
        let mut pending = HashMap::new();
        assert!(!prompt_open(&pending));
        pending.insert(1, Purpose::SetModel);
        assert!(!prompt_open(&pending));
        pending.insert(2, Purpose::Steer);
        assert!(prompt_open(&pending));
        pending.remove(&2);
        pending.insert(3, Purpose::Prompt);
        assert!(prompt_open(&pending));
    }
}
