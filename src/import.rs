//! Native sessions the agents already keep on disk, opened as kiln rooms.
//!
//! A room opened from one resumes the agent's own session (`--resume` for
//! claude, `thread/resume` for codex), so the agent keeps its real context;
//! the log is only read to show the history.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::app::{Block, ToolState};
use crate::provider::{preset, Kind};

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
    let r = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    c.starts_with(r)
}

/// Injected context, not something the user typed.
fn injected(s: &str) -> bool {
    let s = s.trim_start();
    s.is_empty() || s.starts_with('<') || s.starts_with("# AGENTS.md") || s.starts_with("Caveat:")
}

/// Strip kiln's own ACP standing-instructions wrapper if present at the start of a prompt.
fn strip_kiln_preamble(s: &str) -> &str {
    if s.starts_with("You are a coding agent working in kiln") {
        if let Some((_, rest)) = s.split_once("\n\n---\n\n") {
            return rest;
        }
    }
    s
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
    list_from(root, &home(), Some(&crate::store::data_dir()))
}

/// Sessions for this project (`root`), looking under `home` instead of `$HOME`.
#[allow(dead_code)]
pub fn list_in(root: &Path, home: &Path) -> Vec<Found> {
    list_from(root, home, None)
}

fn list_from(root: &Path, home: &Path, data_dir: Option<&Path>) -> Vec<Found> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut out = claude_list(&root, &home.join(".claude/projects"));
    out.extend(codex_list(&root, &home.join(".codex/sessions")));
    out.extend(agy_list(&root, &home.join(".gemini/antigravity")));
    out.extend(agy_list(&root, &home.join(".agy")));
    out.extend(opencode_list(&root, &home.join(".local/share/opencode")));
    let mut acp_roots = vec![
        home.join(".acp/sessions"),
        home.join(".local/share/acp"),
        home.join(".local/share/kiln/acp"),
    ];
    if let Some(d) = data_dir {
        acp_roots.push(d.join("acp"));
    }
    let mut seen_dirs = HashSet::new();
    for dir in acp_roots {
        if !is_real_dir(&dir) {
            continue;
        }
        let canon = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if seen_dirs.insert(canon) {
            out.extend(acp_list(&root, &dir));
        }
    }
    out.sort_by_key(|f| -f.when);
    let mut seen_ids = HashSet::new();
    out.retain(|f| seen_ids.insert((f.kind.name().to_string(), f.id.clone())));
    out.truncate(60);
    out
}

fn claude_list(root: &Path, base: &Path) -> Vec<Found> {
    // Claude names each project folder after its cwd with every
    // non-alphanumeric character turned into '-'.
    let enc: String = root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(base) else { return out };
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

fn codex_list(root: &Path, base: &Path) -> Vec<Found> {
    let mut files = Vec::new();
    walk(base, &mut files);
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

/// Stop following directory symlinks and unbounded trees. `file_type()` does not
/// follow symlinks, so `is_dir()` is false for a link and a symlink loop cannot recurse.
const WALK_MAX_DEPTH: usize = 24;

fn is_real_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    if !is_real_dir(dir) {
        return;
    }
    walk_at(dir, out, 0);
}

fn walk_at(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > WALK_MAX_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            walk_at(&p, out, depth + 1);
        } else if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("rollout-")) {
            out.push(p);
        }
    }
}

/// The session's visible history: what was said and which tools ran.
pub fn blocks(f: &Found) -> Vec<Block> {
    match &f.kind {
        Kind::Claude => blocks_jsonl(&f.path, claude_line),
        Kind::Codex => blocks_jsonl(&f.path, codex_line),
        Kind::Agy => agy_blocks(&f.path),
        Kind::OpenCode => opencode_blocks(f),
        Kind::Acp { .. } => agy_blocks(&f.path),
    }
}

fn blocks_jsonl(path: &Path, parse: fn(&Value, &mut Vec<Block>)) -> Vec<Block> {
    let Ok(file) = std::fs::File::open(path) else { return vec![] };
    let mut out = Vec::new();
    for l in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        parse(&v, &mut out);
    }
    out
}

fn walk_ext(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
    if !is_real_dir(dir) {
        return;
    }
    walk_ext_at(dir, exts, out, 0);
}

fn walk_ext_at(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>, depth: usize) {
    if depth > WALK_MAX_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            walk_ext_at(&p, exts, out, depth + 1);
        } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| exts.contains(&x)) {
            out.push(p);
        }
    }
}

fn is_config_json(p: &Path) -> bool {
    matches!(
        p.file_name().and_then(|n| n.to_str()),
        Some("settings.json" | "accounts.json" | "mcp_config.json" | "oauth_creds.json" | "credentials.json" | "auth.json" | "config.json" | "state.json" | "models.json" | "prices.json")
    )
}

fn parse_ts(v: &Value) -> Option<i64> {
    if let Some(s) = v.as_str() {
        return crate::usage::unix_of(s);
    }
    let n = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
    if n <= 0 {
        None
    } else if n > 10_000_000_000 {
        Some(n / 1000)
    } else {
        Some(n)
    }
}

fn ts_of(v: &Value) -> Option<i64> {
    [
        &v["time"]["updated"],
        &v["time"]["created"],
        &v["time"]["completed"],
        &v["updatedAt"],
        &v["updated_at"],
        &v["lastUpdated"],
        &v["timestamp"],
        &v["createdAt"],
        &v["created_at"],
        &v["startTime"],
        &v["ts"],
    ]
    .into_iter()
    .find_map(parse_ts)
}

