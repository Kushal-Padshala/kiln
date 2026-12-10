//! Codex over `codex app-server` (JSON-RPC 2.0 on stdio), the interface the
//! Codex desktop app and T3 Code use. Works with a ChatGPT subscription login.

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{command, one_line, preview, tail_lines, Emitter, Proc, Spec};
use crate::event::{AgentEvent, ApprovalReq, Choice, Cmd, ModelInfo, Window};

const INIT: i64 = 1;
const THREAD: i64 = 2;
const MODELS: i64 = 3;
const LIMITS: i64 = 4;

const RESEARCH_SERVER: &str = "kiln_research";

async fn list_mcp(spec: &Spec, config: &[String]) -> anyhow::Result<Vec<(String, bool)>> {
    let mut args = config.to_vec();
    args.extend(["mcp".into(), "list".into(), "--json".into()]);
    let mut cmd = command("codex", "codex", &args, spec);
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await.map_err(|_| anyhow!("Timed out checking Codex's research tool configuration"))??;
    if !out.status.success() {
        anyhow::bail!("Could not check Codex's research tool configuration ({})", out.status);
    }
    #[derive(serde::Deserialize)]
    struct Server { name: String, enabled: bool }
    let servers: Vec<Server> = serde_json::from_slice(&out.stdout)
        .map_err(|_| anyhow!("Codex returned an unexpected MCP listing; cannot isolate research tools"))?;
    Ok(servers.into_iter().map(|s| (s.name, s.enabled)).collect())
}

fn research_mcp_override(servers: &[(String, bool)], exe: &str, args: &[String]) -> anyhow::Result<String> {
    if servers.iter().any(|(name, _)| name == RESEARCH_SERVER) {
        anyhow::bail!("Codex has a preconfigured {RESEARCH_SERVER} MCP server; rename it or use /research --agent claude");
    }
    // Codex merges config tables: explicitly switch off every preconfigured MCP server.
    let mut entries = servers.iter().filter(|(_, enabled)| *enabled)
        .map(|(name, _)| format!("{}={{enabled=false}}", super::toml_str(name)))
        .collect::<Vec<_>>();
    entries.push(format!(
        "{RESEARCH_SERVER}={{command={},args={},env_vars={},tool_timeout_sec=200,default_tools_approval_mode=\"approve\"}}",
        super::toml_str(exe), super::toml_array(args), super::toml_array(&[crate::research::FIRECRAWL_KEY_ENV.to_owned()]),
    ));
    Ok(format!("mcp_servers={{{}}}", entries.join(",")))
}

async fn research_config(spec: &Spec) -> anyhow::Result<Vec<String>> {
    let mut args = Vec::new();
    for feature in ["shell_tool", "unified_exec", "apps", "plugins", "remote_plugin", "hooks",
                    "multi_agent", "multi_agent_v2", "code_mode", "view_image", "image_generation"] {
        args.extend(["-c".into(), format!("features.{feature}=false")]);
    }
    args.extend(["-c".into(), "web_search=\"live\"".into()]);
    let servers = list_mcp(spec, &args).await?;
    let (exe, mcp_args) = crate::research::server()?;
    args.extend(["-c".into(), research_mcp_override(&servers, &exe, &mcp_args)?]);
    let active = list_mcp(spec, &args).await?.into_iter()
        .filter_map(|(name, enabled)| enabled.then_some(name)).collect::<Vec<_>>();
    if active != [RESEARCH_SERVER] {
        anyhow::bail!("Could not isolate Codex's MCP servers; research was not started");
    }
    Ok(args)
}

