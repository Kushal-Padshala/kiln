//! kiln's kernel for a room that opted into octopus mode.
//!
//! A tool call arrives as a name plus a payload. The grant is the catalog,
//! then the room policy, then the focused goal, then the worker bound to the
//! caller. Each step only narrows. The payload is stored and hashed; the
//! decision uses the tool name, not the payload. A refused call is a ledger
//! row and does not run. A mark is appended only after the artifact is on
//! disk and rehashes, and the run was parked on that call. A goal mark also
//! waits until its check command exits 0. The model has no call that writes
//! a mark by itself.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

const RESULT_CAP: usize = 65_536;

#[derive(Clone, Debug)]
pub struct Admission {
    pub seq: u64,
    pub hash: String,
    pub home: PathBuf,
    pub admitted: bool,
    pub reason: String,
}

/// Tools a room can be granted. `python` is included only when that mode is on.
pub fn catalog(python: bool) -> Vec<&'static str> {
    let mut c = Vec::new();
    c.extend(crate::tools::NAMES);
    c.extend(crate::todo::TOOLS);
    c.extend(crate::todo::AGENT_TOOLS);
    c.extend(crate::todo::EVOLVE_TOOLS);
    c.extend(crate::todo::OCTOPUS_TOOLS);
    c.extend(crate::todo::DOC_SOCK_TOOLS);
    c.extend(crate::doc::TOOLS);
    c.extend(crate::integrations::NAMES);
    if python {
        c.extend(crate::todo::PY_TOOLS);
    }
    c.sort_unstable();
    c.dedup();
    c
}

/// Admit one call. `caller` is the thread id; a binding file for it intersects
/// that worker's policy. `admitted` is false when the tool is outside the grant;
/// the ledger already holds the refusal, and the tool must not run.
pub fn admit(home: &Path, caller: u64, tool: &str, payload: &[u8], catalog: &[&str]) -> Result<Admission, String> {
    let _guard = lock();
    layout(home)?;
    let worker = binding(home, caller)?;
    if let Some(w) = &worker {
        if worker_tools(home, w).is_err() {
            let hash = write_blob(&home.join("artifacts"), payload)?;
            deliver(home, "tool_door", "in", &hash, tool)?;
            let reason = format!("DeliveryRefused: worker {w} has no policy");
            let seq = append(home, "refuse", tool, &hash, Some(reason.clone()), None)?;
            return Ok(Admission { seq, hash, home: home.to_path_buf(), admitted: false, reason });
        }
    }
    let mut grant = formed(home, catalog, worker.as_deref())?;
    let mut ee = focused_id(home).unwrap_or_default();
    let mut blocked = String::new();
    if let Some(id) = payload_goal(payload) {
        match read_goal(home, &id) {
            Ok(goal) if goal.open => {
                if !goal.tools.is_empty() {
                    grant.retain(|t| goal.tools.iter().any(|g| g == t));
                }
                ee = id;
            }
            Ok(_) => blocked = format!("DeliveryRefused: goal {id} is closed"),
            Err(_) => blocked = format!("DeliveryRefused: no goal {id}"),
        }
    }
    let hash = write_blob(&home.join("artifacts"), payload)?;
    deliver(home, "tool_door", "in", &hash, tool)?;
    let admitted = blocked.is_empty() && grant.iter().any(|t| t == tool);
    let reason = if !blocked.is_empty() {
        blocked
    } else if admitted {
        String::new()
    } else {
        format!("DeliveryRefused: {tool} is outside this room's grant")
    };
    let seq = append(home, if admitted { "admit" } else { "refuse" }, tool, &hash, if reason.is_empty() { None } else { Some(reason.clone()) }, None)?;
    if admitted {
        write_run(home, &Run { seq, caller, tool: tool.to_string(), hash: hash.clone(), status: "parked".into(), worker: worker.clone(), ee })?;
    }
    Ok(Admission { seq, hash, home: home.to_path_buf(), admitted, reason })
}

/// Record the outcome. A mark is written only when the call returned cleanly,
/// the call artifact and the result artifact both rehash, and this seq is still
/// the parked checkpoint for that tool and hash.
pub fn settle(home: &Path, seq: u64, tool: &str, call_hash: &str, ok: bool, output: &str) -> Result<(), String> {
    let _guard = lock();
    let bytes = output.as_bytes();
    let cut = bytes.len() > RESULT_CAP;
    let stored = if cut { &bytes[..RESULT_CAP] } else { bytes };
    let hash = write_blob(&home.join("artifacts"), stored)?;
    deliver(home, "tool_door", "out", &hash, tool)?;
    let note = if cut { format!("call {call_hash} seq {seq} cut") } else { format!("call {call_hash} seq {seq}") };
    if !ok {
        append(home, "result", tool, &hash, Some(note), Some(false))?;
        close_run(home, seq, "failed");
        return Ok(());
    }
    if let Err(e) = verify_checkpoint(home, seq, tool, call_hash, &hash) {
        append(home, "result", tool, &hash, Some(format!("verifier: {e}")), Some(false))?;
        close_run(home, seq, "failed");
        return Err(format!("verifier: {e}"));
    }
    append(home, "result", tool, &hash, Some(note), Some(true))?;
    append(home, "mark", tool, &hash, Some(format!("verifier seq {seq}")), None)?;
    close_run(home, seq, "closed");
    Ok(())
}

