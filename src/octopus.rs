//! Opt-in room mode. Goals, triggers and workers are kernel records. The board is
//! the copy the next turn sees. A trigger fires on its time or on the next message.
//! A worker is a policy the kernel enforces. A goal is marked only after its check passes.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const CAP: usize = 12;
const TEXT: usize = 240;
const NOTES: usize = 2000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub on: bool,
    #[serde(default)]
    pub goals: Vec<Rec>,
    #[serde(default)]
    pub triggers: Vec<Rec>,
    #[serde(default)]
    pub workers: Vec<Rec>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rec {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub done: bool,
}

impl State {
    /// Nothing stored and the mode is off, so the column can stay empty.
    pub fn is_blank(&self) -> bool {
        !self.on && self.goals.is_empty() && self.triggers.is_empty() && self.workers.is_empty() && self.notes.trim().is_empty()
    }
}

/// Standing instructions plus the board this process started with.
pub fn prompt(s: &State) -> String {
    format!(
        "# Octopus mode\n\
This room is on kiln's kernel. The files under the kernel home decide what the next turn can do. The board below is a copy of those files. Change them with the `octopus` tool. Do not keep a plan that exists only in the chat.\n\
- goal: an outcome. detail can be `check: <command>` and a narrower tool list (`check: cargo test; read, grep`). You cannot mark a goal done. `done` runs the check; a mark is written only if it exits 0. A goal with no check stays open until the person runs /octopus done. `focus` makes that goal the execution environment for later calls, and it can only narrow the grant.\n\
- trigger: a time (`10m`, `15:30`, `tomorrow 9:00`, `every 10m`) or `on message` (also `when they return`). The kernel fires it. A due trigger starts a turn on its own. An on-message trigger is admitted into the next thing the person sends. detail is what to do. A sentence that is not a time is refused.\n\
- worker: a role plus a policy. detail is the tools that worker may call, a subset of this room's grant, for example `read, grep`. If this room has any worker, agent_start must pass `worker` as that id. The worker's later tool calls are refused outside its policy.\n\
- note: a fact the next turn must already know.\n\
The grant is this room's tools, then the room policy, then the focused goal, then the worker bound to the caller. Each one only narrows. A call outside it is DeliveryRefused and does not run. A mark is written only after the artifact is on disk and hashes, and the run was parked on that call. You cannot emit a mark.\n\
The board below was current when this process started. After you change it, the reply from `octopus` is the board, and the next message starts from the saved one.\n\n{}",
        render(s)
    )
}

/// The board, one record per line.
pub fn render(s: &State) -> String {
    let mut out = String::new();
    section(&mut out, "goals", &s.goals);
    section(&mut out, "triggers", &s.triggers);
    section(&mut out, "workers", &s.workers);
    out.push_str("notes\n");
    let notes = s.notes.trim();
    if notes.is_empty() {
        out.push_str("(none)\n");
    } else {
        out.push_str(notes);
        out.push('\n');
    }
    out
}

fn section(out: &mut String, title: &str, items: &[Rec]) {
    out.push_str(title);
    out.push('\n');
    if items.is_empty() {
        out.push_str("(none)\n");
        return;
    }
    for r in items {
        let mark = if r.done { " [done]" } else { "" };
        if r.detail.is_empty() {
            out.push_str(&format!("- {}{} {}\n", r.id, mark, r.text));
        } else {
            out.push_str(&format!("- {}{} {} \u{00b7} {}\n", r.id, mark, r.text, r.detail));
        }
    }
}

/// Apply one `octopus` tool call. `show` leaves the board alone.
pub fn apply(s: &mut State, args: &Value) -> Result<String, String> {
    let action = args["action"].as_str().unwrap_or("show").trim().to_ascii_lowercase();
    match action.as_str() {
        "" | "show" => Ok(render(s)),
        "note" => {
            s.notes = clip(args["text"].as_str().unwrap_or(""), NOTES);
            Ok(render(s))
        }
        "add" => add(s, args),
        "done" => done(s, args),
        "drop" => drop_rec(s, args),
        other => Err(format!("unknown octopus action {other}; use show, add, done, drop, or note")),
    }
}