pub async fn run(mut spec: Spec, mut rx: UnboundedReceiver<Cmd>, emit: Emitter) -> anyhow::Result<()> {
    // Full access: codex asks nothing and is not sandboxed; otherwise it asks before leaving the workspace.
    // An orchestrator reads but never writes: every command outside the trusted read-only set asks,
    // and kiln declines those for it, so the work goes to helpers.
    let (policy, sandbox) = if spec.research {
        ("never", "read-only")
    } else if spec.orchestrate {
        ("untrusted", "read-only")
    } else if spec.full {
        ("never", "danger-full-access")
    } else {
        ("on-request", "workspace-write")
    };
    let mut args = vec!["app-server".to_string()];
    // kiln's todo/reminder tools and any user-enabled MCP servers (names via -c, secret values via env).
    let mcp = if spec.research {
        args.extend(research_config(&spec).await?);
        super::CodexMcpConfig::default()
    } else {
        super::codex_mcp_config(crate::todo::server(&spec.cwd, &spec.link), &crate::integrations::enabled_mcp())
    };
    args.extend(mcp.flags);
    for name in &mcp.skipped {
        emit.send(AgentEvent::Notice(format!(
            "mcp server '{name}' skipped: codex does not support sse"
        )));
    }
    // kiln is the harness: codex's shell tools are switched off and kiln's own tools (MCP) do the work.
    let own_tools = !spec.native && !spec.python && !spec.orchestrate && !spec.link.is_empty();
    if own_tools {
        for kv in ["features.shell_tool=false", "features.unified_exec=false"] {
            args.push("-c".into());
            args.push(kv.into());
        }
    }
    if !spec.native {
        // Keep codex's global memories, skills and AGENTS.md files out; kiln's prompt carries the project's.
        for kv in ["features.memories=false", "features.skill_search=false", "project_doc_max_bytes=0"] {
            args.push("-c".into());
            args.push(kv.into());
        }
        // codex has no switch for its global skills catalog; turn each skill off by path.
        let skills = global_skills();
        if !skills.is_empty() {
            let list = skills.iter().map(|p| format!("{{path={},enabled=false}}", serde_json::to_string(p).unwrap_or_default())).collect::<Vec<_>>().join(",");
            args.push("-c".into());
            args.push(format!("skills.config=[{list}]"));
        }
    }
    let harness_ctx = spec.harness.as_ref().map(super::HarnessSpec::as_context);
    let base = if spec.research {
        Some(crate::research::INSTRUCTIONS.to_owned())
    } else {
        (!spec.native).then(|| {
            crate::drive::system_with_harness(&spec.cwd, spec.model.as_deref().unwrap_or("codex"), own_tools, harness_ctx.as_ref())
        })
    };
    let mut cmd = command("codex", "codex", &args, &spec);
    cmd.envs(mcp.env);
    let mut p = Proc::start(cmd)?;
    p.send(&json!({"jsonrpc":"2.0","id":INIT,"method":"initialize",
        "params":{"clientInfo":{"name":"kiln","version":env!("CARGO_PKG_VERSION")}}}))
        .await?;

    let mut next_id = 10i64;
    let mut thread_id: Option<String> = None;
    let mut turn_id: Option<String> = None;
    let mut model = spec.model.clone();
    let mut effort = spec.effort.clone();
    let mut queued: Vec<(String, Vec<String>)> = Vec::new();
    // Steers that arrived after turn/start and before turn/started named the turn.
    let mut steer_hold: Vec<(String, Vec<String>)> = Vec::new();
    // turn/steer request id → the text, so a "no active turn" error can start one.
    let mut steer_sent: std::collections::HashMap<i64, (String, Vec<String>)> = Default::default();
    // True from turn/start until the parent turn/completed. The id arrives later.
    let mut turn_open = false;
    // Child threads (spawned subagents) reporting on this connection: thread id -> active turn id.
    let mut lanes: std::collections::HashMap<String, Option<String>> = Default::default();
    let mut stopped_lanes: std::collections::HashSet<String> = Default::default();
    let mut stop_interrupt_ids: std::collections::HashMap<i64, String> = Default::default();
    let mut stop_fallback_ids: std::collections::HashMap<i64, String> = Default::default();
    // Command items not yet completed: item id → (process key, command, announced as background).
    let mut open_cmds: std::collections::HashMap<String, (String, String, bool)> = Default::default();

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                match cmd {
                    Cmd::Prompt { text, images } => match &thread_id {
                        Some(t) => {
                            next_id += 1;
                            turn_open = true;
                            p.send(&turn_start(next_id, t, &text, &images, &model, &effort)).await?;
                        }
                        None => queued.push((text, images)),
                    },
                    Cmd::Steer { text, images } => {
                        let thread = thread_id.clone();
                        let turn = turn_id.clone();
                        match (thread, turn) {
                        (Some(t), Some(u)) => {
                            next_id += 1;
                            steer_sent.insert(next_id, (text.clone(), images.clone()));
                            p.send(&turn_steer(next_id, &t, &u, &text, &images)).await?;
                        }
                        (Some(_), None) if turn_open => steer_hold.push((text, images)),
                        (Some(t), None) => {
                            next_id += 1;
                            turn_open = true;
                            p.send(&turn_start(next_id, &t, &text, &images, &model, &effort)).await?;
                        }
                        (None, _) => queued.push((text, images)),
                        }
                    }
                    Cmd::Interrupt => {
                        if let (Some(t), Some(u)) = (&thread_id, &turn_id) {
                            next_id += 1;
                            p.send(&json!({"jsonrpc":"2.0","id":next_id,"method":"turn/interrupt",
                                "params":{"threadId":t,"turnId":u}})).await?;
                        }
                    }
                    Cmd::SetModel(m) => {
                        emit.send(AgentEvent::Notice(format!("model → {m} (from next turn)")));
                        model = Some(m);
                    }
                    Cmd::SetEffort(e) => {
                        emit.send(AgentEvent::Notice(format!("reasoning → {e} (from next turn)")));
                        effort = Some(e);
                    }
                    Cmd::Answer { token, value } => {
                        p.send(&json!({"jsonrpc":"2.0","id":token,"result":{"decision":value}})).await?;
                    }
                    Cmd::StopProc(process) => {
                        if let Some(t) = &thread_id {
                            next_id += 1;
                            p.send(&json!({"jsonrpc":"2.0","id":next_id,"method":"thread/backgroundTerminals/terminate",
                                "params":{"threadId":t,"processId":process}})).await?;
                        }
                    }
                    Cmd::StopLane(key) => {
                        let req_id = next_id + 1;
                        if let Some((msg, fallback)) = stop_lane(req_id, &key, &mut lanes, &mut stopped_lanes, &emit) {
                            next_id = req_id;
                            if fallback {
                                stop_fallback_ids.insert(req_id, key);
                            } else {
                                stop_interrupt_ids.insert(req_id, key);
                            }
                            p.send(&msg).await?;
                        }
                    }
                }
            }
            line = p.lines.recv() => {
                let Some(v) = line else { return Err(anyhow!(p.exit_reason().await)) };

                // Responses to our own requests.
                if v.get("method").is_none() {
                    if handle_stop_response(&v, &mut lanes, &mut stop_interrupt_ids, &mut stop_fallback_ids, &emit) {
                        continue;
                    }
                    if let Some((text, images)) = v["id"].as_i64().and_then(|id| steer_sent.remove(&id)) {
                        if let Some(err) = v.get("error") {
                            let msg = err["message"].as_str().unwrap_or("steer failed");
                            // The turn ended before the steer landed: start a fresh one with the same text.
                            if msg.contains("no active turn") {
                                if let Some(t) = thread_id.clone() {
                                    next_id += 1;
                                    turn_open = true;
                                    p.send(&turn_start(next_id, &t, &text, &images, &model, &effort)).await?;
                                }
                            } else {
                                emit.send(AgentEvent::Error(one_line(msg, 300)));
                            }
                        }
                        continue;
                    }
                    if let Some(err) = v.get("error") {
                        // A thread with no turns has nothing saved to resume; start a fresh one.
                        if v["id"].as_i64() == Some(THREAD) && thread_id.is_none() && spec.resume.is_some() {
                            p.send(&json!({"jsonrpc":"2.0","id":THREAD,"method":"thread/start",
                                "params":{"cwd":spec.cwd,"model":model,"approvalPolicy":policy,
                                    "sandbox":sandbox,"developerInstructions":spec.instructions,"baseInstructions":base}})).await?;
                            spec.resume = None;
                            continue;
                        }
                        emit.send(AgentEvent::Error(one_line(&err["message"].as_str().unwrap_or("request failed").to_string(), 300)));
                        continue;
                    }
                    match v["id"].as_i64() {
                        Some(INIT) => {
                            p.send(&json!({"jsonrpc":"2.0","method":"initialized"})).await?;
                            let req = match &spec.resume {
                                Some(r) if spec.fork => json!({"jsonrpc":"2.0","id":THREAD,"method":"thread/fork",
                                    "params":{"threadId":r,"cwd":spec.cwd,"model":model,
                                        "approvalPolicy":policy,"sandbox":sandbox,"developerInstructions":spec.instructions,"baseInstructions":base}}),
                                Some(r) => json!({"jsonrpc":"2.0","id":THREAD,"method":"thread/resume",
                                    "params":{"threadId":r,"cwd":spec.cwd,"model":model,
                                        "approvalPolicy":policy,"sandbox":sandbox,"developerInstructions":spec.instructions,"baseInstructions":base}}),
                                None => json!({"jsonrpc":"2.0","id":THREAD,"method":"thread/start",
                                    "params":{"cwd":spec.cwd,"model":model,"approvalPolicy":policy,
                                        "sandbox":sandbox,"developerInstructions":spec.instructions,"baseInstructions":base}}),
                            };
                            p.send(&req).await?;
                            p.send(&json!({"jsonrpc":"2.0","id":MODELS,"method":"model/list","params":{}})).await?;
                            p.send(&json!({"jsonrpc":"2.0","id":LIMITS,"method":"account/rateLimits/read"})).await?;
                        }
                        Some(MODELS) => {
                            let ms: Vec<ModelInfo> = v["result"]["data"].as_array().into_iter().flatten()
                                .filter(|m| m["hidden"] != true)
                                .filter_map(|m| Some(ModelInfo {
                                    id: m["model"].as_str().or(m["id"].as_str())?.into(),
                                    label: m["displayName"].as_str().unwrap_or("").into(),
                                    desc: m["description"].as_str().unwrap_or("").into(),
                                    efforts: m["supportedReasoningEfforts"].as_array().into_iter().flatten()
                                        .filter_map(|e| e["reasoningEffort"].as_str().map(String::from)).collect(),
                                    default_effort: m["defaultReasoningEffort"].as_str().map(String::from),
                                }))
                                .collect();
                            if !ms.is_empty() {
                                emit.send(AgentEvent::Models(ms));
                            }
                        }
                        Some(LIMITS) => {
                            limits(&v["result"]["rateLimits"], &Direct(&emit));
                        }
                        Some(THREAD) => {
                            let t = v["result"]["thread"]["id"].as_str().unwrap_or("").to_string();
                            emit.send(AgentEvent::Ready { session: t.clone(), resumable: true });
                            for (text, images) in queued.drain(..) {
                                next_id += 1;
                                turn_open = true;
                                p.send(&turn_start(next_id, &t, &text, &images, &model, &effort)).await?;
                            }
                            thread_id = Some(t);
                        }
                        _ => {}
                    }
                    continue;
                }

                let method = v["method"].as_str().unwrap_or("");
                let params = &v["params"];

                // Requests from the server need an answer.
                if let Some(id) = v.get("id") {
                    match approval(method, params) {
                        Some((title, detail)) => emit.send(AgentEvent::Approval(ApprovalReq {
                            token: id.clone(),
                            title,
                            detail,
                            choices: vec![
                                Choice { key: 'y', label: "accept".into(), value: json!("accept") },
                                Choice { key: 'a', label: "accept for this session".into(), value: json!("acceptForSession") },
                                Choice { key: 'n', label: "decline".into(), value: json!("decline") },
                            ],
                            allow: Some(json!("accept")),
                        })),
                        None => {
                            p.send(&json!({"jsonrpc":"2.0","id":id,
                                "error":{"code":-32601,"message":"not supported by kiln"}})).await?;
                        }
                    }
                    continue;
                }

                // Commands still open when the turn ends keep running in the background.
                if params["threadId"].as_str() == thread_id.as_deref() || params["threadId"].is_null() {
                    let it = &params["item"];
                    if it["type"] == "commandExecution" {
                        let id = it["id"].as_str().unwrap_or("").to_string();
                        let key = it["processId"].as_str().map(String::from).unwrap_or_else(|| id.clone());
                        if method == "item/started" {
                            open_cmds.insert(id, (key, one_line(it["command"].as_str().unwrap_or("command"), 200), false));
                        } else if method == "item/completed" {
                            if let Some((key, _, true)) = open_cmds.remove(&id) {
                                emit.send(AgentEvent::ProcDone { key });
                            }
                        }
                    } else if method == "turn/completed" {
                        for (key, cmd, bg) in open_cmds.values_mut() {
                            if !*bg {
                                *bg = true;
                                emit.send(AgentEvent::ProcStart { key: key.clone(), command: cmd.clone() });
                            }
                        }
                    }
                }
                let parent_turn = turn_id.clone();
                route(method, params, &emit, &mut turn_id, thread_id.as_deref(), &mut lanes, &mut stopped_lanes);
                if parent_turn.is_some() && turn_id.is_none() {
                    turn_open = false;
                }
                if let Some(t) = thread_id.clone() {
                    if let Some(u) = turn_id.clone() {
                        for (text, images) in steer_hold.drain(..) {
                            next_id += 1;
                            steer_sent.insert(next_id, (text.clone(), images.clone()));
                            p.send(&turn_steer(next_id, &t, &u, &text, &images)).await?;
                        }
                    } else if !turn_open {
                        for (text, images) in steer_hold.drain(..) {
                            next_id += 1;
                            turn_open = true;
                            p.send(&turn_start(next_id, &t, &text, &images, &model, &effort)).await?;
                        }
                    }
                }
            }
        }
    }
}

