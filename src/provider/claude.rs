//! Claude Code over its headless stream-json protocol (the same wire the
//! Agent SDK uses). Tool approvals come back to us as `can_use_tool`
//! control requests because of `--permission-prompt-tool stdio`.

use std::collections::HashSet;

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{command, one_line, preview, tail_lines, Emitter, Proc, Spec};
use crate::event::{AgentEvent, ApprovalReq, Choice, Cmd, ModelInfo};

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
    }
    let mut p = Proc::start(command("claude", "claude", &args, &spec))?;
    p.send(&json!({"type":"control_request","request_id":"kiln-init","request":{"subtype":"initialize"}}))
        .await?;

    let mut seq = 0u64;
    let mut always: HashSet<String> = HashSet::new();
    // `total_cost_usd` is cumulative for this process; report the growth.
    let mut cost_seen = 0.0f64;

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Ok(()) };
                seq += 1;
                match cmd {
                    Cmd::Prompt { text, images } => {
                        let content = if images.is_empty() {
                            json!(text)
                        } else {
                            let mut parts: Vec<Value> = images.iter().filter_map(|p| super::image_b64(p))
                                .map(|(mime, data)| json!({"type":"image","source":{
                                    "type":"base64","media_type":mime,"data":data}}))
                                .collect();
                            parts.push(json!({"type":"text","text":text}));
                            Value::Array(parts)
                        };
                        p.send(&json!({"type":"user","message":{"role":"user","content":content}})).await?;
                    }
                    Cmd::Interrupt => {
                        p.send(&json!({"type":"control_request","request_id":format!("kiln-{seq}"),
                            "request":{"subtype":"interrupt"}})).await?;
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
                if let Some(reply) = handle(&v, &emit, &always, &mut cost_seen) {
                    p.send(&reply).await?;
                }
            }
        }
    }
}

/// Translate one stdout line. Returns a message to write back, if any.
fn handle(v: &Value, emit: &Emitter, always: &HashSet<String>, cost_seen: &mut f64) -> Option<Value> {
    match v["type"].as_str()? {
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
        "stream_event" => {
            let e = &v["event"];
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
                    let text = match &b["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(parts) => parts
                            .iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => String::new(),
                    };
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
            }));
        }
        _ => {}
    }
    None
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
