//! Native sessions the agents already keep on disk, opened as kiln rooms.
//!
//! A room opened from one resumes the agent's own session (`--resume` for
//! claude, `thread/resume` for codex), so the agent keeps its real context;
//! the log is only read to show the history.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::app::{Block, ToolState};
use crate::provider::Kind;

#[derive(Clone, Debug)]
pub struct Found {
    pub kind: Kind,
    pub id: String,
    pub cwd: PathBuf,
    pub title: String,
    /// Unix seconds of the last write.
    pub when: i64,
    pub path: PathBuf,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn mtime(p: &Path) -> i64 {
    p.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

fn under(cwd: &Path, root: &Path) -> bool {
    let c = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    c.starts_with(root)
}

/// Injected context, not something the user typed.
fn injected(s: &str) -> bool {
    let s = s.trim_start();
    s.is_empty() || s.starts_with('<') || s.starts_with("# AGENTS.md") || s.starts_with("Caveat:")
}

fn title_of(s: &str) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let mut t: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        t.push('…');
    }
    t
}

/// Sessions for this project (`root` canonical), newest first.
pub fn list(root: &Path) -> Vec<Found> {
    let mut out = claude_list(root);
    out.extend(codex_list(root));
    out.sort_by_key(|f| -f.when);
    out.truncate(60);
    out
}

fn claude_list(root: &Path) -> Vec<Found> {
    // Claude names each project folder after its cwd with every
    // non-alphanumeric character turned into '-'.
    let enc: String = root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(home().join(".claude/projects")) else { return out };
    for d in dirs.flatten() {
        let name = d.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&enc) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        for f in files.flatten() {
            let p = f.path();
            if p.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Ok(file) = std::fs::File::open(&p) else { continue };
            let (mut cwd, mut title) = (None, None);
            for l in BufReader::new(file).lines().take(200).map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                if cwd.is_none() {
                    cwd = v["cwd"].as_str().map(PathBuf::from);
                }
                if v["type"] == "user" && v["isMeta"] != true && v["isSidechain"] != true {
                    if let Some(s) = v["message"]["content"].as_str().filter(|s| !injected(s)) {
                        title = Some(title_of(s));
                        break;
                    }
                }
            }
            let (Some(cwd), Some(title)) = (cwd, title) else { continue };
            if !under(&cwd, root) {
                continue;
            }
            let id = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            out.push(Found { kind: Kind::Claude, id, cwd, title, when: mtime(&p), path: p });
        }
    }
    out
}

fn codex_list(root: &Path) -> Vec<Found> {
    let mut files = Vec::new();
    walk(&home().join(".codex/sessions"), &mut files);
    let mut out = Vec::new();
    for p in files {
        let Ok(file) = std::fs::File::open(&p) else { continue };
        // The first line is session_meta; it carries the base instructions,
        // so cap how much of it is read.
        let mut r = BufReader::new(file.take(512 * 1024));
        let mut first = String::new();
        if r.read_line(&mut first).is_err() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&first) else { continue };
        let m = &v["payload"];
        let (Some(id), Some(cwd)) = (m["id"].as_str(), m["cwd"].as_str()) else { continue };
        let cwd = PathBuf::from(cwd);
        if !under(&cwd, root) {
            continue;
        }
        // First thing the user typed, within the next lines.
        let mut title = None;
        for l in r.lines().take(80).map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
            let p = &v["payload"];
            if p["type"] == "message" && p["role"] == "user" {
                if let Some(s) = p["content"][0]["text"].as_str().filter(|s| !injected(s)) {
                    title = Some(title_of(s));
                    break;
                }
            }
        }
        let Some(title) = title else { continue };
        out.push(Found { kind: Kind::Codex, id: id.to_string(), cwd, title, when: mtime(&p), path: p });
    }
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rollout-")) {
            out.push(p);
        }
    }
}

/// The session's visible history: what was said and which tools ran.
pub fn blocks(f: &Found) -> Vec<Block> {
    let Ok(file) = std::fs::File::open(&f.path) else { return vec![] };
    let mut out = Vec::new();
    for l in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        match f.kind {
            Kind::Claude => claude_line(&v, &mut out),
            _ => codex_line(&v, &mut out),
        }
    }
    out
}