fn turn_input(text: &str, images: &[String]) -> Vec<Value> {
    let mut input: Vec<Value> = images.iter().filter(|p| crate::app::is_image(p))
        .map(|p| json!({"type":"localImage","path":p})).collect();
    input.push(json!({"type":"text","text":text}));
    input
}

fn turn_start(id: i64, thread: &str, text: &str, images: &[String], model: &Option<String>, effort: &Option<String>) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"turn/start","params":{
        "threadId":thread,"model":model,"effort":effort,"input":turn_input(text, images)}})
}

/// Mid-turn correction. `expected` is the turn that is running; codex rejects the
/// request when that is no longer the active turn.
fn turn_steer(id: i64, thread: &str, expected: &str, text: &str, images: &[String]) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"turn/steer","params":{
        "threadId":thread,"expectedTurnId":expected,"input":turn_input(text, images)}})
}

fn approval(method: &str, p: &Value) -> Option<(String, String)> {
    match method {
        "item/commandExecution/requestApproval" => {
            let cmd = match &p["command"] {
                Value::String(s) => s.clone(),
                Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "),
                _ => String::new(),
            };
            let mut detail = super::unwrap_shell(&cmd);
            if let Some(r) = p["reason"].as_str() {
                detail.push_str(&format!("\nreason: {r}"));
            }
            Some(("codex wants to run a command".into(), detail))
        }
        "item/fileChange/requestApproval" => {
            let detail = p["reason"].as_str().unwrap_or("apply file changes").to_string();
            Some(("codex wants to edit files".into(), detail))
        }
        _ => None,
    }
}