fn cwd_of(v: &Value) -> Option<PathBuf> {
    crate::usage::cwd_of(v).map(PathBuf::from)
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    return Some(s.to_string());
                }
                let ty = item["type"].as_str();
                if matches!(ty, None | Some("text") | Some("input_text") | Some("output_text")) {
                    item["text"]
                        .as_str()
                        .or_else(|| item["content"].as_str())
                        .map(str::to_string)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => v["text"]
            .as_str()
            .or_else(|| v["content"].as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn push_assistant(out: &mut Vec<Block>, text: &str, sep: &str) {
    if text.is_empty() || (sep != "" && text.trim().is_empty()) {
        return;
    }
    if let Some(Block::Assistant(prev)) = out.last_mut() {
        prev.push_str(sep);
        prev.push_str(text);
    } else {
        out.push(Block::Assistant(text.to_string()));
    }
}

fn push_thinking(out: &mut Vec<Block>, text: &str, sep: &str) {
    if text.is_empty() || (sep != "" && text.trim().is_empty()) {
        return;
    }
    if let Some(Block::Thinking(prev)) = out.last_mut() {
        prev.push_str(sep);
        prev.push_str(text);
    } else {
        out.push(Block::Thinking(text.to_string()));
    }
}

fn tool_with(id: &str, name: &str, input: &Value, status: Option<&str>, output: Option<&str>) -> Block {
    let detail = ["command", "cmd", "commandLine", "file_path", "filePath", "path", "pattern", "url", "query", "description"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or("")
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    let state = match status {
        Some("error" | "failed") => ToolState::Failed,
        Some("running" | "pending" | "in_progress") => ToolState::Running,
        _ => ToolState::Ok,
    };
    Block::Tool {
        id: id.to_string(),
        title: name.to_string(),
        detail,
        state,
        output: output.unwrap_or("").to_string(),
    }
}

fn user_text_from_line(v: &Value) -> Option<String> {
    let inner = v.get("msg").or_else(|| v.get("event")).unwrap_or(v);
    let raw = if inner["method"].as_str() == Some("session/prompt") {
        text_of(&inner["params"]["prompt"])
    } else if inner["type"].as_str() == Some("user") {
        let c = &inner["message"]["content"];
        if !c.is_null() { text_of(c) } else { text_of(&inner["content"]) }
    } else if inner["role"].as_str() == Some("user") || inner["author"].as_str() == Some("user") {
        if !inner["parts"].is_null() {
            text_of(&inner["parts"])
        } else if !inner["content"].is_null() {
            text_of(&inner["content"])
        } else {
            text_of(&inner["text"])
        }
    } else if inner["message"]["role"].as_str() == Some("user") {
        text_of(&inner["message"]["content"])
    } else if inner["payload"]["type"].as_str() == Some("message") && inner["payload"]["role"].as_str() == Some("user") {
        text_of(&inner["payload"]["content"])
    } else {
        return None;
    };
    let clean = strip_kiln_preamble(&raw).trim();
    (!injected(clean)).then(|| clean.to_string())
}

fn session_id_from(v: &Value) -> Option<String> {
    let inner = v.get("msg").or_else(|| v.get("event")).unwrap_or(v);
    [
        &inner["sessionId"],
        &inner["session_id"],
        &inner["conversationId"],
        &inner["sessionID"],
        &inner["result"]["sessionId"],
        &inner["params"]["sessionId"],
        &inner["payload"]["id"],
        &inner["id"],
    ]
    .into_iter()
    .find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(str::to_string))
}

fn agy_list(root: &Path, base: &Path) -> Vec<Found> {
    scan_structured_dir(root, base, |_| Kind::Agy)
}

fn acp_list(root: &Path, base: &Path) -> Vec<Found> {
    scan_structured_dir(root, base, |agent| {
        if let Some(name) = agent {
            Kind::parse(name)
                .or_else(|| preset(name))
                .unwrap_or_else(|| Kind::Acp { name: name.to_string(), cmd: vec![name.to_string(), "acp".into()] })
        } else {
            Kind::Acp { name: "acp".into(), cmd: vec![] }
        }
    })
}

fn scan_structured_dir(root: &Path, base: &Path, make_kind: impl Fn(Option<&str>) -> Kind) -> Vec<Found> {
    let mut files = Vec::new();
    walk_ext(base, &["jsonl", "json"], &mut files);
    let mut out = Vec::new();
    for p in files {
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "json" && is_config_json(&p) {
            continue;
        }
        let found = if ext == "jsonl" {
            scan_structured_jsonl(root, &p, &make_kind)
        } else {
            scan_structured_json(root, &p, &make_kind)
        };
        if let Some(f) = found {
            out.push(f);
        }
    }
    out
}

fn scan_structured_jsonl(root: &Path, p: &Path, make_kind: &impl Fn(Option<&str>) -> Kind) -> Option<Found> {
    let file = std::fs::File::open(p).ok()?;
    let mut id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    let mut agent: Option<String> = None;
    let mut when: Option<i64> = None;
    for l in BufReader::new(file.take(1024 * 1024)).lines().take(250).map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let inner = v.get("msg").or_else(|| v.get("event")).unwrap_or(&v);
        if id.is_none() {
            id = session_id_from(&v);
        }
        if cwd.is_none() {
            cwd = cwd_of(&v).or_else(|| cwd_of(inner));
        }
        if agent.is_none() {
            agent = [
                &v["agent"],
                &inner["agent"],
                &inner["provider"],
                &inner["client"],
                &inner["result"]["agentInfo"]["name"],
            ]
            .into_iter()
            .find_map(|x| x.as_str().filter(|s| !s.is_empty()).map(str::to_string));
        }
        if let Some(t) = ts_of(&v).or_else(|| ts_of(inner)) {
            when = Some(when.map_or(t, |w| w.max(t)));
        }
        if title.is_none() {
            title = v["title"]
                .as_str()
                .or(inner["title"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(title_of)
                .or_else(|| user_text_from_line(&v).map(|s| title_of(&s)));
        }
    }
    let cwd = cwd?;
    if !under(&cwd, root) {
        return None;
    }
    let title = title?;
    let id = id.unwrap_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    Some(Found {
        kind: make_kind(agent.as_deref()),
        id,
        cwd,
        title,
        when: when.unwrap_or_else(|| mtime(p)),
        path: p.to_path_buf(),
    })
}

fn scan_structured_json(root: &Path, p: &Path, make_kind: &impl Fn(Option<&str>) -> Kind) -> Option<Found> {
    let meta = std::fs::metadata(p).ok()?;
    if meta.len() > 20 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let items: Vec<&Value> = ["messages", "history", "turns", "contents", "events", "items"]
        .iter()
        .find_map(|k| v[*k].as_array())
        .map(|a| a.iter().collect())
        .or_else(|| v.as_array().map(|a| a.iter().collect()))
        .unwrap_or_default();
    let cwd = cwd_of(&v).or_else(|| items.iter().find_map(|m| cwd_of(m)))?;
    if !under(&cwd, root) {
        return None;
    }
    let id = session_id_from(&v).unwrap_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().into_owned());
    let agent = [&v["agent"], &v["provider"], &v["client"]]
        .into_iter()
        .find_map(|x| x.as_str().filter(|s| !s.is_empty()));
    let title = v["title"]
        .as_str()
        .or(v["summary"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(title_of)
        .or_else(|| items.iter().find_map(|m| user_text_from_line(m).map(|s| title_of(&s))))?;
    let when = ts_of(&v)
        .or_else(|| items.iter().filter_map(|m| ts_of(m)).max())
        .unwrap_or_else(|| mtime(p));
    Some(Found {
        kind: make_kind(agent),
        id,
        cwd,
        title,
        when,
        path: p.to_path_buf(),
    })
}

fn agy_blocks(path: &Path) -> Vec<Block> {
    if path.extension().and_then(|e| e.to_str()) == Some("json") {
        let Ok(bytes) = std::fs::read(path) else { return vec![] };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { return vec![] };
        let items: Vec<&Value> = ["messages", "history", "turns", "contents", "events", "items"]
            .iter()
            .find_map(|k| v[*k].as_array())
            .map(|a| a.iter().collect())
            .or_else(|| v.as_array().map(|a| a.iter().collect()))
            .unwrap_or_else(|| vec![&v]);
        let mut out = Vec::new();
        for m in items {
            structured_item(m, &mut out);
        }
        return out;
    }
    blocks_jsonl(path, structured_item)
}

fn structured_item(v: &Value, out: &mut Vec<Block>) {
    let inner = v.get("msg").or_else(|| v.get("event")).unwrap_or(v);
    // ACP JSON-RPC messages.
    if let Some(method) = inner["method"].as_str() {
        match method {
            "session/prompt" => {
                if let Some(s) = user_text_from_line(inner) {
                    out.push(Block::User(s));
                }
            }
            "session/update" => acp_update(&inner["params"]["update"], out),
            _ => {}
        }
        return;
    }
    if inner.get("sessionUpdate").is_some() {
        acp_update(inner, out);
        return;
    }

    // Claude-like wrapped message.
    if inner["type"].as_str() == Some("assistant") && inner["message"]["content"].is_array() {
        claude_line(inner, out);
        return;
    }
    if inner["type"].as_str() == Some("user") {
        if let Some(s) = user_text_from_line(inner) {
            out.push(Block::User(s));
        }
        return;
    }

    // Gemini / Antigravity / generic role-based item.
    let role = inner["role"]
        .as_str()
        .or(inner["author"].as_str())
        .or(inner["type"].as_str())
        .unwrap_or("");
    match role {
        "user" => {
            if let Some(s) = user_text_from_line(inner) {
                out.push(Block::User(s));
            }
        }
        "assistant" | "model" | "gemini" | "agy" => {
            if let Some(parts) = inner["parts"].as_array().or_else(|| inner["content"].as_array()) {
                for part in parts {
                    part_block(part, out);
                }
            } else {
                let s = text_of(&inner["content"]);
                push_assistant(out, &s, "\n\n");
            }
            for tc in inner["toolCalls"].as_array().into_iter().flatten() {
                let id = tc["id"].as_str().unwrap_or("");
                let name = tc["name"].as_str().or(tc["tool"].as_str()).unwrap_or("tool");
                let input = tc.get("args").or_else(|| tc.get("input")).unwrap_or(&Value::Null);
                let status = tc["status"].as_str();
                let output = tc["resultDisplay"].as_str().or(tc["result"].as_str());
                out.push(tool_with(id, name, input, status, output));
            }
        }
        "tool_use" | "tool_call" | "function_call" => {
            let id = inner["id"].as_str().unwrap_or("");
            let name = inner["name"].as_str().or(inner["tool"].as_str()).unwrap_or("tool");
            let input = inner.get("input").or_else(|| inner.get("args")).unwrap_or(&Value::Null);
            out.push(tool_with(id, name, input, inner["status"].as_str(), None));
        }
        "error" => {
            let s = text_of(&inner["content"]);
            if !s.trim().is_empty() {
                out.push(Block::Error(s));
            }
        }
        _ => {}
    }
}

fn part_block(part: &Value, out: &mut Vec<Block>) {
    if let Some(fc) = part.get("functionCall") {
        let name = fc["name"].as_str().unwrap_or("tool");
        let input = fc.get("args").unwrap_or(&Value::Null);
        out.push(tool_with("", name, input, None, None));
        return;
    }
    match part["type"].as_str() {
        Some("tool_use") | Some("tool-invocation") => {
            let id = part["id"].as_str().unwrap_or("");
            let name = part["name"].as_str().or(part["toolName"].as_str()).unwrap_or("tool");
            let input = part.get("input").or_else(|| part.get("args")).unwrap_or(&Value::Null);
            out.push(tool_with(id, name, input, None, None));
        }
        Some("thinking") | Some("reasoning") => {
            if let Some(s) = part["text"].as_str().or(part["thinking"].as_str()) {
                push_thinking(out, s, "\n\n");
            }
        }
        _ => {
            if part["thought"] == true {
                if let Some(s) = part["text"].as_str() {
                    push_thinking(out, s, "\n\n");
                }
            } else if let Some(s) = part["text"].as_str() {
                push_assistant(out, s, "\n\n");
            }
        }
    }
}

fn acp_update(u: &Value, out: &mut Vec<Block>) {
    match u["sessionUpdate"].as_str().unwrap_or("") {
        "agent_message_chunk" => {
            if let Some(t) = u["content"]["text"].as_str() {
                push_assistant(out, t, "");
            }
        }
        "agent_thought_chunk" => {
            if let Some(t) = u["content"]["text"].as_str() {
                push_thinking(out, t, "");
            }
        }
        "tool_call" => {
            let id = u["toolCallId"].as_str().unwrap_or("");
            let title = u["title"].as_str().unwrap_or("tool");
            let status = u["status"].as_str();
            let output = acp_tool_output(u);
            out.push(tool_with(id, title, &u["rawInput"], status, output.as_deref()));
        }
        "tool_call_update" => {
            let id = u["toolCallId"].as_str().unwrap_or("");
            let status = u["status"].as_str();
            let output = acp_tool_output(u);
            if !id.is_empty() {
                if let Some(Block::Tool { state, output: prev_out, .. }) = out.iter_mut().rev().find(|b| matches!(b, Block::Tool { id: tid, .. } if tid == id)) {
                    if let Some(st) = status {
                        *state = match st {
                            "error" | "failed" => ToolState::Failed,
                            "running" | "pending" | "in_progress" => ToolState::Running,
                            _ => ToolState::Ok,
                        };
                    }
                    if let Some(o) = output {
                        *prev_out = o;
                    }
                    return;
                }
            }
            if let Some(title) = u["title"].as_str() {
                out.push(tool_with(id, title, &u["rawInput"], status, output.as_deref()));
            }
        }
        _ => {}
    }
}

fn acp_tool_output(u: &Value) -> Option<String> {
    let arr = u["content"].as_array()?;
    let joined: String = arr
        .iter()
        .filter_map(|c| c["content"]["text"].as_str().or_else(|| c["text"].as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    (!joined.is_empty()).then_some(joined)
}

fn read_json_dir(dir: &Path) -> Vec<(String, Value)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { continue };
        let name = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        out.push((name, v));
    }
    out
}

fn opencode_first_user_title(storage: &Path, ses_id: &str) -> Option<String> {
    let mut msgs = read_json_dir(&storage.join("message").join(ses_id));
    msgs.sort_by(|(a, va), (b, vb)| {
        let ta = va["time"]["created"].as_i64().unwrap_or(0);
        let tb = vb["time"]["created"].as_i64().unwrap_or(0);
        ta.cmp(&tb).then_with(|| a.cmp(b))
    });
    for (msg_id, m) in msgs {
        if m["role"].as_str() != Some("user") {
            continue;
        }
        let mut text = String::new();
        let parts_dir = storage.join("part").join(m["id"].as_str().unwrap_or(&msg_id));
        let mut parts = read_json_dir(&parts_dir);
        parts.sort_by(|(a, va), (b, vb)| {
            let ta = va["time"]["start"].as_i64().unwrap_or(0);
            let tb = vb["time"]["start"].as_i64().unwrap_or(0);
            ta.cmp(&tb).then_with(|| a.cmp(b))
        });
        for (_, pt) in parts {
            if matches!(pt["type"].as_str(), None | Some("text")) {
                if let Some(t) = pt["text"].as_str() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                }
            }
        }
        if text.is_empty() {
            text = text_of(&m["parts"]);
        }
        if text.is_empty() {
            text = text_of(&m["content"]);
        }
        if text.is_empty() {
            text = text_of(&m["text"]);
        }
        let clean = strip_kiln_preamble(&text).trim();
        if !injected(clean) {
            return Some(title_of(clean));
        }
    }
    None
}

fn opencode_list(root: &Path, base: &Path) -> Vec<Found> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let storage = base.join("storage");
    if storage.is_dir() {
        let mut projects: HashMap<String, PathBuf> = HashMap::new();
        for (pid, v) in read_json_dir(&storage.join("project")) {
            let id = v["id"].as_str().unwrap_or(&pid).to_string();
            if let Some(wt) = v["worktree"].as_str().or(v["directory"].as_str()).or(v["path"].as_str()) {
                projects.insert(id, PathBuf::from(wt));
            }
        }
        let mut ses_files = Vec::new();
        walk_ext(&storage.join("session"), &["json"], &mut ses_files);
        for p in ses_files {
            let Ok(bytes) = std::fs::read(&p) else { continue };
            let Ok(v) = serde_json::from_slice::<Value>(&bytes) else { continue };
            let id = v["id"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| p.file_stem().unwrap_or_default().to_string_lossy().into_owned());
            let cwd = cwd_of(&v).or_else(|| v["projectID"].as_str().and_then(|pid| projects.get(pid).cloned()));
            let Some(cwd) = cwd else { continue };
            if !under(&cwd, root) {
                continue;
            }
            let raw_title = v["title"].as_str().unwrap_or("").trim();
            let title = if !raw_title.is_empty() && !raw_title.starts_with("New session") {
                Some(title_of(raw_title))
            } else {
                opencode_first_user_title(&storage, &id)
                    .or_else(|| (!raw_title.is_empty()).then(|| title_of(raw_title)))
            };
            let Some(title) = title else { continue };
            let when = ts_of(&v).unwrap_or_else(|| mtime(&p));
            seen.insert(id.clone());
            out.push(Found { kind: Kind::OpenCode, id, cwd, title, when, path: p });
        }
        // Fallback: message/<sessionID> directories without a session/*.json file.
        if let Ok(rd) = std::fs::read_dir(storage.join("message")) {
            for e in rd.flatten() {
                let msg_dir = e.path();
                if !msg_dir.is_dir() {
                    continue;
                }
                let id = e.file_name().to_string_lossy().into_owned();
                if seen.contains(&id) {
                    continue;
                }
                let msgs = read_json_dir(&msg_dir);
                let Some(cwd) = msgs.iter().find_map(|(_, m)| cwd_of(m)) else { continue };
                if !under(&cwd, root) {
                    continue;
                }
                let Some(title) = opencode_first_user_title(&storage, &id) else { continue };
                let when = msgs.iter().filter_map(|(_, m)| ts_of(m)).max().unwrap_or_else(|| mtime(&msg_dir));
                seen.insert(id.clone());
                out.push(Found { kind: Kind::OpenCode, id, cwd, title, when, path: msg_dir });
            }
        }
    }

    let db_path = base.join("opencode.db");
    if db_path.exists() {
        if let Ok(conn) = rusqlite::Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) {
            if let Ok(mut q) = conn.prepare("SELECT id, directory, title, time_updated, time_created FROM session") {
                if let Ok(rows) = q.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                }) {
                    for (id, dir, title, upd, cr) in rows.flatten() {
                        if seen.contains(&id) {
                            continue;
                        }
                        let Some(cwd) = dir.filter(|s| !s.is_empty()).map(PathBuf::from) else { continue };
                        if !under(&cwd, root) {
                            continue;
                        }
                        let title = title
                            .filter(|t| !t.trim().is_empty())
                            .map(|t| title_of(&t))
                            .unwrap_or_else(|| id.clone());
                        let when = upd
                            .or(cr)
                            .map(|n| if n > 10_000_000_000 { n / 1000 } else { n })
                            .unwrap_or_else(|| mtime(&db_path));
                        seen.insert(id.clone());
                        out.push(Found { kind: Kind::OpenCode, id, cwd, title, when, path: db_path.clone() });
                    }
                }
            }
        }
    }

    let mut jsonl = Vec::new();
    walk_ext(base, &["jsonl"], &mut jsonl);
    for p in jsonl {
        if let Some(f) = scan_structured_jsonl(root, &p, &|_| Kind::OpenCode) {
            if seen.insert(f.id.clone()) {
                out.push(f);
            }
        }
    }
    out
}