/// Replace the ceiling with a subset of the current grant. Names outside it are refused.
pub fn narrow(home: &Path, catalog: &[&str], next: &[String]) -> Result<Vec<String>, String> {
    let _guard = lock();
    if next.is_empty() || next.iter().any(|n| n == "reset") {
        return Err("the grant only narrows; name the tools that stay".into());
    }
    let current = formed(home, catalog, None)?;
    let mut kept = Vec::new();
    for name in next {
        if !current.iter().any(|t| t == name) {
            return Err(format!("the grant only narrows; {name} is not in it"));
        }
        if !kept.iter().any(|t| t == name) {
            kept.push(name.clone());
        }
    }
    fs::create_dir_all(home).map_err(|e| format!("kernel home: {e}"))?;
    let body = serde_json::to_string_pretty(&json!({"tools": kept})).map_err(|e| e.to_string())?;
    fs::write(home.join("policy.json"), body).map_err(|e| format!("kernel policy: {e}"))?;
    Ok(kept)
}

/// The person's reset: the next admit uses the full catalog again. The model has no call for this.
pub fn reset(home: &Path) -> Result<(), String> {
    let _guard = lock();
    let path = home.join("policy.json");
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("kernel policy: {e}"))?;
    }
    Ok(())
}

/// One line for the room prompt. Reads the ceiling; does not create it.
pub fn grant_line(home: &Path) -> String {
    let tools = match read_policy(home) {
        Ok(Some(tools)) if !tools.is_empty() => tools.join(", "),
        _ => "every tool this room already has".into(),
    };
    let focus = fs::read_to_string(home.join("ees").join("active")).unwrap_or_default();
    let focus = focus.trim();
    let extra = if focus.is_empty() {
        String::new()
    } else {
        format!(" Focused goal {focus} narrows it further.")
    };
    format!(
        "Kernel grant: {tools}.{extra} It only narrows. A call outside it is DeliveryRefused and does not run. A mark is written only after the artifact hashes and the run was parked on that call; a goal mark also needs its check to pass. You cannot emit a mark."
    )
}

/// The last ledger rows, oldest of that tail first.
pub fn tail(home: &Path, n: usize) -> String {
    let path = home.join("ledger.jsonl");
    let Ok(text) = fs::read_to_string(path) else {
        return "ledger\n(none)\n".into();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return "ledger\n(none)\n".into();
    }
    let mut out = String::from("ledger\n");
    for line in lines.into_iter().rev().take(n).rev() {
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[derive(Serialize)]
struct Row<'a> {
    seq: u64,
    kind: &'a str,
    tool: &'a str,
    hash: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ok: Option<bool>,
}

fn formed(home: &Path, catalog: &[&str], worker: Option<&str>) -> Result<Vec<String>, String> {
    let mut grant: Vec<String> = match read_policy(home)? {
        Some(tools) => tools,
        None => catalog.iter().map(|s| (*s).to_string()).collect(),
    };
    grant.retain(|t| catalog.iter().any(|c| c == t));
    if let Some(id) = focused_id(home) {
        if let Ok(goal) = read_goal(home, &id) {
            if goal.open && !goal.tools.is_empty() {
                grant.retain(|t| goal.tools.iter().any(|g| g == t));
            }
        }
    }
    if let Some(w) = worker {
        let ceiling = worker_tools(home, w)?;
        grant.retain(|t| ceiling.iter().any(|c| c == t));
    }
    Ok(grant)
}

fn read_policy(home: &Path) -> Result<Option<Vec<String>>, String> {
    let path = home.join("policy.json");
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("kernel policy: {e}"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| "kernel policy is unreadable; the grant fails closed".to_string())?;
    let tools = v["tools"].as_array().ok_or_else(|| "kernel policy is unreadable; the grant fails closed".to_string())?;
    Ok(Some(tools.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()))
}

fn append(home: &Path, kind: &str, tool: &str, hash: &str, reason: Option<String>, ok: Option<bool>) -> Result<u64, String> {
    let path = home.join("ledger.jsonl");
    let seq = fs::read_to_string(&path).unwrap_or_default().lines().filter(|l| !l.is_empty()).count() as u64 + 1;
    let line = serde_json::to_string(&Row { seq, kind, tool, hash, reason, ok }).map_err(|e| e.to_string())?;
    let mut f = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| format!("kernel ledger: {e}"))?;
    writeln!(f, "{line}").map_err(|e| format!("kernel ledger: {e}"))?;
    Ok(seq)
}