/// Build the JSON-RPC stop request for a known child thread and mark its lane stopped.
/// Uses `turn/interrupt` when an active `turnId` is known, falling back to `thread/archive`.
fn stop_lane(
    id: i64,
    key: &str,
    lanes: &mut std::collections::HashMap<String, Option<String>>,
    stopped_lanes: &mut std::collections::HashSet<String>,
    emit: &Emitter,
) -> Option<(Value, bool)> {
    let active_turn = lanes.get(key)?;
    let first_stop = stopped_lanes.insert(key.to_string());
    let req = if let Some(tid) = active_turn.as_deref() {
        (
            json!({"jsonrpc":"2.0","id":id,"method":"turn/interrupt",
                "params":{"threadId":key,"turnId":tid}}),
            false,
        )
    } else {
        (
            json!({"jsonrpc":"2.0","id":id,"method":"thread/archive",
                "params":{"threadId":key}}),
            true,
        )
    };
    if first_stop {
        emit.send(AgentEvent::LaneDone {
            key: key.to_string(),
            ok: false,
            summary: "stopped".into(),
        });
    }
    Some(req)
}

/// Handle JSON-RPC responses for `turn/interrupt` and `thread/archive` issued by `stop_lane`.
fn handle_stop_response(
    v: &Value,
    lanes: &mut std::collections::HashMap<String, Option<String>>,
    stop_interrupt_ids: &mut std::collections::HashMap<i64, String>,
    stop_fallback_ids: &mut std::collections::HashMap<i64, String>,
    emit: &Emitter,
) -> bool {
    let Some(id) = v["id"].as_i64() else { return false };
    if let Some(key) = stop_interrupt_ids.remove(&id) {
        if let Some(err) = v.get("error") {
            let msg = one_line(err["message"].as_str().unwrap_or("request failed"), 240);
            emit.send(AgentEvent::Lane {
                key,
                ev: Box::new(AgentEvent::Error(format!("turn/interrupt failed: {msg}"))),
            });
        } else if let Some(slot) = lanes.get_mut(&key) {
            *slot = None;
        }
        return true;
    }
    if let Some(key) = stop_fallback_ids.remove(&id) {
        if let Some(err) = v.get("error") {
            let msg = one_line(err["message"].as_str().unwrap_or("request failed"), 240);
            emit.send(AgentEvent::Lane {
                key,
                ev: Box::new(AgentEvent::Error(format!("thread/archive failed: {msg}"))),
            });
        }
        return true;
    }
    false
}

