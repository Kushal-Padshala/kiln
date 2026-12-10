//! Claude Code over its headless stream-json protocol (the same wire the
//! Agent SDK uses). Tool approvals come back to us as `can_use_tool`
//! control requests because of `--permission-prompt-tool stdio`.

use std::collections::{HashMap, HashSet};

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{command, one_line, preview, tail_lines, Emitter, Proc, Spec};
use crate::event::{AgentEvent, ApprovalReq, Choice, Cmd, ModelInfo, Window};

pub async fn run(spec: Spec, mut rx: UnboundedReceiver<Cmd>, emit: Emitter) -> anyhow::Result<()> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(m) = &spec.model {
        args.push("--model".into());
        args.push(m.clone());
    }
    if let Some(e) = &spec.effort {
        args.push("--effort".into());
        args.push(e.clone());
    }
    if let Some(r) = &spec.resume {
        args.push("--resume".into());
        args.push(r.clone());
        if spec.fork {
            args.push("--fork-session".into());
        }
    }
    // kiln is the harness: its own system prompt replaces claude's, and its own tools replace the built-ins.
    let own_tools = !spec.native && !spec.python && !spec.orchestrate;
    if spec.research {
        let (exe, mcp_args) = crate::research::server()?;
        let mut server = json!({"type":"stdio","command":exe,"args":mcp_args});
        if crate::research::firecrawl_enabled() {
            server["env"] = json!({(crate::research::FIRECRAWL_KEY_ENV): "${FIRECRAWL_API_KEY}"});
        }
        args.extend([
            "--system-prompt".into(), crate::research::INSTRUCTIONS.into(),
            "--disable-slash-commands".into(),
            "--restricted".into(),
            "--setting-sources".into(), String::new(),
            "--permission-mode".into(), "dontAsk".into(),
            "--tools".into(), "WebSearch".into(),
            "--strict-mcp-config".into(),
            "--mcp-config".into(),
            json!({"mcpServers":{"kiln_research":server}}).to_string(),
            "--allowedTools".into(), "WebSearch,mcp__kiln_research__research_search,mcp__kiln_research__research_read,mcp__kiln_research__research_render".into(),
        ]);
    } else if spec.native {
        if let Some(x) = &spec.instructions {
            args.push("--append-system-prompt".into());
            args.push(x.clone());
        }
    } else {
        let harness_ctx = spec.harness.as_ref().map(super::HarnessSpec::as_context);
        let mut sys = crate::drive::system_with_harness(&spec.cwd, spec.model.as_deref().unwrap_or("claude"), own_tools, harness_ctx.as_ref());
        if let Some(x) = &spec.instructions {
            sys.push_str("\n\n");
            sys.push_str(x);
        }
        args.push("--system-prompt".into());
        args.push(sys);
        // Keep the CLI's own global memory, CLAUDE.md files, skills and MCP servers out.
        args.push("--disable-slash-commands".into());
        args.push("--strict-mcp-config".into());
    }
    if own_tools && !spec.research && !spec.link.is_empty() {
        args.push("--tools".into());
        args.push(String::new());
    }
    // kiln's todo/reminder tools, added beside the user's own MCP servers and pre-allowed.
    if !spec.research && let Some((exe, a, env)) = crate::todo::server(&spec.cwd, &spec.link) {
        let env: serde_json::Map<String, Value> = env.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
        args.push("--mcp-config".into());
        let mut servers = serde_json::Map::new();
        // The person's own MCP servers they switched on in /connect.
        for (name, cfg) in crate::integrations::enabled_mcp() {
            servers.insert(name, cfg);
        }
        servers.insert("kiln".into(), json!({"type":"stdio","command":exe,"args":a,"env":env}));
        args.push(json!({ "mcpServers": servers }).to_string());
        args.push("--allowedTools".into());
        args.push(crate::todo::allowed().map(|t| format!("mcp__kiln__{t}")).collect::<Vec<_>>().join(","));
    }
    if spec.python && !spec.research {
        // One tool: kiln's Python kernel (an MCP tool). An orchestrator keeps only what it plans with.
        args.push("--tools".into());
        args.push(if spec.orchestrate { "Agent,TodoWrite".into() } else { String::new() });
    }
    if spec.orchestrate && !spec.research {
        // A PreToolUse hook (`kiln gate`) refuses every tool the main agent calls itself
        // except planning and delegation; subagents (which carry an agent_id) pass.
        if let Ok(exe) = std::env::current_exe() {
            let cmd = format!("'{}' gate", exe.display().to_string().replace('\'', "'\\''"));
            args.push("--settings".into());
            args.push(json!({"hooks":{"PreToolUse":[{"matcher":"*","hooks":[{"type":"command","command":cmd}]}]}}).to_string());
        }
    }
    let mut cmd = command("claude", "claude", &args, &spec);
    // Python cells (tests, builds) can run for minutes.
    cmd.env("MCP_TOOL_TIMEOUT", "900000");
    if !spec.native {
        cmd.env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
        cmd.env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1");
    }
    let mut p = Proc::start(cmd)?;
    p.send(&json!({"type":"control_request","request_id":"kiln-init","request":{"subtype":"initialize"}}))
        .await?;

    let mut seq = 0u64;
    let mut always: HashSet<String> = HashSet::new();
    // `total_cost_usd` is cumulative for this process; report the growth.
    let mut cost_seen = 0.0f64;
    let mut tasks: HashMap<String, String> = HashMap::new();

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                seq += 1;
                match cmd {
                    Cmd::Prompt { text, images } | Cmd::Steer { text, images } => {
                        // A user message while a turn is open is Claude's steer: the CLI
                        // delivers it when the current tool calls finish, in the same turn.
                        match user_message(&text, &images) {
                            Ok(message) => p.send(&message).await?,
                            Err(e) => {
                                emit.send(AgentEvent::Error(e.to_string()));
                                emit.send(AgentEvent::TurnDone { usage: None });
                            }
                        }
                    }
                    Cmd::Interrupt => {
                        p.send(&json!({"type":"control_request","request_id":format!("kiln-{seq}"),
                            "request":{"subtype":"interrupt"}})).await?;
                    }
                    Cmd::StopProc(key) | Cmd::StopLane(key) => {
                        // A subagent lane is keyed by its tool call; stop_task wants the task id.
                        let task = tasks.iter().find(|(_, v)| **v == key).map(|(k, _)| k.clone()).unwrap_or(key);
                        p.send(&json!({"type":"control_request","request_id":format!("kiln-stop-{seq}"),
                            "request":{"subtype":"stop_task","task_id":task}})).await?;
                    }
                    Cmd::SetModel(m) => {
                        p.send(&json!({"type":"control_request","request_id":format!("kiln-{seq}"),
                            "request":{"subtype":"set_model","model":m}})).await?;
                        emit.send(AgentEvent::Notice(format!("model → {m}")));
                    }
                    // Effort is a launch flag; the app restarts the process to change it.
                    Cmd::SetEffort(_) => {}
                    Cmd::Answer { token, value } => {
                        let (req_id, input, tool) = (
                            token["id"].clone(),
                            token["input"].clone(),
                            token["tool"].as_str().unwrap_or("").to_string(),
                        );
                        let behavior = value.as_str().unwrap_or("deny");
                        if behavior == "always" {
                            always.insert(tool);
                        }
                        let response = if behavior == "deny" {
                            json!({"behavior":"deny","message":"The user declined this action."})
                        } else {
                            json!({"behavior":"allow","updatedInput":input})
                        };
                        p.send(&json!({"type":"control_response","response":{
                            "subtype":"success","request_id":req_id,"response":response}})).await?;
                    }
                }
            }
            line = p.lines.recv() => {
                let Some(v) = line else { return Err(anyhow!(p.exit_reason().await)) };
                if let Some(reply) = handle(&v, &emit, &always, &mut cost_seen, &mut tasks) {
                    p.send(&reply).await?;
                }
            }
        }
    }
}