fn write_blob(dir: &Path, bytes: &[u8]) -> Result<String, String> {
    fs::create_dir_all(dir).map_err(|e| format!("kernel artifact: {e}"))?;
    let hash = Sha256::digest(bytes);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(&hex);
    if !path.exists() {
        fs::write(&path, bytes).map_err(|e| format!("kernel artifact: {e}"))?;
    }
    Ok(hex)
}

#[derive(Clone, Debug)]
pub struct Installed {
    pub id: String,
    pub kind: String,
    pub text: String,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct Fired {
    pub id: String,
    pub action: String,
    pub repeating: bool,
}

#[derive(Serialize, Deserialize)]
struct GoalFile {
    id: String,
    text: String,
    #[serde(default)]
    check: Option<String>,
    #[serde(default)]
    tools: Vec<String>,
    open: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct TriggerFile {
    id: String,
    action: String,
    #[serde(default)]
    due: Option<i64>,
    #[serde(default)]
    every: Option<i64>,
    #[serde(default)]
    on_message: bool,
    fired: bool,
}

#[derive(Serialize, Deserialize, Clone)]
struct Run {
    seq: u64,
    caller: u64,
    tool: String,
    hash: String,
    status: String,
    #[serde(default)]
    worker: Option<String>,
    #[serde(default)]
    ee: String,
}

struct Sched {
    action: String,
    due: Option<i64>,
    every: Option<i64>,
    on_message: bool,
}

/// Create the interface folders, the record dirs, and the ledger home.
pub fn ensure(home: &Path) -> Result<(), String> {
    let _guard = lock();
    layout(home)
}

/// Install a goal, trigger, or worker. The files are the authority; the board is a copy.
pub fn add_record(home: &Path, kind: &str, text: &str, detail: &str, catalog: &[&str]) -> Result<Installed, String> {
    let _guard = lock();
    layout(home)?;
    let text = clip(text, 240);
    let detail_in = clip(detail, 240);
    if text.is_empty() {
        return Err("text is empty".into());
    }
    match kind {
        "goal" => {
            if list_len(&home.join("goals")) >= 12 {
                return Err("the goal list is full (12)".into());
            }
            let (check, tools) = parse_goal(&detail_in);
            let grant = formed(home, catalog, None)?;
            for t in &tools {
                if !grant.iter().any(|g| g == t) {
                    return Err(format!("the grant only narrows; {t} is not in it"));
                }
            }
            let id = next_id(&home.join("goals"), 'g');
            write_goal(home, &GoalFile { id: id.clone(), text: text.clone(), check, tools, open: true })?;
            Ok(Installed { id, kind: "goal".into(), text, detail: detail_in })
        }
        "trigger" => {
            if list_len(&home.join("triggers")) >= 12 {
                return Err("the trigger list is full (12)".into());
            }
            let spec = schedule(&text, &detail_in)?;
            let id = next_id(&home.join("triggers"), 't');
            let file = TriggerFile {
                id: id.clone(),
                action: spec.action.clone(),
                due: spec.due,
                every: spec.every,
                on_message: spec.on_message,
                fired: false,
            };
            write_json(&home.join("triggers").join(format!("{id}.json")), &file)?;
            Ok(Installed { id, kind: "trigger".into(), text, detail: spec.action })
        }
        "worker" => {
            if list_len(&home.join("workers")) >= 12 {
                return Err("the worker list is full (12)".into());
            }
            let tools: Vec<String> = detail_in.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
            if tools.is_empty() {
                return Err("a worker needs the tools it may call, for example read, grep".into());
            }
            let grant = formed(home, catalog, None)?;
            for t in &tools {
                if !grant.iter().any(|g| g == t) {
                    return Err(format!("the grant only narrows; {t} is not in it"));
                }
            }
            let id = next_id(&home.join("workers"), 'w');
            let dir = home.join("workers").join(&id);
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            write_json(&dir.join("descriptor.json"), &json!({"id": &id, "role": &text}))?;
            write_json(&dir.join("policy.json"), &json!({"tools": tools}))?;
            Ok(Installed { id, kind: "worker".into(), text, detail: detail_in })
        }
        _ => Err("kind is goal, trigger, or worker".into()),
    }
}

/// Close or reopen a goal. The model (`operator` false) cannot close a goal that has no
/// `check:` command, and a failing check leaves the goal open with no mark.
pub fn close_goal(home: &Path, id: &str, cwd: &Path, operator: bool) -> Result<String, String> {
    let goal = {
        let _guard = lock();
        read_goal(home, id)?
    };
    if !goal.open {
        if !operator {
            return Err(format!("{id} is already closed"));
        }
        let _guard = lock();
        let mut goal = read_goal(home, id)?;
        goal.open = true;
        write_goal(home, &goal)?;
        return Ok(format!("{id} open"));
    }
    let proof = if operator {
        "operator".to_string()
    } else {
        let cmd = goal.check.clone().filter(|c| !c.is_empty()).ok_or_else(|| {
            format!("{id} has no verifier. Add detail `check: <command>`, or the person closes it with /octopus done {id}")
        })?;
        run_check(cwd, &cmd)?
    };
    let _guard = lock();
    let mut goal = read_goal(home, id)?;
    if !goal.open {
        return Err(format!("{id} is already closed"));
    }
    let bytes = format!("goal {id}\n{proof}");
    let hash = write_blob(&home.join("artifacts"), bytes.as_bytes())?;
    verify_blob(home, &hash)?;
    deliver(home, "goal", "out", &hash, id)?;
    append(home, "admit", "goal", &hash, Some(id.to_string()), None)?;
    append(home, "mark", "goal", &hash, Some(format!("verifier {id}")), None)?;
    goal.open = false;
    write_goal(home, &goal)?;
    let active = home.join("ees").join("active");
    if fs::read_to_string(&active).unwrap_or_default().trim() == id {
        let _ = fs::remove_file(&active);
    }
    if operator {
        Ok(format!("{id} done"))
    } else {
        Ok(format!("{id} done\nverifier passed"))
    }
}

pub fn remove(home: &Path, id: &str) -> Result<(), String> {
    let _guard = lock();
    let goal = goal_path(home, id);
    let trig = home.join("triggers").join(format!("{id}.json"));
    let worker = home.join("workers").join(id);
    if goal.is_file() {
        fs::remove_file(&goal).map_err(|e| e.to_string())?;
        let active = home.join("ees").join("active");
        if fs::read_to_string(&active).unwrap_or_default().trim() == id {
            let _ = fs::remove_file(&active);
        }
        return Ok(());
    }
    if trig.is_file() {
        return fs::remove_file(&trig).map_err(|e| e.to_string());
    }
    if worker.is_dir() {
        fs::remove_dir_all(&worker).map_err(|e| e.to_string())?;
        if let Ok(rd) = fs::read_dir(home.join("bindings")) {
            for e in rd.flatten() {
                if fs::read_to_string(e.path()).unwrap_or_default().trim() == id {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        return Ok(());
    }
    Err(format!("no kernel record {id}"))
}

/// Make this open goal the execution environment. Its tool list only narrows.
pub fn focus(home: &Path, id: &str) -> Result<(), String> {
    let _guard = lock();
    let goal = read_goal(home, id)?;
    if !goal.open {
        return Err(format!("{id} is closed"));
    }
    layout(home)?;
    fs::write(home.join("ees").join("active"), id).map_err(|e| format!("kernel ee: {e}"))
}

pub fn unfocus(home: &Path) -> Result<(), String> {
    let _guard = lock();
    let path = home.join("ees").join("active");
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("kernel ee: {e}"))?;
    }
    Ok(())
}

/// Triggers whose time has arrived. Each one is marked fired (or rescheduled) and
/// gets a ledger mark only after its action artifact rehashes.
pub fn take_due(home: &Path, now: i64) -> Result<Vec<Fired>, String> {
    let _guard = lock();
    collect_triggers(home, now, false)
}

/// Triggers that wait for the next thing the person sends.
pub fn take_message(home: &Path) -> Result<Vec<Fired>, String> {
    let _guard = lock();
    collect_triggers(home, 0, true)
}

/// The next time a trigger should wake the room, or now if one is already due.
pub fn next_due(home: &Path, now: i64) -> Option<i64> {
    let _guard = lock();
    let mut best: Option<i64> = None;
    for path in trigger_paths(home) {
        let Ok(t) = read_json::<TriggerFile>(&path) else { continue };
        if t.fired || t.on_message {
            continue;
        }
        let Some(due) = t.due else { continue };
        let due = if due < now { now } else { due };
        best = Some(best.map_or(due, |b| b.min(due)));
    }
    best
}

/// When the room has any worker, a handoff has to name one.
pub fn check_handoff(home: &Path, worker: Option<&str>) -> Result<(), String> {
    let _guard = lock();
    let ids = worker_ids(home);
    if ids.is_empty() {
        return Ok(());
    }
    let Some(w) = worker.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(format!("this room has workers ({}); agent_start needs worker set to one of them", ids.join(", ")));
    };
    if !ids.iter().any(|id| id == w) {
        return Err(format!("unknown worker {w}; this room has {}", ids.join(", ")));
    }
    Ok(())
}

/// Bind a child thread to a worker. Later admits for that caller use its policy.
pub fn bind(home: &Path, caller: u64, worker: &str) -> Result<(), String> {
    let _guard = lock();
    layout(home)?;
    if !worker_ids(home).iter().any(|id| id == worker) {
        return Err(format!("unknown worker {worker}"));
    }
    fs::write(home.join("bindings").join(caller.to_string()), worker).map_err(|e| format!("kernel binding: {e}"))
}

/// Hash a delivered artifact and mark it. Used when a trigger fires or a worker replies.
pub fn mark_delivery(home: &Path, tool: &str, bytes: &[u8]) -> Result<(), String> {
    let _guard = lock();
    layout(home)?;
    mark_locked(home, tool, bytes, tool)
}

/// The interface folder receives the hash. The bytes stay in `artifacts/`.
fn deliver(home: &Path, interface: &str, direction: &str, hash: &str, label: &str) -> Result<(), String> {
    let dir = home.join("interfaces").join(interface).join(direction);
    fs::create_dir_all(&dir).map_err(|e| format!("kernel interface: {e}"))?;
    let path = dir.join(hash);
    if !path.exists() {
        fs::write(&path, label).map_err(|e| format!("kernel interface: {e}"))?;
    }
    Ok(())
}

fn layout(home: &Path) -> Result<(), String> {
    fs::create_dir_all(home).map_err(|e| format!("kernel home: {e}"))?;
    for name in ["artifacts", "goals", "triggers", "workers", "ees", "bindings", "runs", "interfaces"] {
        fs::create_dir_all(home.join(name)).map_err(|e| format!("kernel home: {e}"))?;
    }
    for (id, inn, out) in [
        ("chat", "operator.input", "reply"),
        ("tool_door", "tool.call", "tool.result"),
        ("trigger", "trigger.fire", "trigger.done"),
        ("goal", "goal.done", "goal.mark"),
    ] {
        let dir = home.join("interfaces").join(id);
        fs::create_dir_all(&dir).map_err(|e| format!("kernel interface: {e}"))?;
        let desc = dir.join("descriptor.json");
        if !desc.exists() {
            let body = serde_json::to_string(&json!({"id": id, "in": [inn], "out": [out]})).map_err(|e| e.to_string())?;
            fs::write(&desc, body).map_err(|e| format!("kernel interface: {e}"))?;
        }
    }
    Ok(())
}

fn collect_triggers(home: &Path, now: i64, messages: bool) -> Result<Vec<Fired>, String> {
    let mut out = Vec::new();
    for path in trigger_paths(home) {
        let mut t: TriggerFile = match read_json(&path) {
            Ok(t) => t,
            Err(_) => continue,
        };
        if t.fired {
            continue;
        }
        let hit = if messages {
            t.on_message
        } else {
            !t.on_message && t.due.is_some_and(|due| due <= now)
        };
        if !hit {
            continue;
        }
        let repeating = !messages && t.every.is_some_and(|e| e > 0);
        let reason = format!("trigger {}", t.id);
        mark_locked(home, "trigger", t.action.as_bytes(), &reason)?;
        if repeating {
            let every = t.every.unwrap_or(0);
            t.due = Some(now + every);
            t.fired = false;
        } else {
            t.fired = true;
        }
        write_json(&path, &t)?;
        out.push(Fired { id: t.id.clone(), action: t.action.clone(), repeating });
    }
    Ok(out)
}

fn mark_locked(home: &Path, tool: &str, bytes: &[u8], reason: &str) -> Result<(), String> {
    let hash = write_blob(&home.join("artifacts"), bytes)?;
    verify_blob(home, &hash)?;
    let interface = match tool {
        "trigger" => "trigger",
        "goal" => "goal",
        _ => "chat",
    };
    deliver(home, interface, "out", &hash, reason)?;
    append(home, "admit", tool, &hash, Some(reason.to_string()), None)?;
    append(home, "mark", tool, &hash, Some(format!("verifier {reason}")), None)?;
    Ok(())
}

fn schedule(text: &str, detail: &str) -> Result<Sched, String> {
    if phrase(text) && !looks_like_when(detail) {
        let action = detail.trim();
        if action.is_empty() || phrase(action) {
            return Err("a trigger needs what to do when it fires".into());
        }
        return Ok(Sched { action: action.to_string(), due: None, every: None, on_message: true });
    }
    if phrase(detail) && !looks_like_when(text) {
        let action = text.trim();
        if action.is_empty() || phrase(action) {
            return Err("a trigger needs what to do when it fires".into());
        }
        return Ok(Sched { action: action.to_string(), due: None, every: None, on_message: true });
    }
    let (when, action) = if looks_like_when(text) {
        (text.trim(), detail.trim())
    } else if looks_like_when(detail) {
        (detail.trim(), text.trim())
    } else {
        return Err("a trigger needs a time (10m, 15:30, tomorrow 9:00, every 10m) or on message".into());
    };
    if action.is_empty() {
        return Err("a trigger needs what to do when it fires".into());
    }
    let when_l = when.to_lowercase();
    let spec = if let Some(rest) = when_l.strip_prefix("every ") { rest.trim().to_string() } else { when.to_string() };
    let now = crate::todo::now();
    let due = crate::todo::parse_when(&spec, now, crate::usage::utc_offset()).ok_or_else(|| format!("could not read the time {spec:?}"))?;
    let every = if when_l.starts_with("every ") { (due - now > 0).then_some(due - now) } else { None };
    Ok(Sched { action: action.to_string(), due: Some(due), every, on_message: false })
}

fn phrase(s: &str) -> bool {
    matches!(s.trim().to_lowercase().as_str(), "on message" | "message" | "when they return" | "when i return" | "on return")
}

fn looks_like_when(s: &str) -> bool {
    let s = s.trim().to_lowercase();
    let s = s.strip_prefix("every ").unwrap_or(&s).trim();
    if s.is_empty() {
        return false;
    }
    crate::todo::parse_when(s, crate::todo::now(), crate::usage::utc_offset()).is_some()
}

fn parse_goal(detail: &str) -> (Option<String>, Vec<String>) {
    let mut check = None;
    let mut tools = Vec::new();
    if detail.trim().is_empty() {
        return (None, tools);
    }
    for part in detail.split(';') {
        let part = part.trim();
        if let Some(cmd) = part.strip_prefix("check:") {
            let cmd = cmd.trim();
            if !cmd.is_empty() {
                check = Some(cmd.to_string());
            }
        } else {
            for t in part.split(|c: char| c == ',' || c.is_whitespace()) {
                if !t.is_empty() {
                    tools.push(t.to_string());
                }
            }
        }
    }
    (check, tools)
}

fn run_check(cwd: &Path, cmd: &str) -> Result<String, String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("verifier could not run: {e}"))?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() > Duration::from_secs(30) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("verifier timed out after 30s".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("verifier: {e}")),
        }
    };
    use std::io::Read;
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    let mut err = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut err);
    }
    let mut tail = if err.trim().is_empty() { out } else { format!("{out}{err}") };
    if tail.chars().count() > 2000 {
        tail = tail.chars().take(2000).collect();
    }
    if status.success() {
        Ok(tail)
    } else if tail.trim().is_empty() {
        Err(format!("verifier exited {}", status.code().unwrap_or(1)))
    } else {
        Err(tail)
    }
}