/// Send a notification to the room, or to a subagent's lane when it names
/// another thread: a child's `turn/completed` must never end the parent turn.
fn route(
    method: &str,
    p: &Value,
    emit: &Emitter,
    turn_id: &mut Option<String>,
    main: Option<&str>,
    lanes: &mut std::collections::HashMap<String, Option<String>>,
    stopped_lanes: &mut std::collections::HashSet<String>,
) {
    // Spawned agents appear as collabAgentToolCall items on the parent.
    if matches!(method, "item/started" | "item/completed") && p["item"]["type"] == "collabAgentToolCall" {
        let it = &p["item"];
        for r in it["receiverThreadIds"].as_array().into_iter().flatten() {
            let Some(key) = r.as_str() else { continue };
            if it["tool"] == "spawnAgent" && !lanes.contains_key(key) {
                lanes.insert(key.to_string(), None);
                let prompt = it["prompt"].as_str().unwrap_or("").to_string();
                emit.send(AgentEvent::LaneStart {
                    key: key.into(),
                    title: one_line(&prompt, 60),
                    agent: it["model"].as_str().unwrap_or("agent").into(),
                    prompt,
                });
            }
            if let Some(st) = it["agentsStates"][key]["status"].as_str() {
                if matches!(st, "completed" | "errored" | "interrupted" | "shutdown" | "notFound") {
                    if let Some(slot) = lanes.get_mut(key) {
                        *slot = None;
                    }
                    if !stopped_lanes.contains(key) {
                        let summary = it["agentsStates"][key]["message"].as_str().unwrap_or("").to_string();
                        emit.send(AgentEvent::LaneDone { key: key.into(), ok: st == "completed", summary });
                    }
                }
            }
        }
        return;
    }
    let tid = p["threadId"].as_str();
    match (tid, main) {
        (Some(t), Some(m)) if t != m => {
            if !lanes.contains_key(t) {
                lanes.insert(t.to_string(), None);
                emit.send(AgentEvent::LaneStart {
                    key: t.into(), title: "subagent".into(), agent: "codex".into(), prompt: String::new(),
                });
            }
            if stopped_lanes.contains(t) {
                if method == "turn/completed" {
                    if let Some(slot) = lanes.get_mut(t) {
                        *slot = None;
                    }
                }
                return;
            }
            if method == "turn/completed" {
                if let Some(slot) = lanes.get_mut(t) {
                    *slot = None;
                }
                let ok = !matches!(p["turn"]["status"].as_str(), Some("failed" | "interrupted"));
                emit.send(AgentEvent::LaneDone { key: t.into(), ok, summary: String::new() });
                return;
            }
            let child_turn = lanes.get_mut(t).expect("lane inserted above");
            notification(method, p, &LaneSink(emit, t.to_string()), child_turn);
        }
        _ => notification(method, p, &Direct(emit), turn_id),
    }
}

trait Sink {
    fn send(&self, ev: AgentEvent);
}
struct Direct<'a>(&'a Emitter);
impl Sink for Direct<'_> {
    fn send(&self, ev: AgentEvent) {
        self.0.send(ev)
    }
}
/// Codex reports a primary and secondary window; label each by its length.
fn limits(r: &Value, emit: &dyn Sink) {
    let mut out = Vec::new();
    for k in ["primary", "secondary"] {
        let w = &r[k];
        let Some(pct) = w["usedPercent"].as_f64() else { continue };
        let label = match w["windowDurationMins"].as_i64() {
            Some(m) if m >= 1440 => format!("{}d", (m + 720) / 1440),
            Some(m) if m >= 60 => format!("{}h", (m + 30) / 60),
            Some(m) => format!("{m}m"),
            None => k[..1].to_string(),
        };
        out.push(Window { label, used: (pct / 100.0).clamp(0.0, 1.0), resets: w["resetsAt"].as_i64() });
    }
    if !out.is_empty() {
        emit.send(AgentEvent::Limits(out));
    }
}