fn user_message(text: &str, images: &[String]) -> anyhow::Result<Value> {
    let mut parts = Vec::new();
    for path in images.iter().filter(|p| crate::app::is_image(p)) {
        let (mime, data) = super::image_b64(path)
            .ok_or_else(|| anyhow!("Could not read attached image: {}", path.rsplit('/').next().unwrap_or(path)))?;
        parts.push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}}));
    }
    let content = if parts.is_empty() {
        json!(text)
    } else {
        parts.push(json!({"type":"text","text":text}));
        Value::Array(parts)
    };
    Ok(json!({"type":"user","message":{"role":"user","content":content}}))
}

/// Translate one stdout line. Returns a message to write back, if any.
/// `tasks` maps a subagent's task id to the tool call that launched it (its lane key).
fn handle(
    v: &Value,
    emit: &Emitter,
    always: &HashSet<String>,
    cost_seen: &mut f64,
    tasks: &mut HashMap<String, String>,
) -> Option<Value> {
    // A subagent's own messages carry the id of the tool call that launched it.
    // They belong to its lane, never to the room's transcript.
    if let Some(lane) = v["parent_tool_use_id"].as_str().filter(|s| !s.is_empty()) {
        sub_line(v, lane, emit);
        return None;
    }
    match v["type"].as_str()? {
        // Background shell commands are tasks too (task_type local_bash): they go to the
        // room's process list, keyed by task id, which is what stop_task takes.
        "system" if v["subtype"] == "task_started" && v["task_type"] == "local_bash" => {
            let task = v["task_id"].as_str().unwrap_or("").to_string();
            let tool = v["tool_use_id"].as_str().unwrap_or("");
            let command = tasks.remove(&format!("cmd:{tool}")).or_else(|| v["description"].as_str().map(String::from)).unwrap_or_else(|| "command".into());
            // A subagent's own background command: the subagent is not done until it ends.
            tasks.insert(format!("bash:{task}"), v["parent_task_id"].as_str().unwrap_or("").to_string());
            emit.send(AgentEvent::ProcStart { key: task, command });
        }
        "system" if v["subtype"] == "task_started" && (v["task_type"] == "local_agent" || v["subagent_type"].is_string()) => {
            let key = v["tool_use_id"].as_str().unwrap_or("").to_string();
            if let Some(task) = v["task_id"].as_str() {
                tasks.insert(task.into(), key.clone());
            }
            emit.send(AgentEvent::LaneStart {
                key,
                title: v["description"].as_str().unwrap_or("subagent").into(),
                agent: v["subagent_type"].as_str().unwrap_or("agent").into(),
                prompt: v["prompt"].as_str().unwrap_or("").into(),
            });
        }
        "system" if matches!(v["subtype"].as_str(), Some("task_updated" | "task_notification"))
            && v["task_id"].as_str().is_some_and(|t| tasks.contains_key(&format!("bash:{t}"))) =>
        {
            let st = v["patch"]["status"].as_str().or(v["status"].as_str()).unwrap_or("");
            if v["subtype"] == "task_notification" || !matches!(st, "running" | "pending" | "") {
                let task = v["task_id"].as_str().unwrap_or("").to_string();
                let owner = tasks.remove(&format!("bash:{task}")).unwrap_or_default();
                emit.send(AgentEvent::ProcDone { key: task });
                // The owning subagent said it finished while this ran: close its lane now.
                let still = tasks.iter().any(|(k, v)| k.starts_with("bash:") && *v == owner);
                if !owner.is_empty() && !still {
                    if let Some(held) = tasks.remove(&format!("held:{owner}")) {
                        let (ok, summary) = held.split_once('|').unwrap_or(("1", ""));
                        if let Some(key) = tasks.get(&owner).cloned() {
                            emit.send(AgentEvent::LaneDone { key, ok: ok == "1", summary: summary.into() });
                        }
                    }
                }
            }
        }
        "system" if v["subtype"] == "task_updated" => {
            let st = v["patch"]["status"].as_str().unwrap_or("");
            if matches!(st, "failed" | "killed" | "cancelled" | "error") {
                if let Some(key) = v["task_id"].as_str().and_then(|t| tasks.get(t)) {
                    emit.send(AgentEvent::LaneDone { key: key.clone(), ok: false, summary: st.into() });
                }
            }
        }
        "system" if v["subtype"] == "task_notification" => {
            let key = v["tool_use_id"].as_str().map(String::from)
                .or_else(|| v["task_id"].as_str().and_then(|t| tasks.get(t)).cloned())
                .unwrap_or_default();
            let u = &v["usage"];
            // The lane already shows the subagent's reply; the summary is the bill.
            let ok = v["status"].as_str().is_none_or(|s| s == "completed");
            let mut summary = if ok { "finished".to_string() } else { format!("stopped: {}", v["status"].as_str().unwrap_or("")) };
            if let Some(n) = u["tool_uses"].as_u64() {
                let secs = u["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0;
                let toks = u["total_tokens"].as_u64().unwrap_or(0);
                summary.push_str(&format!(" · {n} tool{} · {}k tokens · {secs:.0}s", if n == 1 { "" } else { "s" }, toks / 1000));
            }
            let task = v["task_id"].as_str().unwrap_or("");
            if !task.is_empty() && tasks.iter().any(|(k, o)| k.starts_with("bash:") && o == task) {
                // Still has its own background command running; it will report again.
                tasks.insert(format!("held:{task}"), format!("{}|{summary}", if ok { "1" } else { "0" }));
                return None;
            }
            tasks.remove(&format!("held:{task}"));
            emit.send(AgentEvent::LaneDone { key, ok, summary });
        }
        "system" if v["subtype"] == "init" => {
            emit.send(AgentEvent::Ready { session: v["session_id"].as_str().unwrap_or("").into(), resumable: true });
        }
        "control_response" if v["response"]["request_id"] == "kiln-init" => {
            let r = &v["response"]["response"];
            // Claude only announces its session on the first message; the answer to
            // initialize is the earliest sign it's up and listening.
            emit.send(AgentEvent::Ready { session: String::new(), resumable: true });
            let models: Vec<ModelInfo> = r["models"].as_array().into_iter().flatten().filter_map(|m| {
                Some(ModelInfo {
                    id: m["value"].as_str()?.into(),
                    label: m["displayName"].as_str().unwrap_or("").into(),
                    desc: m["description"].as_str().unwrap_or("").into(),
                    efforts: m["supportedEffortLevels"].as_array().into_iter().flatten()
                        .filter_map(|e| e.as_str().map(String::from)).collect(),
                    default_effort: None,
                })
            }).collect();
            if !models.is_empty() {
                emit.send(AgentEvent::Models(models));
            }
            if let Some(plan) = r["account"]["subscriptionType"].as_str() {
                emit.send(AgentEvent::Quota(format!("{plan} plan")));
            }
        }
        "rate_limit_event" => {
            let w = &v["rate_limit_info"]["unifiedWindows"];
            let mut out = Vec::new();
            for (key, label) in [("five_hour", "5h"), ("seven_day", "7d")] {
                if let Some(u) = w[key]["utilization"].as_f64() {
                    out.push(Window { label: label.into(), used: u.clamp(0.0, 1.0), resets: w[key]["resetsAt"].as_i64() });
                }
            }
            if !out.is_empty() {
                emit.send(AgentEvent::Limits(out));
            }
        }
        "stream_event" => {
            let e = &v["event"];
            if e["type"] == "content_block_start" && e["content_block"]["type"] == "text" {
                emit.send(AgentEvent::Break);
            }
            if e["type"] == "content_block_delta" {
                let d = &e["delta"];
                match d["type"].as_str() {
                    Some("text_delta") => emit.send(AgentEvent::TextDelta(d["text"].as_str()?.into())),
                    Some("thinking_delta") => {
                        let t = d["thinking"].as_str().unwrap_or("");
                        if !t.is_empty() {
                            emit.send(AgentEvent::ThinkingDelta(t.into()));
                        }
                    }
                    _ => {}
                }
            }
        }
        "assistant" => {
            // Text already arrived as deltas; only tool calls matter here.
            for b in v["message"]["content"].as_array()? {
                if b["type"] == "tool_use" {
                    let input = &b["input"];
                    // A background command's own text, for its row in the process list.
                    if input["run_in_background"] == true {
                        if let Some(c) = input["command"].as_str() {
                            tasks.insert(format!("cmd:{}", b["id"].as_str().unwrap_or("")), one_line(c, 200));
                        }
                    }
                    // A subagent's lane starts from the parent's own call, which always comes
                    // before any of the subagent's lines; task_started only fills in its task id.
                    if matches!(b["name"].as_str(), Some("Task" | "Agent")) && input["prompt"].is_string() {
                        emit.send(AgentEvent::LaneStart {
                            key: b["id"].as_str().unwrap_or("").into(),
                            title: input["description"].as_str().unwrap_or("subagent").into(),
                            agent: input["subagent_type"].as_str().unwrap_or("agent").into(),
                            prompt: input["prompt"].as_str().unwrap_or("").into(),
                        });
                    }
                    if b["name"] == "TodoWrite" {
                        let steps = input["todos"].as_array().into_iter().flatten().map(|t| {
                            let st = match t["status"].as_str() { Some("completed") => 2, Some("in_progress") => 1, _ => 0 };
                            (t["content"].as_str().unwrap_or("").to_string(), st)
                        }).collect();
                        emit.send(AgentEvent::Plan(steps));
                    }
                    emit.send(AgentEvent::ToolStart {
                        id: b["id"].as_str().unwrap_or("").into(),
                        title: b["name"].as_str().unwrap_or("tool").to_lowercase(),
                        detail: preview(&b["input"]),
                    });
                }
            }
        }
        "user" => {
            for b in v["message"]["content"].as_array()? {
                if b["type"] == "tool_result" {
                    let text = result_text(&b["content"]);
                    emit.send(AgentEvent::ToolEnd {
                        id: b["tool_use_id"].as_str().unwrap_or("").into(),
                        ok: !b["is_error"].as_bool().unwrap_or(false),
                        output: tail_lines(&text, 8),
                    });
                }
            }
        }
        "result" => {
            if v["is_error"].as_bool().unwrap_or(false) && v["subtype"] != "success" {
                emit.send(AgentEvent::Error(one_line(v["result"].as_str().unwrap_or("turn failed"), 300)));
            }
            let secs = v["duration_ms"].as_f64().unwrap_or(0.0) / 1000.0;
            let out = v["usage"]["output_tokens"].as_u64().unwrap_or(0);
            if let Some(total) = v["total_cost_usd"].as_f64() {
                let d = if total >= *cost_seen { total - *cost_seen } else { total };
                *cost_seen = total;
                emit.send(AgentEvent::Spend { cost: d, tokens: None });
            }
            emit.send(AgentEvent::TurnDone { usage: Some(format!("{out} tok out · {secs:.1}s")) });
        }
        "control_request" => {
            let r = &v["request"];
            if r["subtype"] != "can_use_tool" {
                return None;
            }
            let tool = r["tool_name"].as_str().unwrap_or("tool").to_string();
            let token = json!({"id": v["request_id"], "input": r["input"], "tool": tool});
            if always.contains(&tool) {
                return Some(json!({"type":"control_response","response":{"subtype":"success",
                    "request_id":v["request_id"],"response":{"behavior":"allow","updatedInput":r["input"]}}}));
            }
            emit.send(AgentEvent::Approval(ApprovalReq {
                token,
                title: format!("claude wants to use {}", r["display_name"].as_str().unwrap_or(&tool)),
                detail: approval_detail(&r["input"]),
                choices: vec![
                    Choice { key: 'y', label: "allow once".into(), value: json!("allow") },
                    Choice { key: 'a', label: format!("always allow {tool} here"), value: json!("always") },
                    Choice { key: 'n', label: "deny".into(), value: json!("deny") },
                ],
                // A question or a plan to approve wants the user's answer, not a permission.
                allow: (!matches!(tool.as_str(), "AskUserQuestion" | "ExitPlanMode")).then(|| json!("allow")),
            }));
        }
        _ => {}
    }
    None
}

/// One line from inside a subagent: whole messages (subagents don't stream).
fn sub_line(v: &Value, lane: &str, emit: &Emitter) {
    let to_lane = |ev| emit.send(AgentEvent::Lane { key: lane.into(), ev: Box::new(ev) });
    let Some(content) = v["message"]["content"].as_array() else { return };
    match v["type"].as_str() {
        Some("assistant") => {
            for b in content {
                match b["type"].as_str() {
                    Some("text") => {
                        let t = b["text"].as_str().unwrap_or("");
                        if !t.trim().is_empty() {
                            to_lane(AgentEvent::Break);
                            to_lane(AgentEvent::TextDelta(t.into()));
                        }
                    }
                    Some("tool_use") => to_lane(AgentEvent::ToolStart {
                        id: b["id"].as_str().unwrap_or("").into(),
                        title: b["name"].as_str().unwrap_or("tool").to_lowercase(),
                        detail: preview(&b["input"]),
                    }),
                    _ => {}
                }
            }
        }
        Some("user") => {
            for b in content.iter().filter(|b| b["type"] == "tool_result") {
                to_lane(AgentEvent::ToolEnd {
                    id: b["tool_use_id"].as_str().unwrap_or("").into(),
                    ok: !b["is_error"].as_bool().unwrap_or(false),
                    output: tail_lines(&result_text(&b["content"]), 8),
                });
            }
        }
        _ => {}
    }
}

fn result_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

fn approval_detail(input: &Value) -> String {
    if let Some(c) = input["command"].as_str() {
        return c.to_string();
    }
    if let Some(p) = input["file_path"].as_str() {
        let mut s = p.to_string();
        if let Some(body) = input["content"].as_str().or(input["new_string"].as_str()) {
            s.push('\n');
            s.push_str(&tail_lines(body, 12));
        }
        return s;
    }
    serde_json::to_string_pretty(input).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_message_embeds_clipboard_image_with_the_prompt() {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Clipboard image 1.png");
        image::RgbImage::from_pixel(2, 2, image::Rgb([4, 5, 6])).save(&path).unwrap();
        let images = vec![path.to_str().unwrap().to_string(), "/tmp/notes.pdf".into()];
        let message = user_message("Look at this", &images).unwrap();
        let parts = message["message"]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "image");
        assert_eq!(parts[0]["source"]["media_type"], "image/png");
        let data = base64::engine::general_purpose::STANDARD.decode(parts[0]["source"]["data"].as_str().unwrap()).unwrap();
        assert_eq!(data, std::fs::read(path).unwrap());
        assert_eq!(parts[1], json!({"type":"text","text":"Look at this"}));
        assert!(user_message("Look at this", &["/no/such/image.png".into()]).is_err());
        assert_eq!(user_message("Only text", &[]).unwrap()["message"]["content"], "Only text");
    }

    fn run(lines: &[&str]) -> Vec<AgentEvent> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter { id: 1, out: tx };
        let (mut cost, mut tasks) = (0.0, HashMap::new());
        for l in lines {
            handle(&serde_json::from_str(l).unwrap(), &emit, &HashSet::new(), &mut cost, &mut tasks);
        }
        let mut out = Vec::new();
        while let Ok(crate::event::Msg::Agent(_, ev)) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    #[test]
    fn subagent_lines_go_to_their_lane() {
        let evs = run(&[
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_A","name":"Agent","input":{"description":"look"}}]}}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"toolu_A","description":"look around","subagent_type":"Explore","prompt":"find x"}"#,
            r#"{"type":"assistant","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"text","text":"checking"},{"type":"tool_use","id":"toolu_B","name":"Grep","input":{"pattern":"x"}}]}}"#,
            r#"{"type":"user","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_B","content":"hit"}]}}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"toolu_A","status":"completed","summary":"found x","usage":{"total_tokens":10,"tool_uses":1,"duration_ms":2000}}"#,
            r#"{"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"toolu_A","content":"x is here"}]}}"#,
        ]);
        // Room sees only its own Agent call start and end.
        let room: Vec<_> = evs.iter().filter(|e| matches!(e, AgentEvent::ToolStart { .. } | AgentEvent::ToolEnd { .. })).collect();
        assert_eq!(room.len(), 2);
        assert!(matches!(room[0], AgentEvent::ToolStart { id, .. } if id == "toolu_A"));
        assert!(matches!(room[1], AgentEvent::ToolEnd { id, .. } if id == "toolu_A"));
        let lane: Vec<_> = evs.iter().filter_map(|e| match e { AgentEvent::Lane { key, ev } if !matches!(**ev, AgentEvent::Break) => Some((key.as_str(), ev.as_ref())), _ => None }).collect();
        assert_eq!(lane.len(), 3);
        assert!(lane.iter().all(|(k, _)| *k == "toolu_A"));
        assert!(matches!(lane[1].1, AgentEvent::ToolStart { id, .. } if id == "toolu_B"));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::LaneStart { key, agent, .. } if key == "toolu_A" && agent == "Explore")));
        assert!(evs.iter().any(|e| matches!(e, AgentEvent::LaneDone { ok: true, summary, .. } if summary.starts_with("finished · 1 tool"))));
    }

    #[test]
    fn subagent_lines_before_task_started_still_reach_the_lane() {
        let evs = run(&[
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_A","name":"Agent","input":{"description":"look","subagent_type":"Explore","prompt":"find x"}}]}}"#,
            r#"{"type":"assistant","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"text","text":"early"}]}}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"toolu_A","description":"look","subagent_type":"Explore","prompt":"find x"}"#,
        ]);
        let start = evs.iter().position(|e| matches!(e, AgentEvent::LaneStart { key, .. } if key == "toolu_A")).unwrap();
        let early = evs.iter().position(|e| matches!(e, AgentEvent::Lane { key, .. } if key == "toolu_A")).unwrap();
        assert!(start < early, "lane must exist before its first line");
    }

    #[test]
    fn subagent_with_background_command_stays_open_until_it_ends() {
        let evs = run(&[
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_A","name":"Agent","input":{"description":"s","subagent_type":"general-purpose","prompt":"sleep"}}]}}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"toolu_A","subagent_type":"general-purpose","task_type":"local_agent","description":"s","prompt":"sleep"}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"toolu_B","task_type":"local_bash","parent_task_id":"a1","description":"sleep 25"}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_A","status":"completed","summary":"waiting"}"#,
        ]);
        assert!(!evs.iter().any(|e| matches!(e, AgentEvent::LaneDone { .. })), "lane closed while its command runs");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter { id: 1, out: tx };
        let (mut cost, mut tasks) = (0.0, HashMap::new());
        for l in [
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_A","name":"Agent","input":{"description":"s","prompt":"sleep"}}]}}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"a1","tool_use_id":"toolu_A","task_type":"local_agent"}"#,
            r#"{"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"toolu_B","task_type":"local_bash","parent_task_id":"a1"}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"a1","tool_use_id":"toolu_A","status":"completed"}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"b1","status":"completed"}"#,
        ] {
            handle(&serde_json::from_str(l).unwrap(), &emit, &HashSet::new(), &mut cost, &mut tasks);
        }
        let mut done = 0;
        while let Ok(crate::event::Msg::Agent(_, ev)) = rx.try_recv() {
            if matches!(ev, AgentEvent::LaneDone { ref key, ok: true, .. } if key == "toolu_A") { done += 1; }
        }
        assert_eq!(done, 1, "lane closes once the command ends");
    }

    #[test]
    fn a_new_text_block_breaks_the_paragraph() {
        let evs = run(&[
            r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"text"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Not yet."}}}"#,
        ]);
        assert!(matches!(evs[0], AgentEvent::Break));
    }

}