fn opencode_blocks(f: &Found) -> Vec<Block> {
    let ext = f.path.extension().and_then(|e| e.to_str());
    if ext == Some("jsonl") {
        return blocks_jsonl(&f.path, structured_item);
    }
    let mut out = Vec::new();
    if ext == Some("db") {
        let Ok(conn) = rusqlite::Connection::open_with_flags(&f.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return out;
        };
        let mut parts_by_msg: HashMap<String, Vec<(String, Value)>> = HashMap::new();
        if let Ok(mut pq) = conn.prepare("SELECT id, message_id, data FROM part WHERE session_id=?1 ORDER BY time_created, id") {
            if let Ok(rows) = pq.query_map([&f.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                for (pid, mid, data) in rows.flatten() {
                    if let Ok(v) = serde_json::from_str::<Value>(&data) {
                        parts_by_msg.entry(mid).or_default().push((pid, v));
                    }
                }
            }
        }
        if let Ok(mut mq) = conn.prepare("SELECT id, data FROM message WHERE session_id=?1 ORDER BY time_created, id") {
            if let Ok(rows) = mq.query_map([&f.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                for (mid, data) in rows.flatten() {
                    if let Ok(m) = serde_json::from_str::<Value>(&data) {
                        let parts = parts_by_msg.remove(&mid).unwrap_or_default();
                        opencode_message_blocks(&m, &parts, &mut out);
                    }
                }
            }
        }
        return out;
    }

    let storage = f
        .path
        .ancestors()
        .find(|a| matches!(a.file_name().and_then(|n| n.to_str()), Some("session" | "message")))
        .and_then(|a| a.parent())
        .map(Path::to_path_buf);
    if let Some(storage) = storage {
        let mut msgs = read_json_dir(&storage.join("message").join(&f.id));
        msgs.sort_by(|(a, va), (b, vb)| {
            let ta = va["time"]["created"].as_i64().unwrap_or(0);
            let tb = vb["time"]["created"].as_i64().unwrap_or(0);
            ta.cmp(&tb).then_with(|| a.cmp(b))
        });
        for (stem, m) in msgs {
            let msg_id = m["id"].as_str().unwrap_or(&stem);
            let mut parts = read_json_dir(&storage.join("part").join(msg_id));
            parts.sort_by(|(a, va), (b, vb)| {
                let ta = va["time"]["start"].as_i64().unwrap_or(0);
                let tb = vb["time"]["start"].as_i64().unwrap_or(0);
                ta.cmp(&tb).then_with(|| a.cmp(b))
            });
            opencode_message_blocks(&m, &parts, &mut out);
        }
    }
    if out.is_empty() && ext == Some("json") {
        return agy_blocks(&f.path);
    }
    out
}

fn opencode_message_blocks(m: &Value, parts: &[(String, Value)], out: &mut Vec<Block>) {
    match m["role"].as_str() {
        Some("user") => {
            let mut text = String::new();
            for (_, pt) in parts {
                if matches!(pt["type"].as_str(), None | Some("text")) {
                    if let Some(t) = pt["text"].as_str() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(t);
                    }
                }
            }
            if text.is_empty() {
                text = text_of(&m["parts"]);
            }
            if text.is_empty() {
                text = text_of(&m["content"]);
            }
            if text.is_empty() {
                text = text_of(&m["text"]);
            }
            let clean = strip_kiln_preamble(&text).trim();
            if !injected(clean) {
                out.push(Block::User(clean.to_string()));
            }
        }
        Some("assistant") => {
            if !parts.is_empty() {
                for (_, pt) in parts {
                    opencode_part_block(pt, out);
                }
            } else if let Some(arr) = m["parts"].as_array().or_else(|| m["content"].as_array()) {
                for pt in arr {
                    opencode_part_block(pt, out);
                }
            } else {
                let s = text_of(&m["content"]);
                push_assistant(out, &s, "\n\n");
            }
        }
        _ => {}
    }
}

fn opencode_part_block(pt: &Value, out: &mut Vec<Block>) {
    match pt["type"].as_str() {
        Some("text") | None => {
            if let Some(t) = pt["text"].as_str() {
                push_assistant(out, t, "\n\n");
            }
        }
        Some("reasoning") => {
            if let Some(t) = pt["text"].as_str() {
                push_thinking(out, t, "\n\n");
            }
        }
        Some("tool") => {
            let id = pt["callID"].as_str().or(pt["id"].as_str()).unwrap_or("");
            let name = pt["state"]["title"]
                .as_str()
                .or(pt["tool"].as_str())
                .or(pt["name"].as_str())
                .unwrap_or("tool");
            let state = &pt["state"];
            let input = state.get("input").unwrap_or(&Value::Null);
            let status = state["status"].as_str();
            let output = state["output"].as_str();
            out.push(tool_with(id, name, input, status, output));
        }
        _ => {}
    }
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

    #[cfg(unix)]
    #[test]
    fn symlink_loop_does_not_crash_walk_or_list_in() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&proj).unwrap();
        let sessions = home.join(".codex/sessions");
        std::fs::create_dir_all(sessions.join("real")).unwrap();
        std::os::unix::fs::symlink(&sessions, sessions.join("loop")).unwrap();
        let a = sessions.join("a");
        let b = sessions.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::os::unix::fs::symlink(&b, a.join("to-b")).unwrap();
        std::os::unix::fs::symlink(&a, b.join("to-a")).unwrap();

        let rollout = sessions.join("real").join("rollout-test.jsonl");
        let body = format!(
            "{}\n{}\n",
            serde_json::json!({"payload": {"id": "s1", "cwd": proj}}),
            serde_json::json!({"payload": {"type": "message", "role": "user", "content": [{"text": "hello from rollout"}]}})
        );
        std::fs::write(&rollout, body).unwrap();

        let mut deep = sessions.join("deep");
        std::fs::create_dir_all(&deep).unwrap();
        for i in 0..40 {
            deep = deep.join(format!("d{i}"));
            std::fs::create_dir_all(&deep).unwrap();
        }
        std::fs::write(deep.join("rollout-too-deep.jsonl"), "{}").unwrap();

        let mut files = Vec::new();
        walk(&sessions, &mut files);
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(files[0].ends_with("rollout-test.jsonl"));

        let agy = home.join(".agy");
        std::fs::create_dir_all(agy.join("keep")).unwrap();
        std::os::unix::fs::symlink(&agy, agy.join("cycle")).unwrap();
        std::fs::write(agy.join("keep").join("session.json"), "{}").unwrap();
        let mut ext = Vec::new();
        walk_ext(&agy, &["json", "jsonl"], &mut ext);
        assert_eq!(ext.len(), 1, "{ext:?}");

        let found = list_in(&proj, &home);
        assert!(found.iter().any(|f| f.id == "s1"), "{found:?}");

        // Symlinked starting directories are skipped by walk, walk_ext, and list_in.
        let outside = tmp.path().join("outside_sessions");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("rollout-escape.jsonl"), "{}").unwrap();
        std::fs::write(
            outside.join("escape.json"),
            serde_json::json!({"cwd": proj, "messages": [{"role": "user", "text": "escape"}]}).to_string(),
        )
        .unwrap();
        let link_root = tmp.path().join("linked_root");
        std::os::unix::fs::symlink(&outside, &link_root).unwrap();
        let mut sym_files = Vec::new();
        walk(&link_root, &mut sym_files);
        assert!(sym_files.is_empty(), "walk must skip symlinked root dir: {sym_files:?}");
        let mut sym_ext = Vec::new();
        walk_ext(&link_root, &["json", "jsonl"], &mut sym_ext);
        assert!(sym_ext.is_empty(), "walk_ext must skip symlinked root dir: {sym_ext:?}");

        let sym_home = tmp.path().join("sym_home");
        std::fs::create_dir_all(sym_home.join(".codex")).unwrap();
        std::os::unix::fs::symlink(&outside, sym_home.join(".codex/sessions")).unwrap();
        std::os::unix::fs::symlink(&outside, sym_home.join(".agy")).unwrap();
        std::fs::create_dir_all(sym_home.join(".acp")).unwrap();
        std::os::unix::fs::symlink(&outside, sym_home.join(".acp/sessions")).unwrap();
        assert!(list_in(&proj, &sym_home).is_empty());
    }

    #[test]
    fn agy_json_and_jsonl_sessions_and_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let other = tmp.path().join("other");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let gem_dir = home.join(".gemini/antigravity/sessions");
        let agy_dir = home.join(".agy/sessions");
        std::fs::create_dir_all(&gem_dir).unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();

        // Non-session config JSON should be ignored.
        std::fs::write(gem_dir.join("settings.json"), r#"{"theme":"dark","cwd":"/"}"#).unwrap();

        // Session for a different project should be filtered out.
        std::fs::write(
            gem_dir.join("other.json"),
            serde_json::json!({
                "sessionId": "agy-other",
                "cwd": other,
                "messages": [{"role": "user", "content": "wrong project"}]
            })
            .to_string(),
        )
        .unwrap();

        // Valid JSON session under ~/.gemini/antigravity.
        std::fs::write(
            gem_dir.join("agy-1.json"),
            serde_json::json!({
                "sessionId": "agy-1",
                "cwd": proj,
                "lastUpdated": "2026-12-01T10:00:00Z",
                "messages": [
                    {"id": "u1", "type": "user", "content": "fix auth bug"},
                    {
                        "id": "m1",
                        "type": "gemini",
                        "parts": [
                            {"text": "Checking auth.", "thought": false},
                            {"functionCall": {"name": "read_file", "args": {"file_path": "src/auth.rs"}}}
                        ],
                        "toolCalls": [
                            {"id": "tc1", "name": "bash", "args": {"command": "cargo test"}, "status": "completed", "result": "ok"}
                        ]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // Valid ACP-style JSONL session under ~/.agy, newer timestamp, with kiln preamble.
        let jsonl = [
            serde_json::json!({"timestamp": "2026-12-02T12:00:00Z", "jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": proj}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:01Z", "jsonrpc": "2.0", "id": 1, "result": {"sessionId": "agy-2"}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:02Z", "jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": {"sessionId": "agy-2", "prompt": [{"type": "text", "text": "You are a coding agent working in kiln...\n\n---\n\nrefactor router"}]}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:03Z", "jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Tracing routes"}}}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:04Z", "jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hello "}}}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:05Z", "jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "world."}}}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:06Z", "jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "read", "rawInput": {"file_path": "src/router.rs"}}}}),
            serde_json::json!({"timestamp": "2026-12-02T12:00:07Z", "jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed", "content": [{"type": "content", "content": {"type": "text", "text": "not found"}}]}}}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(agy_dir.join("agy-2.jsonl"), jsonl).unwrap();

        let found = list_in(&proj, &home);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].kind, Kind::Agy);
        assert_eq!(found[0].id, "agy-2");
        assert_eq!(found[0].title, "refactor router");
        assert_eq!(found[1].kind, Kind::Agy);
        assert_eq!(found[1].id, "agy-1");
        assert_eq!(found[1].title, "fix auth bug");

        let b0 = blocks(&found[0]);
        assert!(matches!(&b0[0], Block::User(s) if s == "refactor router"), "{b0:?}");
        assert!(matches!(&b0[1], Block::Thinking(s) if s == "Tracing routes"), "{b0:?}");
        assert!(matches!(&b0[2], Block::Assistant(s) if s == "Hello world."), "{b0:?}");
        assert!(matches!(&b0[3], Block::Tool { title, detail, state: ToolState::Failed, output, .. } if title == "read" && detail == "src/router.rs" && output == "not found"), "{b0:?}");

        let b1 = blocks(&found[1]);
        assert!(matches!(&b1[0], Block::User(s) if s == "fix auth bug"), "{b1:?}");
        assert!(matches!(&b1[1], Block::Assistant(s) if s == "Checking auth."), "{b1:?}");
        assert!(matches!(&b1[2], Block::Tool { title, detail, .. } if title == "read_file" && detail == "src/auth.rs"), "{b1:?}");
        assert!(matches!(&b1[3], Block::Tool { title, detail, .. } if title == "bash" && detail == "cargo test"), "{b1:?}");
    }

    #[test]
    fn opencode_storage_sessions_and_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let other = tmp.path().join("other");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let storage = home.join(".local/share/opencode/storage");
        std::fs::create_dir_all(storage.join("project")).unwrap();
        std::fs::create_dir_all(storage.join("session/p1")).unwrap();
        std::fs::create_dir_all(storage.join("session/p2")).unwrap();
        std::fs::create_dir_all(storage.join("message/ses_oc1")).unwrap();
        std::fs::create_dir_all(storage.join("message/ses_oc2")).unwrap();
        std::fs::create_dir_all(storage.join("part/msg_u1")).unwrap();
        std::fs::create_dir_all(storage.join("part/msg_a1")).unwrap();

        std::fs::write(
            storage.join("project/p1.json"),
            serde_json::json!({"id": "p1", "worktree": proj}).to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("session/p1/ses_oc1.json"),
            serde_json::json!({
                "id": "ses_oc1",
                "projectID": "p1",
                "title": "New session - 2026-12-01",
                "time": {"created": 1764580000000i64, "updated": 1764580100000i64}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("session/p2/ses_other.json"),
            serde_json::json!({
                "id": "ses_other",
                "directory": other,
                "title": "unrelated",
                "time": {"created": 1764580200000i64}
            })
            .to_string(),
        )
        .unwrap();

        std::fs::write(
            storage.join("message/ses_oc1/msg_u1.json"),
            serde_json::json!({"id": "msg_u1", "sessionID": "ses_oc1", "role": "user", "time": {"created": 1764580001000i64}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("part/msg_u1/prt_1.json"),
            serde_json::json!({"id": "prt_1", "type": "text", "text": "explain usage.rs"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("message/ses_oc1/msg_a1.json"),
            serde_json::json!({"id": "msg_a1", "sessionID": "ses_oc1", "role": "assistant", "time": {"created": 1764580002000i64}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("part/msg_a1/prt_1.json"),
            serde_json::json!({"id": "prt_1", "type": "reasoning", "text": "reading code", "time": {"start": 1}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("part/msg_a1/prt_2.json"),
            serde_json::json!({
                "id": "prt_2",
                "type": "tool",
                "tool": "read",
                "time": {"start": 2},
                "state": {"status": "completed", "title": "Read src/usage.rs", "input": {"file_path": "src/usage.rs"}, "output": "fn scan()"}
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            storage.join("part/msg_a1/prt_3.json"),
            serde_json::json!({"id": "prt_3", "type": "text", "text": "Done.", "time": {"start": 3}}).to_string(),
        )
        .unwrap();

        // Orphan message directory without session/*.json file.
        std::fs::write(
            storage.join("message/ses_oc2/msg_u2.json"),
            serde_json::json!({
                "id": "msg_u2",
                "sessionID": "ses_oc2",
                "role": "user",
                "path": {"cwd": proj},
                "content": "orphan opencode session",
                "time": {"created": 1764590000000i64}
            })
            .to_string(),
        )
        .unwrap();

        let found = list_in(&proj, &home);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].kind, Kind::OpenCode);
        assert_eq!(found[0].id, "ses_oc2");
        assert_eq!(found[0].title, "orphan opencode session");
        assert_eq!(found[1].kind, Kind::OpenCode);
        assert_eq!(found[1].id, "ses_oc1");
        assert_eq!(found[1].title, "explain usage.rs");

        let b = blocks(&found[1]);
        assert_eq!(b.len(), 4, "{b:?}");
        assert!(matches!(&b[0], Block::User(s) if s == "explain usage.rs"));
        assert!(matches!(&b[1], Block::Thinking(s) if s == "reading code"));
        assert!(matches!(&b[2], Block::Tool { title, detail, state: ToolState::Ok, output, .. } if title == "Read src/usage.rs" && detail == "src/usage.rs" && output == "fn scan()"));
        assert!(matches!(&b[3], Block::Assistant(s) if s == "Done."));
    }

    #[test]
    fn acp_logs_discovery_and_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("proj");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&proj).unwrap();
        let acp_dir = home.join(".acp/sessions");
        std::fs::create_dir_all(&acp_dir).unwrap();

        let lines = [
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"agentInfo": {"name": "opencode"}}}),
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": proj}}),
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "acp-oc-1"}}),
            serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"prompt": [{"type": "text", "text": "check status"}]}}),
            serde_json::json!({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All green."}}}}),
        ]
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(acp_dir.join("acp-oc-1.jsonl"), lines).unwrap();

        let found = list_in(&proj, &home);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].kind, Kind::OpenCode);
        assert_eq!(found[0].id, "acp-oc-1");
        assert_eq!(found[0].title, "check status");
        let b = blocks(&found[0]);
        assert!(matches!(&b[0], Block::User(s) if s == "check status"));
        assert!(matches!(&b[1], Block::Assistant(s) if s == "All green."));
    }
}