struct LaneSink<'a>(&'a Emitter, String);
impl Sink for LaneSink<'_> {
    fn send(&self, ev: AgentEvent) {
        match ev {
            // Only the room's own turn has approvals to clear and a turn to end.
            AgentEvent::ApprovalGone | AgentEvent::TurnDone { .. } | AgentEvent::Quota(_) | AgentEvent::Limits(_) | AgentEvent::Context { .. } | AgentEvent::Spend { .. } => {}
            ev => self.0.send(AgentEvent::Lane { key: self.1.clone(), ev: Box::new(ev) }),
        }
    }
}

fn notification(method: &str, p: &Value, emit: &dyn Sink, turn_id: &mut Option<String>) {
    match method {
        "turn/started" => *turn_id = p["turn"]["id"].as_str().map(String::from),
        "turn/diff/updated" => emit.send(AgentEvent::TurnDiff),
        "turn/plan/updated" => {
            let steps = p["plan"].as_array().into_iter().flatten().map(|s| {
                let st = match s["status"].as_str() { Some("completed") => 2, Some("inProgress") => 1, _ => 0 };
                (s["step"].as_str().unwrap_or("").to_string(), st)
            }).collect();
            emit.send(AgentEvent::Plan(steps));
        }
        "item/agentMessage/delta" => {
            if let Some(d) = p["delta"].as_str() {
                emit.send(AgentEvent::TextDelta(d.into()));
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            if let Some(d) = p["delta"].as_str() {
                emit.send(AgentEvent::ThinkingDelta(d.into()));
            }
        }
        "item/started" => {
            let it = &p["item"];
            if it["type"] == "agentMessage" {
                emit.send(AgentEvent::Break);
            }
            let id = it["id"].as_str().unwrap_or("").to_string();
            let (title, detail) = match it["type"].as_str().unwrap_or("") {
                "commandExecution" => ("run".to_string(), preview(&it["command"])),
                "fileChange" => ("edit".to_string(), changed_paths(it)),
                "mcpToolCall" => (
                    format!("{}.{}", it["server"].as_str().unwrap_or("mcp"), it["tool"].as_str().unwrap_or("tool")),
                    preview(&it["arguments"]),
                ),
                "webSearch" => ("search".to_string(), preview(&it["query"])),
                _ => return,
            };
            emit.send(AgentEvent::ToolStart { id, title, detail });
        }
        "item/completed" => {
            let it = &p["item"];
            let id = it["id"].as_str().unwrap_or("").to_string();
            match it["type"].as_str().unwrap_or("") {
                "commandExecution" => {
                    let ok = it["exitCode"].as_i64().map(|c| c == 0).unwrap_or(true)
                        && it["status"].as_str() != Some("failed");
                    let out = it["aggregatedOutput"].as_str().unwrap_or("");
                    emit.send(AgentEvent::ToolEnd { id, ok, output: tail_lines(out, 8) });
                }
                "fileChange" | "mcpToolCall" | "webSearch" => {
                    let ok = !matches!(it["status"].as_str(), Some("failed") | Some("declined"));
                    emit.send(AgentEvent::ToolEnd { id, ok, output: String::new() });
                }
                _ => {}
            }
        }
        "turn/completed" => {
            let t = &p["turn"];
            if t["status"] == "failed" {
                let msg = t["error"]["message"].as_str().unwrap_or("turn failed");
                emit.send(AgentEvent::Error(one_line(msg, 300)));
            }
            *turn_id = None;
            emit.send(AgentEvent::ApprovalGone);
            emit.send(AgentEvent::TurnDone { usage: None });
        }
        "thread/tokenUsage/updated" => {
            let used = p["tokenUsage"]["last"]["totalTokens"].as_u64().unwrap_or(0);
            let size = p["tokenUsage"]["modelContextWindow"].as_u64().unwrap_or(0);
            emit.send(AgentEvent::Context { used, size });
            if let Some(total) = p["tokenUsage"]["total"]["totalTokens"].as_u64() {
                emit.send(AgentEvent::Spend { cost: 0.0, tokens: Some(total) });
            }
        }
        "account/rateLimits/updated" => {
            limits(&p["rateLimits"], emit);
        }
        "error" => {
            if !p["willRetry"].as_bool().unwrap_or(false) {
                let msg = p["error"]["message"].as_str().unwrap_or("error");
                emit.send(AgentEvent::Error(one_line(msg, 300)));
            }
        }
        _ => {}
    }
}

fn changed_paths(it: &Value) -> String {
    it["changes"]
        .as_array()
        .map(|cs| {
            cs.iter()
                .filter_map(|c| c["path"].as_str())
                .map(|p| p.rsplit('/').next().unwrap_or(p))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// Every SKILL.md in the user's global skill folders (as written and resolved).
fn global_skills() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else { return Vec::new() };
    let mut out = Vec::new();
    fn walk(d: &std::path::Path, depth: u8, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n == "SKILL.md") {
                out.push(p.display().to_string());
                if let Ok(c) = std::fs::canonicalize(&p) {
                    out.push(c.display().to_string());
                }
            } else if depth > 0 && p.is_dir() {
                walk(&p, depth - 1, out);
            }
        }
    }
    for root in [".agents/skills", ".codex/skills", ".codex/plugins"] {
        walk(&home.join(root), 7, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::event::Msg>) -> Vec<AgentEvent> {
        let mut out = Vec::new();
        while let Ok(crate::event::Msg::Agent(_, ev)) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    #[test]
    fn research_isolates_existing_mcp_and_passes_only_the_key_name() {
        let args = ["mcp".to_owned(), "--research".to_owned()];
        let table = research_mcp_override(&[("other".into(), true), ("already-off".into(), false)], "/path/kiln", &args).unwrap();
        assert!(table.contains("\"other\"={enabled=false}"));
        assert!(!table.contains("already-off"));
        assert!(table.contains("kiln_research={command=\"/path/kiln\""));
        assert!(table.contains("env_vars=[\"FIRECRAWL_API_KEY\"]"));
        assert!(research_mcp_override(&[("kiln_research".into(), false)], "/path/kiln", &args).is_err());
    }

    #[test]
    fn turn_start_sends_images_as_local_images() {
        let request = turn_start(10, "room", "Look at these", &[
            "/tmp/Clipboard image 1.png".into(),
            "/tmp/notes.pdf".into(),
            "/tmp/photo.JPEG".into(),
        ], &None, &None);
        assert_eq!(request["params"]["input"], json!([
            {"type":"localImage","path":"/tmp/Clipboard image 1.png"},
            {"type":"localImage","path":"/tmp/photo.JPEG"},
            {"type":"text","text":"Look at these"},
        ]));
    }

    #[test]
    fn turn_steer_names_the_active_turn() {
        let request = turn_steer(11, "room", "turn-9", "keep the parser", &["/tmp/photo.JPEG".into()]);
        assert_eq!(request["method"], "turn/steer");
        assert_eq!(request["params"]["threadId"], "room");
        assert_eq!(request["params"]["expectedTurnId"], "turn-9");
        assert_eq!(request["params"]["input"], json!([
            {"type":"localImage","path":"/tmp/photo.JPEG"},
            {"type":"text","text":"keep the parser"},
        ]));
    }

    #[test]
    fn tracks_child_turn_ids_without_touching_parent_turn() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter { id: 1, out: tx };
        let mut parent_turn = None;
        let mut lanes: HashMap<String, Option<String>> = HashMap::new();
        let mut stopped: HashSet<String> = HashSet::new();

        route(
            "turn/started",
            &json!({"threadId": "main-1", "turn": {"id": "turn-main"}}),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        route(
            "item/started",
            &json!({
                "threadId": "main-1",
                "item": {
                    "type": "collabAgentToolCall",
                    "tool": "spawnAgent",
                    "prompt": "check codex tests",
                    "model": "o3",
                    "receiverThreadIds": ["child-1"]
                }
            }),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        assert_eq!(lanes.get("child-1"), Some(&None));

        route(
            "turn/started",
            &json!({"threadId": "child-1", "turn": {"id": "turn-child-1"}}),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        assert_eq!(parent_turn.as_deref(), Some("turn-main"));
        assert_eq!(lanes.get("child-1").and_then(|v| v.as_deref()), Some("turn-child-1"));

        route(
            "turn/completed",
            &json!({"threadId": "child-1", "turn": {"id": "turn-child-1", "status": "completed"}}),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        assert_eq!(parent_turn.as_deref(), Some("turn-main"));
        assert_eq!(lanes.get("child-1"), Some(&None));

        let evs = drain(&mut rx);
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::LaneStart { key, .. } if key == "child-1")));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::LaneDone { key, ok: true, .. } if key == "child-1")));
        assert!(!evs.iter().any(|e| matches!(e, AgentEvent::TurnDone { .. })));
    }

    #[test]
    fn stop_lane_sends_turn_interrupt_for_active_child_turn() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter { id: 1, out: tx };
        let mut parent_turn = Some("turn-main".to_string());
        let mut lanes: HashMap<String, Option<String>> = HashMap::new();
        let mut stopped: HashSet<String> = HashSet::new();

        for (method, params) in [
            (
                "item/started",
                json!({
                    "threadId": "main-1",
                    "item": {
                        "type": "collabAgentToolCall",
                        "tool": "spawnAgent",
                        "prompt": "task a",
                        "receiverThreadIds": ["child-a", "child-b"]
                    }
                }),
            ),
            ("turn/started", json!({"threadId": "child-a", "turn": {"id": "turn-a"}})),
            ("turn/started", json!({"threadId": "child-b", "turn": {"id": "turn-b"}})),
        ] {
            route(method, &params, &emit, &mut parent_turn, Some("main-1"), &mut lanes, &mut stopped);
        }
        let _ = drain(&mut rx);

        let (payload, fallback) = stop_lane(42, "child-a", &mut lanes, &mut stopped, &emit).expect("stop payload");
        assert!(!fallback);
        assert_eq!(
            payload,
            json!({
                "jsonrpc": "2.0",
                "id": 42,
                "method": "turn/interrupt",
                "params": {
                    "threadId": "child-a",
                    "turnId": "turn-a"
                }
            })
        );
        assert_eq!(lanes.get("child-a").and_then(|v| v.as_deref()), Some("turn-a"));
        assert_eq!(lanes.get("child-b").and_then(|v| v.as_deref()), Some("turn-b"));
        assert_eq!(parent_turn.as_deref(), Some("turn-main"));

        let evs = drain(&mut rx);
        assert_eq!(evs.len(), 1);
        assert!(matches!(&evs[0], AgentEvent::LaneDone { key, ok: false, summary } if key == "child-a" && summary == "stopped"));

        // Interrupt succeeds -> clears active turnId for child-a.
        let mut interrupt_ids = HashMap::from([(42, "child-a".to_string())]);
        let mut fallback_ids = HashMap::new();
        assert!(handle_stop_response(
            &json!({"jsonrpc": "2.0", "id": 42, "result": {}}),
            &mut lanes,
            &mut interrupt_ids,
            &mut fallback_ids,
            &emit,
        ));
        assert_eq!(lanes.get("child-a"), Some(&None));

        // Late notifications, turn/started, and completion for the stopped child do not resurrect it.
        route(
            "turn/started",
            &json!({"threadId": "child-a", "turn": {"id": "turn-late"}}),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        route(
            "item/agentMessage/delta",
            &json!({"threadId": "child-a", "delta": "late"}),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        route(
            "turn/completed",
            &json!({"threadId": "child-a", "turn": {"id": "turn-a", "status": "interrupted"}}),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        route(
            "item/completed",
            &json!({
                "threadId": "main-1",
                "item": {
                    "type": "collabAgentToolCall",
                    "tool": "spawnAgent",
                    "receiverThreadIds": ["child-a"],
                    "agentsStates": {"child-a": {"status": "interrupted", "message": "cancelled"}}
                }
            }),
            &emit,
            &mut parent_turn,
            Some("main-1"),
            &mut lanes,
            &mut stopped,
        );
        assert!(drain(&mut rx).is_empty());
        assert!(stopped.contains("child-a"));
        assert_eq!(parent_turn.as_deref(), Some("turn-main"));
    }

    #[test]
    fn stop_lane_ignores_unknown_key_and_keeps_turn_id_on_failed_interrupt() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter { id: 1, out: tx };
        let mut lanes: HashMap<String, Option<String>> = HashMap::from([("child-a".into(), Some("turn-a".into()))]);
        let mut stopped: HashSet<String> = HashSet::new();

        assert!(stop_lane(7, "unknown-child", &mut lanes, &mut stopped, &emit).is_none());
        assert!(!stopped.contains("unknown-child"));
        assert!(drain(&mut rx).is_empty());

        let (payload, fallback) = stop_lane(8, "child-a", &mut lanes, &mut stopped, &emit).expect("stop payload");
        assert!(!fallback);
        assert_eq!(payload["method"], "turn/interrupt");
        assert_eq!(lanes.get("child-a").and_then(|v| v.as_deref()), Some("turn-a"));
        let _ = drain(&mut rx);

        let mut interrupt_ids = HashMap::from([(8, "child-a".to_string())]);
        let mut fallback_ids = HashMap::new();
        assert!(handle_stop_response(
            &json!({"jsonrpc": "2.0", "id": 8, "error": {"code": -32000, "message": "turn busy"}}),
            &mut lanes,
            &mut interrupt_ids,
            &mut fallback_ids,
            &emit,
        ));
        assert_eq!(lanes.get("child-a").and_then(|v| v.as_deref()), Some("turn-a"));
        let evs = drain(&mut rx);
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Lane { key, ev }]
            if key == "child-a" && matches!(ev.as_ref(), AgentEvent::Error(m) if m.contains("turn/interrupt failed: turn busy"))
        ));
    }

    #[test]
    fn stop_lane_falls_back_to_thread_archive_without_active_turn() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter { id: 1, out: tx };
        let mut lanes: HashMap<String, Option<String>> = HashMap::from([("child-idle".into(), None)]);
        let mut stopped: HashSet<String> = HashSet::new();

        let (payload, fallback) = stop_lane(99, "child-idle", &mut lanes, &mut stopped, &emit).expect("fallback payload");
        assert!(fallback);
        assert_eq!(
            payload,
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "thread/archive",
                "params": {
                    "threadId": "child-idle"
                }
            })
        );
        let evs = drain(&mut rx);
        assert!(matches!(evs.as_slice(), [AgentEvent::LaneDone { key, ok: false, summary }] if key == "child-idle" && summary == "stopped"));

        // thread/archive errors surface cleanly on the lane rather than being dropped or failing the parent.
        let mut interrupt_ids = HashMap::new();
        let mut fallback_ids = HashMap::from([(99, "child-idle".to_string())]);
        assert!(handle_stop_response(
            &json!({"jsonrpc": "2.0", "id": 99, "error": {"code": -32001, "message": "already archived"}}),
            &mut lanes,
            &mut interrupt_ids,
            &mut fallback_ids,
            &emit,
        ));
        let evs = drain(&mut rx);
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Lane { key, ev }]
            if key == "child-idle" && matches!(ev.as_ref(), AgentEvent::Error(m) if m.contains("thread/archive failed: already archived"))
        ));
    }
}