fn payload_goal(payload: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let id = v.get("goal")?.as_str()?.trim();
    if id.is_empty() { None } else { Some(id.to_string()) }
}

fn binding(home: &Path, caller: u64) -> Result<Option<String>, String> {
    if caller == 0 {
        return Ok(None);
    }
    let path = home.join("bindings").join(caller.to_string());
    if !path.exists() {
        return Ok(None);
    }
    let id = fs::read_to_string(&path).map_err(|e| format!("kernel binding: {e}"))?;
    let id = id.trim();
    if id.is_empty() { Ok(None) } else { Ok(Some(id.to_string())) }
}

fn worker_tools(home: &Path, id: &str) -> Result<Vec<String>, String> {
    let path = home.join("workers").join(id).join("policy.json");
    let text = fs::read_to_string(&path).map_err(|_| format!("worker {id} has no policy"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| format!("worker {id} policy is unreadable"))?;
    let tools = v["tools"].as_array().ok_or_else(|| format!("worker {id} policy is unreadable"))?;
    Ok(tools.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
}

fn worker_ids(home: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(home.join("workers")) else { return Vec::new() };
    let mut ids = Vec::new();
    for e in rd.flatten() {
        if e.path().join("policy.json").is_file() {
            ids.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    ids.sort();
    ids
}

fn focused_id(home: &Path) -> Option<String> {
    let id = fs::read_to_string(home.join("ees").join("active")).ok()?;
    let id = id.trim();
    if id.is_empty() { None } else { Some(id.to_string()) }
}

fn goal_path(home: &Path, id: &str) -> PathBuf {
    home.join("goals").join(format!("{id}.json"))
}

fn read_goal(home: &Path, id: &str) -> Result<GoalFile, String> {
    read_json(&goal_path(home, id)).map_err(|_| format!("no goal {id}"))
}

fn write_goal(home: &Path, goal: &GoalFile) -> Result<(), String> {
    write_json(&goal_path(home, &goal.id), goal)
}

fn trigger_paths(home: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(home.join("triggers")) else { return Vec::new() };
    let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
    paths.sort();
    paths
}

fn run_path(home: &Path, seq: u64) -> PathBuf {
    home.join("runs").join(format!("{seq}.json"))
}

fn write_run(home: &Path, run: &Run) -> Result<(), String> {
    write_json(&run_path(home, run.seq), run)
}

fn read_run(home: &Path, seq: u64) -> Option<Run> {
    let text = fs::read_to_string(run_path(home, seq)).ok()?;
    serde_json::from_str(&text).ok()
}

fn close_run(home: &Path, seq: u64, status: &str) {
    if let Some(mut run) = read_run(home, seq) {
        run.status = status.into();
        let _ = write_run(home, &run);
    }
}

fn verify_blob(home: &Path, hash: &str) -> Result<(), String> {
    if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("artifact hash is not a sha256".into());
    }
    let path = home.join("artifacts").join(hash);
    let bytes = fs::read(&path).map_err(|_| "artifact missing".to_string())?;
    let got: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if got != hash {
        return Err("artifact hash does not match the bytes".into());
    }
    Ok(())
}

fn verify_checkpoint(home: &Path, seq: u64, tool: &str, call_hash: &str, result_hash: &str) -> Result<(), String> {
    verify_blob(home, call_hash)?;
    verify_blob(home, result_hash)?;
    let run = read_run(home, seq).ok_or_else(|| "no parked run for this call".to_string())?;
    if run.status != "parked" || run.tool != tool || run.hash != call_hash {
        return Err("checkpoint does not match this call".into());
    }
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string(value).map_err(|e| e.to_string())?;
    fs::write(path, body).map_err(|e| e.to_string())
}

fn next_id(dir: &Path, prefix: char) -> String {
    let mut max = 0u32;
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let stem = name.trim_end_matches(".json");
            if let Some(rest) = stem.strip_prefix(prefix) {
                if let Ok(n) = rest.parse::<u32>() {
                    max = max.max(n);
                }
            }
        }
    }
    format!("{prefix}{}", max + 1)
}

fn list_len(dir: &Path) -> usize {
    fs::read_dir(dir).map(|rd| rd.flatten().count()).unwrap_or(0)
}

fn clip(s: &str, n: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    t.chars().take(n).collect()
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_narrows_refuses_and_marks_only_success() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let catalog = ["read", "grep", "bash"];
        let a = admit(home, 0, "read", br#"{"path":"a.rs"}"#, &catalog).unwrap();
        assert!(a.admitted);
        assert!(home.join("artifacts").join(&a.hash).is_file());
        assert!(home.join("runs").join(format!("{}.json", a.seq)).is_file());
        assert!(home.join("interfaces").join("chat").join("descriptor.json").is_file());
        assert!(home.join("interfaces").join("tool_door").join("descriptor.json").is_file());
        assert!(home.join("interfaces").join("tool_door").join("in").join(&a.hash).is_file());
        settle(home, a.seq, "read", &a.hash, true, "file text").unwrap();
        narrow(home, &catalog, &["read".into(), "grep".into()]).unwrap();
        assert!(narrow(home, &catalog, &["read".into(), "bash".into()]).unwrap_err().contains("only narrows"));
        let refused = admit(home, 0, "bash", b"{}", &catalog).unwrap();
        assert!(!refused.admitted);
        assert!(refused.reason.contains("DeliveryRefused"));
        let failed = admit(home, 0, "read", b"{}", &catalog).unwrap();
        settle(home, failed.seq, "read", &failed.hash, false, "missing").unwrap();
        let ledger = fs::read_to_string(home.join("ledger.jsonl")).unwrap();
        assert_eq!(ledger.lines().filter(|l| l.contains("\"kind\":\"mark\"")).count(), 1);
        assert!(ledger.contains("DeliveryRefused"));
        assert!(ledger.contains("\"kind\":\"result\""));
        reset(home).unwrap();
        assert!(admit(home, 0, "bash", b"{}", &catalog).unwrap().admitted);
        let shown = tail(home, 2);
        assert!(shown.starts_with("ledger\n"));
        assert_eq!(shown.lines().count(), 3);
    }

    #[test]
    fn triggers_fire_workers_narrow_and_goals_need_a_verifier() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let catalog = ["read", "grep", "bash", "octopus"];
        assert!(add_record(home, "trigger", "when the build is green", "look", &catalog).unwrap_err().contains("time"));
        let once = add_record(home, "trigger", "1s", "check the inbox", &catalog).unwrap();
        assert_eq!(once.id, "t1");
        assert!(home.join("interfaces").join("trigger").join("descriptor.json").is_file());
        assert!(home.join("interfaces").join("goal").join("descriptor.json").is_file());
        let now = crate::todo::now();
        assert!(take_due(home, now - 10).unwrap().is_empty());
        let fired = take_due(home, now + 5).unwrap();
        assert_eq!(fired.len(), 1);
        let trigger_out = fs::read_dir(home.join("interfaces").join("trigger").join("out")).unwrap();
        assert!(trigger_out.flatten().next().is_some());
        assert_eq!(fired[0].action, "check the inbox");
        assert!(!fired[0].repeating);
        assert!(take_due(home, now + 5).unwrap().is_empty());
        let file = fs::read_to_string(home.join("triggers").join("t1.json")).unwrap();
        assert!(file.contains("\"fired\":true"), "{file}");

        let again = add_record(home, "trigger", "every 10m", "ping", &catalog).unwrap();
        let due_now = crate::todo::now();
        let first = take_due(home, due_now + 600).unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].repeating);
        assert!(take_due(home, due_now + 600).unwrap().is_empty());
        let body = fs::read_to_string(home.join("triggers").join(format!("{}.json", again.id))).unwrap();
        assert!(body.contains("\"fired\":false"), "{body}");

        let msg = add_record(home, "trigger", "when they return", "check the inbox", &catalog).unwrap();
        assert!(take_due(home, due_now + 99999).unwrap().iter().all(|f| f.id != msg.id));
        let woke = take_message(home).unwrap();
        assert_eq!(woke.len(), 1);
        assert_eq!(woke[0].id, msg.id);
        assert!(take_message(home).unwrap().is_empty());

        assert!(add_record(home, "worker", "reviewer", "read only", &catalog).unwrap_err().contains("only narrows"));
        let worker = add_record(home, "worker", "reviewer", "read, grep", &catalog).unwrap();
        bind(home, 7, &worker.id).unwrap();
        let outside = admit(home, 7, "bash", b"{}", &catalog).unwrap();
        assert!(!outside.admitted, "{}", outside.reason);
        assert!(outside.reason.contains("DeliveryRefused"));
        assert!(admit(home, 7, "read", b"{}", &catalog).unwrap().admitted);
        assert!(admit(home, 1, "bash", b"{}", &catalog).unwrap().admitted);
        assert!(check_handoff(home, None).unwrap_err().contains("worker"));
        check_handoff(home, Some(&worker.id)).unwrap();

        narrow(home, &catalog, &["read".into(), "octopus".into()]).unwrap();
        assert!(add_record(home, "goal", "wider", "bash", &catalog).unwrap_err().contains("only narrows"));
        assert!(add_record(home, "worker", "wide", "bash", &catalog).unwrap_err().contains("only narrows"));
        reset(home).unwrap();

        let plain = add_record(home, "goal", "ship the diff", "", &catalog).unwrap();
        assert!(close_goal(home, &plain.id, dir.path(), false).unwrap_err().contains("no verifier"));
        let goal = fs::read_to_string(home.join("goals").join(format!("{}.json", plain.id))).unwrap();
        assert!(goal.contains("\"open\":true"), "{goal}");
        close_goal(home, &plain.id, dir.path(), true).unwrap();
        let goal = fs::read_to_string(home.join("goals").join(format!("{}.json", plain.id))).unwrap();
        assert!(goal.contains("\"open\":false"), "{goal}");

        let bad = add_record(home, "goal", "nope", "check: false", &catalog).unwrap();
        assert!(close_goal(home, &bad.id, dir.path(), false).is_err());
        let goal = fs::read_to_string(home.join("goals").join(format!("{}.json", bad.id))).unwrap();
        assert!(goal.contains("\"open\":true"), "{goal}");
        let before = fs::read_to_string(home.join("ledger.jsonl")).unwrap().lines().filter(|l| l.contains("\"tool\":\"goal\"") && l.contains("\"kind\":\"mark\"")).count();

        let good = add_record(home, "goal", "yes", "check: true", &catalog).unwrap();
        let done = close_goal(home, &good.id, dir.path(), false).unwrap();
        assert!(done.contains("verifier passed"), "{done}");
        let goal = fs::read_to_string(home.join("goals").join(format!("{}.json", good.id))).unwrap();
        assert!(goal.contains("\"open\":false"), "{goal}");
        let after = fs::read_to_string(home.join("ledger.jsonl")).unwrap().lines().filter(|l| l.contains("\"tool\":\"goal\"") && l.contains("\"kind\":\"mark\"")).count();
        assert!(after > before);

        let narrowed = add_record(home, "goal", "reads", "read", &catalog).unwrap();
        focus(home, &narrowed.id).unwrap();
        let refused = admit(home, 0, "bash", br#"{"goal":"g-no"}"#, &catalog).unwrap();
        assert!(!refused.admitted);
        let named = admit(home, 0, "bash", &serde_json::to_vec(&serde_json::json!({"goal": narrowed.id})).unwrap(), &catalog).unwrap();
        assert!(!named.admitted, "{}", named.reason);
        assert!(admit(home, 0, "read", b"{}", &catalog).unwrap().admitted);

        let parked = admit(home, 0, "read", b"{}", &catalog).unwrap();
        fs::remove_file(home.join("artifacts").join(&parked.hash)).unwrap();
        let err = settle(home, parked.seq, "read", &parked.hash, true, "gone").unwrap_err();
        assert!(err.contains("verifier"), "{err}");
        let ledger = fs::read_to_string(home.join("ledger.jsonl")).unwrap();
        let marked = ledger.lines().filter(|l| l.contains("\"kind\":\"mark\"") && l.contains(&format!("seq {}", parked.seq))).count();
        assert_eq!(marked, 0, "{ledger}");
    }
}