fn tool(name: &str, input: &Value) -> Block {
    let detail = ["command", "file_path", "path", "pattern", "url", "description"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    Block::Tool { id: String::new(), title: name.to_string(), detail, state: ToolState::Ok, output: String::new() }
}

fn claude_line(v: &Value, out: &mut Vec<Block>) {
    if v["isSidechain"] == true || v["isMeta"] == true {
        return;
    }
    let c = &v["message"]["content"];
    match v["type"].as_str() {
        Some("user") => {
            if let Some(s) = c.as_str().filter(|s| !injected(s)) {
                out.push(Block::User(s.to_string()));
            }
        }
        Some("assistant") => {
            for b in c.as_array().into_iter().flatten() {
                match b["type"].as_str() {
                    Some("text") => {
                        if let Some(s) = b["text"].as_str().filter(|s| !s.trim().is_empty()) {
                            // One message is written as several lines; merge text.
                            if let Some(Block::Assistant(prev)) = out.last_mut() {
                                prev.push_str("\n\n");
                                prev.push_str(s);
                            } else {
                                out.push(Block::Assistant(s.to_string()));
                            }
                        }
                    }
                    Some("tool_use") => out.push(tool(b["name"].as_str().unwrap_or("tool"), &b["input"])),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn codex_line(v: &Value, out: &mut Vec<Block>) {
    if v["type"] != "response_item" {
        return;
    }
    let p = &v["payload"];
    match p["type"].as_str() {
        Some("message") => {
            let text: String = p["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            match p["role"].as_str() {
                Some("user") if !injected(&text) && !text.starts_with("This conversation was started") => {
                    out.push(Block::User(text))
                }
                Some("assistant") if !text.trim().is_empty() => out.push(Block::Assistant(text)),
                _ => {}
            }
        }
        Some("function_call") | Some("custom_tool_call") => {
            let name = p["name"].as_str().unwrap_or("tool");
            let input = p["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_else(|| {
                let s = p["input"].as_str().unwrap_or("");
                serde_json::json!({ "command": s })
            });
            out.push(tool(name, &input));
        }
        _ => {}
    }
}

/// A room as Markdown, for /export and handoff.
pub fn markdown(title: &str, kind: &str, blocks: &[Block]) -> String {
    let mut s = format!("# {title}\n\n_{kind} · exported from kiln_\n\n");
    for b in blocks {
        match b {
            Block::User(x) => s.push_str(&format!("## You\n\n{x}\n\n")),
            Block::Assistant(x) => s.push_str(&format!("## {kind}\n\n{x}\n\n")),
            Block::Tool { title, detail, state, .. } => s.push_str(&format!("- `{title}` {detail} ({state:?})\n")),
            Block::Error(x) => s.push_str(&format!("> error: {x}\n\n")),
            Block::Image(p) => s.push_str(&format!("![image]({p})\n\n")),
            _ => {}
        }
    }
    s
}

/// A room as JSON: `{title, agent, session, cwd, messages:[{role,text}|{tool,detail,state}]}`.
pub fn json(title: &str, kind: &str, session: Option<&str>, cwd: &Path, blocks: &[Block]) -> String {
    let msgs: Vec<Value> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::User(x) => Some(serde_json::json!({"role":"user","text":x})),
            Block::Assistant(x) => Some(serde_json::json!({"role":"assistant","text":x})),
            Block::Tool { title, detail, state, .. } => {
                Some(serde_json::json!({"tool":title,"detail":detail,"state":format!("{state:?}")}))
            }
            Block::Image(p) => Some(serde_json::json!({"role":"user","image":p})),
            _ => None,
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "title": title, "agent": kind, "session": session, "cwd": cwd, "messages": msgs
    }))
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_log() {
        let lines = [
            r#"{"type":"user","cwd":"/x","message":{"content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"user","cwd":"/x","message":{"content":"fix the auth bug"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Looking."}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"a.rs"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Fixed."}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"sub"}]}}"#,
        ];
        let mut out = Vec::new();
        for l in lines {
            claude_line(&serde_json::from_str(l).unwrap(), &mut out);
        }
        assert_eq!(out.len(), 4, "{out:?}");
        assert!(matches!(&out[0], Block::User(s) if s == "fix the auth bug"));
        assert!(matches!(&out[2], Block::Tool { title, detail, .. } if title == "Read" && detail == "a.rs"));
        assert!(matches!(&out[3], Block::Assistant(s) if s == "Fixed."));
    }
}