pub fn preview(args: &Value) -> String {
    let action = args["action"].as_str().unwrap_or("show").trim();
    let kind = args["kind"].as_str().unwrap_or("").trim();
    let id = args["id"].as_str().unwrap_or("").trim();
    let text = clip(args["text"].as_str().unwrap_or(""), 160);
    match action {
        "add" => format!("add {kind}: {text}"),
        "done" => format!("close {id} after its verifier"),
        "drop" => format!("drop {id}"),
        "focus" => format!("focus {id}"),
        "note" => format!("note: {text}"),
        _ => "show the board".into(),
    }
}

pub fn schema() -> Value {
    json!({
        "name": "octopus",
        "description": "Edit this room's kernel records, or narrow the grant. show reads the board and the ledger. add needs kind (goal, trigger, worker) and text. A trigger needs a time (10m, 15:30, every 10m) or on message, and detail is what the kernel does when it fires. A worker's detail is the tool list it may call. done runs a goal's check and does not mark it unless the check exits 0. focus makes a goal the execution environment. drop removes one by id. note replaces the notes. ceiling lists the tools that stay in the grant; it cannot add tools. You cannot write a mark.",
        "inputSchema": {"type": "object", "properties": {
            "action": {"type": "string", "enum": ["show", "add", "done", "drop", "note", "focus", "ceiling"], "description": "show, add, done, drop, note, focus, or ceiling."},
            "kind": {"type": "string", "enum": ["goal", "trigger", "worker"], "description": "Which list, for add."},
            "id": {"type": "string", "description": "Record id from show, such as g1."},
            "text": {"type": "string", "description": "Goal: the outcome. Trigger: the time or on message. Worker: the role."},
            "detail": {"type": "string", "description": "Goal: check: <command>, and optional tools. Trigger: what to do when it fires. Worker: tools it may call, such as read, grep."}
        }, "required": ["action"]}
    })
}

/// Put a kernel record on the board. The id comes from the kernel, not from here.
pub fn push(s: &mut State, kind: &str, id: &str, text: &str, detail: &str) -> Result<(), String> {
    let (_, items) = bucket(s, kind)?;
    if items.len() >= CAP {
        return Err(format!("the {kind} list is full ({CAP})"));
    }
    items.push(Rec { id: id.into(), text: clip(text, TEXT), detail: clip(detail, TEXT), done: false });
    Ok(())
}

pub fn set_done(s: &mut State, id: &str, done: bool) -> Result<(), String> {
    let g = s.goals.iter_mut().find(|r| r.id == id).ok_or_else(|| format!("no goal {id}"))?;
    g.done = done;
    Ok(())
}

pub fn set_trigger_done(s: &mut State, id: &str, done: bool) {
    if let Some(t) = s.triggers.iter_mut().find(|r| r.id == id) {
        t.done = done;
    }
}

pub fn drop_id(s: &mut State, id: &str) -> bool {
    let n = s.goals.len() + s.triggers.len() + s.workers.len();
    s.goals.retain(|r| r.id != id);
    s.triggers.retain(|r| r.id != id);
    s.workers.retain(|r| r.id != id);
    s.goals.len() + s.triggers.len() + s.workers.len() != n
}

fn add(s: &mut State, args: &Value) -> Result<String, String> {
    let kind = kind_of(args)?;
    let text = clip(args["text"].as_str().unwrap_or(""), TEXT);
    if text.is_empty() {
        return Err("text is required".into());
    }
    let detail = clip(args["detail"].as_str().unwrap_or(""), TEXT);
    let id = {
        let (prefix, items) = bucket(s, kind)?;
        if items.len() >= CAP {
            return Err(format!("this room already has {CAP} {kind}s; drop one first"));
        }
        let id = next_id(prefix, items);
        items.push(Rec { id: id.clone(), text, detail, done: false });
        id
    };
    Ok(format!("added {id}\n{}", render(s)))
}

fn done(s: &mut State, args: &Value) -> Result<String, String> {
    let id = need_id(args)?;
    if !id.starts_with('g') {
        return Err("only a goal can be marked done".into());
    }
    let word = {
        let g = s.goals.iter_mut().find(|r| r.id == id).ok_or_else(|| format!("no goal {id}"))?;
        g.done = !g.done;
        if g.done { "done" } else { "open" }
    };
    Ok(format!("{id} {word}\n{}", render(s)))
}

fn drop_rec(s: &mut State, args: &Value) -> Result<String, String> {
    let id = need_id(args)?;
    let removed = {
        let items = match id.chars().next() {
            Some('g') => &mut s.goals,
            Some('t') => &mut s.triggers,
            Some('w') => &mut s.workers,
            _ => return Err(format!("no record {id}")),
        };
        let n = items.len();
        items.retain(|r| r.id != id);
        items.len() != n
    };
    if !removed {
        return Err(format!("no record {id}"));
    }
    Ok(format!("dropped {id}\n{}", render(s)))
}

fn kind_of(args: &Value) -> Result<&'static str, String> {
    match args["kind"].as_str().unwrap_or("").trim() {
        "goal" | "goals" => Ok("goal"),
        "trigger" | "triggers" => Ok("trigger"),
        "worker" | "workers" => Ok("worker"),
        _ => Err("kind must be goal, trigger, or worker".into()),
    }
}

fn bucket<'a>(s: &'a mut State, kind: &str) -> Result<(char, &'a mut Vec<Rec>), String> {
    match kind {
        "goal" => Ok(('g', &mut s.goals)),
        "trigger" => Ok(('t', &mut s.triggers)),
        "worker" => Ok(('w', &mut s.workers)),
        _ => Err("kind must be goal, trigger, or worker".into()),
    }
}

fn need_id(args: &Value) -> Result<String, String> {
    let id = args["id"].as_str().unwrap_or("").trim().to_string();
    if id.is_empty() {
        Err("id is required".into())
    } else {
        Ok(id)
    }
}

fn next_id(prefix: char, items: &[Rec]) -> String {
    let n = items.iter().filter_map(|r| r.id.strip_prefix(prefix)?.parse::<u32>().ok()).max().unwrap_or(0) + 1;
    format!("{prefix}{n}")
}

fn clip(s: &str, n: usize) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = t.chars().count();
    let mut out: String = t.chars().take(n).collect();
    if count > n {
        out.push('\u{2026}');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_adds_marks_and_survives_a_roundtrip() {
        let mut s = State { on: true, ..State::default() };
        let added = apply(&mut s, &json!({"action": "add", "kind": "goal", "text": "ship the diff"})).unwrap();
        assert!(added.contains("added g1"));
        apply(&mut s, &json!({"action": "add", "kind": "trigger", "text": "when they return", "detail": "check the inbox"})).unwrap();
        apply(&mut s, &json!({"action": "add", "kind": "worker", "text": "reviewer", "detail": "read only"})).unwrap();
        apply(&mut s, &json!({"action": "note", "text": "cargo test is the check"})).unwrap();
        let done = apply(&mut s, &json!({"action": "done", "id": "g1"})).unwrap();
        assert!(done.contains("g1 done"));
        assert!(s.goals[0].done);
        let again = apply(&mut s, &json!({"action": "done", "id": "g1"})).unwrap();
        assert!(again.contains("g1 open"));
        assert!(apply(&mut s, &json!({"action": "done", "id": "t1"})).is_err());
        assert!(apply(&mut s, &json!({"action": "add", "kind": "nope", "text": "x"})).is_err());
        let shown = apply(&mut s, &json!({"action": "show"})).unwrap();
        assert!(shown.contains("when they return"));
        assert!(shown.contains("cargo test is the check"));
        let back: State = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        apply(&mut s, &json!({"action": "drop", "id": "t1"})).unwrap();
        assert!(s.triggers.is_empty());
        let p = prompt(&s);
        assert!(p.contains("Octopus mode"));
        assert!(p.contains("fires"));
        assert!(!p.contains("not a running watcher"));
        assert!(p.contains("does not run"));
        assert!(p.contains("g1"));
    }
}
