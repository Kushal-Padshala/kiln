//! kiln's own tools. Every room's agent works through these (served by `kiln mcp`, run here in
//! the app) instead of the CLI's built-ins, so kiln decides what a tool does, what needs asking
//! and how results are cut, the same way for every provider.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Tool names (bare; agents see them as mcp__kiln__<name>).
pub const NAMES: [&str; 11] = ["read", "write", "edit", "bash", "grep", "glob", "ls", "web_fetch", "web_search", "computer", "chrome"];
pub const CAP: usize = 30_000;
const WEB_MAX_BYTES: usize = 2 * 1024 * 1024;
const WEB_USER_AGENT: &str = "kiln/0.1";

/// Read-only tools run without asking when targeting paths inside `cwd`.
#[allow(dead_code)]
pub fn read_only(name: &str) -> bool {
    matches!(name, "read" | "grep" | "glob" | "ls")
}

/// Read-only tools skip approval only when all referenced paths stay inside `cwd`
/// (and `glob` has no leading `/`, `~/`, or `..` components).
pub fn is_read_only_call(name: &str, args: &Value, cwd: &Path) -> bool {
    let path_arg = || {
        args["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
    };
    match name {
        "read" => {
            let p = args["path"].as_str().unwrap_or(".");
            inside(cwd, p) && !is_sensitive_path(&resolve(cwd, p))
        }
        "grep" | "ls" => {
            let p = path_arg();
            inside(cwd, p) && !is_sensitive_path(&resolve(cwd, p))
        }
        "glob" => {
            let pat = args["pattern"].as_str().unwrap_or("");
            glob_pattern_safe(pat) && inside(cwd, ".")
        }
        _ => false,
    }
}

pub fn schemas() -> Vec<Value> {
    let s = |p: Value, r: &[&str]| json!({"type":"object","properties":p,"required":r});
    vec![
        json!({"name":"read","description":"Read a text file. Returns numbered lines. Use offset/limit for big files (default: first 2000 lines).",
            "inputSchema":s(json!({"path":{"type":"string"},"offset":{"type":"integer","description":"first line, 1-based"},"limit":{"type":"integer"}}),&["path"])}),
        json!({"name":"write","description":"Create or overwrite a file with the given content. Parent folders are created.",
            "inputSchema":s(json!({"path":{"type":"string"},"content":{"type":"string"}}),&["path","content"])}),
        json!({"name":"edit","description":"Replace exact text in a file. old must appear exactly once unless all=true. Read the file first so old matches byte for byte.",
            "inputSchema":s(json!({"path":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"},"all":{"type":"boolean"}}),&["path","old","new"])}),
        json!({"name":"bash","description":"Run a shell command (bash -lc) in the project folder. Returns exit code and combined output (long output keeps its head and tail). timeout is seconds, default 300.",
            "inputSchema":s(json!({"command":{"type":"string"},"timeout":{"type":"integer"}}),&["command"])}),
        json!({"name":"grep","description":"Search file contents with a regex (ripgrep if installed). Returns path:line:text. Optional path (folder or file) and glob filter like *.rs.",
            "inputSchema":s(json!({"pattern":{"type":"string"},"path":{"type":"string"},"glob":{"type":"string"},"ignore_case":{"type":"boolean"}}),&["pattern"])}),
        json!({"name":"glob","description":"List files matching a glob like src/**/*.rs, newest first. Skips .git, node_modules and target.",
            "inputSchema":s(json!({"pattern":{"type":"string"}}),&["pattern"])}),
        json!({"name":"ls","description":"List a folder (default: the project folder).",
            "inputSchema":s(json!({"path":{"type":"string"}}),&[])}),
        json!({"name":"web_fetch","description":"Fetch an http:// or https:// URL and return its readable text (HTML tags and scripts stripped) or raw body when raw=true. Optional max_chars truncates output.",
            "inputSchema":s(json!({"url":{"type":"string"},"max_chars":{"type":"integer"},"raw":{"type":"boolean"}}),&["url"])}),
        json!({"name":"web_search","description":"Search the web via DuckDuckGo and return top results (title, URL, snippet). Optional limit (default 5, max 20).",
            "inputSchema":s(json!({"query":{"type":"string"},"limit":{"type":"integer"}}),&["query"])}),
        json!({"name":"computer","description":"Control this Mac: screenshot, click, type, key, or scroll. Needs Accessibility permission. Always asks first.",
            "inputSchema":s(json!({"action":{"type":"string","description":"screenshot, click, type, key, or scroll"},"x":{"type":"number"},"y":{"type":"number"},"text":{"type":"string"},"key":{"type":"string"},"dy":{"type":"integer","description":"scroll steps, positive is down"}}),&["action"])}),
        json!({"name":"chrome","description":"Drive a Chrome tab. kiln opens a Chrome window on its own profile. Snapshot first: each control is numbered. Then click, type, press, or scroll by that number. Actions: snapshot, open, goto, click, type, press, scroll, back, forward, reload, tabs, text, screenshot, select, wait, js, close. Always asks first.",
            "inputSchema":s(json!({"action":{"type":"string","description":"snapshot, open, goto, click, type, press, scroll, back, forward, reload, tabs, text, screenshot, select, wait, js, close"},"url":{"type":"string"},"ref":{"type":"integer","description":"control number from the latest snapshot"},"selector":{"type":"string"},"text":{"type":"string"},"key":{"type":"string"},"value":{"type":"string"},"dy":{"type":"integer","description":"scroll pixels, positive is down"},"ms":{"type":"integer"},"code":{"type":"string"},"tab":{"type":"integer","description":"tab number from tabs"}}),&[])}),
    ]
}

/// One line saying what the call will do, for approvals and tool rows.
pub fn summary(name: &str, a: &Value) -> String {
    let g = |k: &str| a[k].as_str().unwrap_or("").to_string();
    match name {
        "bash" => g("command"),
        "grep" => format!("{} {}", g("pattern"), g("path")).trim().to_string(),
        "glob" => g("pattern"),
        "web_fetch" => g("url"),
        "web_search" => g("query"),
        "computer" => {
            let action = g("action");
            match action.as_str() {
                "click" => format!("click {}, {}", a["x"], a["y"]),
                "type" => format!("type {}", g("text")),
                "key" => format!("key {}", g("key")),
                "scroll" => format!("scroll {}", a["dy"]),
                other => other.to_string(),
            }
        }
        "chrome" => {
            let action = {
                let name = g("action");
                if name.is_empty() { "snapshot".into() } else { name }
            };
            let r = match &a["ref"] {
                serde_json::Value::Null => String::new(),
                other => other.to_string().trim_matches('"').to_string(),
            };
            match action.as_str() {
                "open" | "goto" => format!("{action} {}", g("url")),
                "click" => format!("click {}", if r.is_empty() { g("selector") } else { r }),
                "type" | "fill" => format!("type {r} {}", g("text")),
                "press" => format!("press {}", g("key")),
                "js" => format!("js {}", g("code")),
                "scroll" => format!("scroll {}", a["dy"].as_i64().unwrap_or(0)),
                "select" => format!("select {r} {}", g("value")),
                other => other.to_string(),
            }
        }
        _ => g("path"),
    }
}

/// What an approval shows: the command, or the change being made.
pub fn preview(name: &str, a: &Value) -> String {
    let g = |k: &str| a[k].as_str().unwrap_or("");
    let cut = |s: &str| s.chars().take(1500).collect::<String>();
    match name {
        "bash" => cut(g("command")),
        "write" => format!("{}\n{}", g("path"), cut(g("content"))),
        "edit" => {
            let side = |t: &str, m: &str| cut(t).trim_end_matches('\n').lines().map(|l| format!("{m} {l}")).collect::<Vec<_>>().join("\n");
            format!("{}\n{}\n{}", g("path"), side(g("old"), "-"), side(g("new"), "+"))
        }
        "web_fetch" => cut(g("url")),
        "web_search" => cut(g("query")),
        _ => summary(name, a),
    }
}

/// Check that `p` contains no NUL bytes, `..` components, or symlink escapes outside `cwd`.
pub fn inside(cwd: &Path, p: &str) -> bool {
    let p = p.trim();
    if p.contains('\0') || has_parent_dir(p) {
        return false;
    }
    if (p == "~" || p.starts_with("~/"))
        && std::env::var_os("HOME").filter(|h| !h.is_empty()).is_none()
    {
        return false;
    }
    let Some(canon_cwd) = resolve_path(cwd, 0) else {
        return false;
    };
    let full = resolve(cwd, p);
    let Some(canon_full) = resolve_path(&full, 0) else {
        return false;
    };
    canon_full.starts_with(&canon_cwd)
}

/// Return true if `path` targets protected kiln data (`secrets.json`, `USER.md`, or `memory/`).
pub fn is_sensitive_path(path: &Path) -> bool {
    is_sensitive_path_in(path, &crate::store::data_dir())
}

fn is_sensitive_path_in(path: &Path, data_dir: &Path) -> bool {
    let Some(norm_path) = resolve_path(path, 0) else {
        return true;
    };
    let Some(norm_data) = resolve_path(data_dir, 0) else {
        return false;
    };
    let protected = [
        norm_data.join("secrets.json"),
        norm_data.join("USER.md"),
        norm_data.join("memory"),
    ];
    if protected
        .iter()
        .any(|target| norm_path == *target || norm_path.starts_with(target))
    {
        return true;
    }
    norm_path.starts_with(&norm_data)
        && norm_path.file_name().is_some_and(|n| n == "secrets.json")
}

fn has_parent_dir(p: &str) -> bool {
    p.split(['/', '\\']).any(|seg| seg == "..")
        || Path::new(p)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

fn glob_pattern_safe(pat: &str) -> bool {
    let pat = pat.trim();
    !pat.contains('\0')
        && !pat.starts_with('/')
        && pat != "~"
        && !pat.starts_with("~/")
        && !has_parent_dir(pat)
        && !Path::new(pat).components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
}

fn resolve_path(path: &Path, depth: usize) -> Option<PathBuf> {
    if depth > 32 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if path.as_os_str().as_bytes().contains(&0) {
            return None;
        }
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let mut cur = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::Prefix(p) => cur.push(p.as_os_str()),
            std::path::Component::RootDir => cur.push(comp.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                cur.pop();
            }
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                match std::fs::symlink_metadata(&cur) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        let target = std::fs::read_link(&cur).ok()?;
                        let next = if target.is_absolute() {
                            target
                        } else {
                            cur.parent().unwrap_or_else(|| Path::new("/")).join(target)
                        };
                        cur = resolve_path(&next, depth + 1)?;
                    }
                    Ok(_) => {
                        if let Ok(c) = std::fs::canonicalize(&cur) {
                            cur = c;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
        }
    }
    Some(cur)
}

fn resolve(cwd: &Path, p: &str) -> PathBuf {
    let p = p.trim();
    if p == "~" {
        if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return PathBuf::from(h);
        }
    }
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return PathBuf::from(h).join(rest);
        }
    }
    let p = Path::new(p);
    if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) }
}

fn resolve_checked(cwd: &Path, p: &str, data_dir: &Path) -> Result<PathBuf, String> {
    let p = p.trim();
    if p.contains('\0') {
        return Err("invalid path: contains NUL byte".into());
    }
    let path = resolve(cwd, p);
    if is_sensitive_path_in(&path, data_dir) {
        return Err(format!(
            "access denied: {} is a protected kiln path",
            path.display()
        ));
    }
    Ok(path)
}

fn clip(s: String) -> String {
    if s.len() <= CAP {
        return s;
    }
    let mut head = CAP * 2 / 3;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - CAP / 3;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}\n… [{} characters cut] …\n{}", &s[..head], tail - head, &s[tail..])
}

/// Run one tool call (blocking; call from spawn_blocking). Ok = text for the model.
pub fn run(name: &str, a: &Value, cwd: &Path) -> Result<String, String> {
    run_with_data_dir(name, a, cwd, &crate::store::data_dir())
}

fn run_with_data_dir(name: &str, a: &Value, cwd: &Path, data_dir: &Path) -> Result<String, String> {
    let g = |k: &str| a[k].as_str().unwrap_or("");
    match name {
        "read" => {
            let path = resolve_checked(cwd, g("path"), data_dir)?;
            let text = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if text.iter().take(8000).any(|&b| b == 0) {
                return Err(format!("{} looks binary ({} bytes)", path.display(), text.len()));
            }
            let text = String::from_utf8_lossy(&text);
            let from = a["offset"].as_u64().unwrap_or(1).max(1) as usize;
            let limit = a["limit"].as_u64().unwrap_or(2000) as usize;
            let total = text.lines().count();
            let mut out = String::new();
            for (n, l) in text.lines().enumerate().skip(from - 1).take(limit) {
                let l: String = l.chars().take(2000).collect();
                out.push_str(&format!("{:>6}\t{l}\n", n + 1));
            }
            if from - 1 + limit < total {
                out.push_str(&format!("… {} more lines (offset={})\n", total - (from - 1 + limit), from + limit));
            }
            if total == 0 {
                out.push_str("(empty file)");
            }
            Ok(clip(out))
        }
        "write" => {
            let path = resolve_checked(cwd, g("path"), data_dir)?;
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            let content = g("content");
            std::fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(format!("wrote {} ({} lines)", path.display(), content.lines().count()))
        }
        "edit" => {
            let path = resolve_checked(cwd, g("path"), data_dir)?;
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let (old, new) = (g("old"), g("new"));
            if old.is_empty() {
                return Err("old is empty; use write to create a file".into());
            }
            let n = text.matches(old).count();
            if n == 0 {
                return Err(format!("old text not found in {}; read the file and copy it exactly", path.display()));
            }
            let all = a["all"].as_bool().unwrap_or(false);
            if n > 1 && !all {
                return Err(format!("old text appears {n} times in {}; add surrounding lines or set all=true", path.display()));
            }
            let out = if all { text.replace(old, new) } else { text.replacen(old, new, 1) };
            std::fs::write(&path, out).map_err(|e| e.to_string())?;
            Ok(format!("edited {} ({} replacement{})", path.display(), if all { n } else { 1 }, if all && n > 1 { "s" } else { "" }))
        }
        "bash" => {
            let secs = a["timeout"].as_u64().unwrap_or(300).clamp(1, 3600);
            bash(g("command"), cwd, Duration::from_secs(secs))
        }
        "grep" => {
            let path = if g("path").trim().is_empty() {
                resolve_checked(cwd, ".", data_dir)?
            } else {
                resolve_checked(cwd, g("path"), data_dir)?
            };
            let norm_path = resolve_path(&path, 0);
            let norm_data = resolve_path(data_dir, 0);
            if norm_path.is_some() && norm_path == norm_data {
                return Err(format!(
                    "access denied: {} is a protected kiln directory",
                    path.display()
                ));
            }
            let ancestor_of_data = match (&norm_path, &norm_data) {
                (Some(p), Some(d)) => d.starts_with(p) && p != d,
                _ => false,
            };
            let rg = crate::provider::which("rg");
            let mut c = Command::new(if rg { "rg" } else { "grep" });
            if rg {
                c.args(["-n", "--no-heading", "--color=never", "-M", "400"]);
                if a["ignore_case"].as_bool() == Some(true) {
                    c.arg("-i");
                }
                if ancestor_of_data {
                    if let (Some(p), Some(d)) = (&norm_path, &norm_data) {
                        if let Ok(rel) = d.strip_prefix(p) {
                            let rel_s = rel.to_string_lossy();
                            for excl in [
                                format!("!{rel_s}/secrets.json"),
                                format!("!{rel_s}/USER.md"),
                                format!("!{rel_s}/memory/**"),
                            ] {
                                c.args(["-g", &excl]);
                            }
                        }
                    }
                }
                if !g("glob").is_empty() {
                    c.args(["-g", g("glob")]);
                }
                c.arg("-e").arg(g("pattern")).arg(&path);
            } else {
                c.args(["-rnE", "--exclude-dir=.git", "--exclude-dir=node_modules", "--exclude-dir=target"]);
                if ancestor_of_data {
                    c.args(["--exclude=secrets.json", "--exclude=USER.md", "--exclude-dir=memory"]);
                }
                if a["ignore_case"].as_bool() == Some(true) {
                    c.arg("-i");
                }
                if !g("glob").is_empty() {
                    c.arg(format!("--include={}", g("glob")));
                }
                c.arg("-e").arg(g("pattern")).arg(&path);
            }
            let o = c.current_dir(cwd).output().map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&o.stdout).to_string();
            let base = format!("{}/", cwd.display());
            let text = text.replace(&base, "");
            if text.trim().is_empty() {
                let err = String::from_utf8_lossy(&o.stderr);
                return if err.trim().is_empty() { Ok("no matches".into()) } else { Err(err.trim().to_string()) };
            }
            let lines: Vec<&str> = text.lines().collect();
            let mut out = lines.iter().take(400).copied().collect::<Vec<_>>().join("\n");
            if lines.len() > 400 {
                out.push_str(&format!("\n… {} more matches; narrow the pattern or path", lines.len() - 400));
            }
            Ok(clip(out))
        }
        "glob" => {
            let pat = g("pattern").trim();
            if pat.contains('\0') {
                return Err("invalid glob pattern: contains NUL byte".into());
            }
            if pat == "~" || pat.starts_with("~/") {
                return Err("glob pattern cannot start with '~/'".into());
            }
            if has_parent_dir(pat) {
                return Err("glob pattern cannot contain '..'".into());
            }
            let rel_pat = if pat.starts_with('/') {
                let static_end = pat.find(['*', '?']).unwrap_or(pat.len());
                let static_prefix = pat[..static_end].trim_end_matches('/');
                let static_path = if static_prefix.is_empty() {
                    Path::new("/")
                } else {
                    Path::new(static_prefix)
                };
                if is_sensitive_path_in(static_path, data_dir) {
                    return Err(format!("access denied: {} is a protected kiln path", static_path.display()));
                }
                if !inside(cwd, static_path.to_str().unwrap_or("/")) {
                    return Err("glob pattern outside project directory is not allowed".into());
                }
                let Some(canon_cwd) = resolve_path(cwd, 0) else {
                    return Err("invalid project directory".into());
                };
                let Some(canon_static) = resolve_path(static_path, 0) else {
                    return Err("invalid glob path".into());
                };
                let rel_prefix = canon_static
                    .strip_prefix(&canon_cwd)
                    .map_err(|_| "glob pattern outside project directory is not allowed".to_string())?;
                let tail = pat[static_end..].trim_start_matches('/');
                if rel_prefix.as_os_str().is_empty() {
                    tail.to_string()
                } else if tail.is_empty() {
                    rel_prefix.to_string_lossy().into_owned()
                } else {
                    format!("{}/{}", rel_prefix.to_string_lossy(), tail)
                }
            } else {
                let static_end = pat.find(['*', '?']).unwrap_or(pat.len());
                let static_prefix = pat[..static_end].trim_end_matches('/');
                if !static_prefix.is_empty() && is_sensitive_path_in(&cwd.join(static_prefix), data_dir) {
                    return Err("access denied: protected kiln path".into());
                }
                pat.to_string()
            };
            let mut hits: Vec<(std::time::SystemTime, String)> = Vec::new();
            walk(cwd, cwd, &rel_pat, data_dir, &mut hits, 0);
            hits.sort_by(|a, b| b.0.cmp(&a.0));
            if hits.is_empty() {
                return Ok("no files match".into());
            }
            let n = hits.len();
            let mut out: Vec<String> = hits.into_iter().take(300).map(|h| h.1).collect();
            if n > 300 {
                out.push(format!("… {} more", n - 300));
            }
            Ok(out.join("\n"))
        }
        "ls" => {
            let path = if g("path").trim().is_empty() {
                resolve_checked(cwd, ".", data_dir)?
            } else {
                resolve_checked(cwd, g("path"), data_dir)?
            };
            let mut rows: Vec<String> = std::fs::read_dir(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .flatten()
                .filter(|e| !is_sensitive_path_in(&e.path(), data_dir))
                .map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if e.file_type().is_ok_and(|t| t.is_dir()) { format!("{name}/") } else { name }
                })
                .collect();
            rows.sort();
            Ok(if rows.is_empty() { "(empty)".into() } else { rows.join("\n") })
        }
        "web_fetch" => web_fetch(a),
        "web_search" => web_search(a),
        "computer" => computer(a),
        "chrome" => chrome(a),
        _ => Err(format!("unknown tool {name}")),
    }
}

fn computer(a: &Value) -> Result<String, String> {
    match desktop(a)? {
        Desktop::Shot => screenshot(),
        Desktop::Script(s) => osascript(&s),
    }
}

fn chrome(a: &Value) -> Result<String, String> {
    crate::chrome::run(a)
}

enum Desktop {
    Shot,
    Script(String),
}

fn desktop(a: &Value) -> Result<Desktop, String> {
    match a["action"].as_str().unwrap_or("").trim() {
        "screenshot" | "shot" => Ok(Desktop::Shot),
        "click" => {
            let (x, y) = point(a)?;
            Ok(Desktop::Script(format!("tell application \"System Events\" to click at {{{x}, {y}}}")))
        }
        "type" => {
            let text: String = a["text"].as_str().unwrap_or("").chars().take(400).collect();
            if text.is_empty() {
                return Err("type needs text".into());
            }
            Ok(Desktop::Script(format!("tell application \"System Events\" to keystroke {}", as_string(&text))))
        }
        "key" => {
            let key = a["key"].as_str().unwrap_or("").trim().to_ascii_lowercase();
            if key == "space" {
                return Ok(Desktop::Script("tell application \"System Events\" to keystroke \" \"".into()));
            }
            let code = match key.as_str() {
                "return" | "enter" => Some(36),
                "escape" | "esc" => Some(53),
                "tab" => Some(48),
                "up" => Some(126),
                "down" => Some(125),
                "left" => Some(123),
                "right" => Some(124),
                "delete" | "backspace" => Some(51),
                _ => None,
            };
            if let Some(c) = code {
                return Ok(Desktop::Script(format!("tell application \"System Events\" to key code {c}")));
            }
            let mut chars = key.chars();
            let Some(ch) = chars.next() else { return Err("key needs a name or one character".into()) };
            if chars.next().is_some() || !ch.is_ascii() {
                return Err("key is return, escape, tab, arrows, delete, space, or one character".into());
            }
            Ok(Desktop::Script(format!("tell application \"System Events\" to keystroke {}", as_string(&ch.to_string()))))
        }
        "scroll" => {
            let dy = a["dy"].as_i64().unwrap_or(0);
            if dy == 0 {
                return Err("scroll needs dy (positive is down)".into());
            }
            let code = if dy > 0 { 121 } else { 116 };
            let n = dy.unsigned_abs().clamp(1, 5);
            Ok(Desktop::Script(format!("tell application \"System Events\"\nrepeat {n} times\nkey code {code}\nend repeat\nend tell")))
        }
        _ => Err("action is screenshot, click, type, key, or scroll".into()),
    }
}

fn point(a: &Value) -> Result<(i64, i64), String> {
    let n = |k: &str| a[k].as_f64().filter(|n| n.is_finite()).map(|n| n.round() as i64);
    match (n("x"), n("y")) {
        (Some(x), Some(y)) if (0..=10_000).contains(&x) && (0..=10_000).contains(&y) => Ok((x, y)),
        _ => Err("click needs x and y".into()),
    }
}

fn as_string(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' | '\"' => {
                o.push('\\');
                o.push(c);
            }
            c if c.is_control() => o.push(' '),
            c => o.push(c),
        }
    }
    o.push('\"');
    o
}

fn osascript(source: &str) -> Result<String, String> {
    let out = Command::new("osascript").arg("-e").arg(source).output().map_err(|e| format!("osascript: {e}"))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() {
        let s = text(&out.stdout);
        Ok(if s.is_empty() { "ok".into() } else { s })
    } else {
        let err = text(&out.stderr);
        Err(if err.is_empty() { "osascript failed".into() } else { err })
    }
}

fn screenshot() -> Result<String, String> {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let path = std::env::temp_dir().join(format!("kiln-screen-{ms}.png"));
    let out = Command::new("screencapture").arg("-x").arg("-t").arg("png").arg(&path).output().map_err(|e| format!("screencapture: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { "screencapture failed".into() } else { err });
    }
    Ok(format!("screenshot {}", path.display()))
}

fn walk(root: &Path, dir: &Path, pat: &str, data_dir: &Path, hits: &mut Vec<(std::time::SystemTime, String)>, depth: usize) {
    if depth > 24 || hits.len() > 5000 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if matches!(name.as_str(), ".git" | "node_modules" | "target" | ".venv" | "__pycache__") {
            continue;
        }
        let p = e.path();
        if is_sensitive_path_in(&p, data_dir) {
            continue;
        }
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk(root, &p, pat, data_dir, hits, depth + 1);
        } else if glob_match(pat, &rel) || (!pat.contains('/') && glob_match(pat, &name)) {
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            hits.push((t, rel));
        }
    }
}

/// Glob with `*` (within a segment), `**` (any segments) and `?`.
pub fn glob_match(pat: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        if p.is_empty() {
            return s.is_empty();
        }
        if p.starts_with(b"**") {
            let rest = if p.get(2) == Some(&b'/') { &p[3..] } else { &p[2..] };
            return (0..=s.len()).any(|i| (i == 0 || s[i - 1] == b'/') && go(rest, &s[i..])) || go(rest, s);
        }
        match p[0] {
            b'*' => (0..=s.len()).take_while(|&i| i == 0 || s[i - 1] != b'/').any(|i| go(&p[1..], &s[i..])),
            b'?' => !s.is_empty() && s[0] != b'/' && go(&p[1..], &s[1..]),
            c => !s.is_empty() && s[0] == c && go(&p[1..], &s[1..]),
        }
    }
    go(pat.as_bytes(), s.as_bytes())
}

/// Cancellable handle for a running `bash` process group.
#[derive(Default)]
pub struct BashCancel {
    cancelled: AtomicBool,
    pgid: Mutex<i32>,
}

impl BashCancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mark cancelled and immediately kill the child's process group (`-pgid`) if spawned.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let pgid = self.pgid.lock().unwrap_or_else(|e| e.into_inner());
        if *pgid > 0 {
            unsafe { libc_kill(-*pgid, 9) };
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub fn pgid(&self) -> Option<i32> {
        let p = *self.pgid.lock().unwrap_or_else(|e| e.into_inner());
        (p > 0).then_some(p)
    }

    fn set_pgid(&self, pgid: i32) {
        let mut g = self.pgid.lock().unwrap_or_else(|e| e.into_inner());
        *g = pgid;
        if self.is_cancelled() && pgid > 0 {
            unsafe { libc_kill(-pgid, 9) };
        }
    }

    fn clear_pgid(&self) {
        let mut g = self.pgid.lock().unwrap_or_else(|e| e.into_inner());
        *g = 0;
    }
}

/// Append `chunk` to `buf`, keeping only the tail within `cap` bytes on UTF-8/line boundaries.
pub fn append_tailed(buf: &mut String, chunk: &str, cap: usize) {
    if cap == 0 {
        buf.clear();
        return;
    }
    buf.push_str(chunk);
    if buf.len() <= cap {
        return;
    }
    let mut start = buf.len() - cap;
    while start < buf.len() && !buf.is_char_boundary(start) {
        start += 1;
    }
    if let Some(nl) = buf[start..].find('\n') {
        if start + nl + 1 < buf.len() {
            start += nl + 1;
        }
    }
    buf.drain(..start);
}

struct OutputBuf {
    head: String,
    tail: String,
    cut: usize,
    overflowed: bool,
}

impl OutputBuf {
    fn new() -> Self {
        Self { head: String::new(), tail: String::new(), cut: 0, overflowed: false }
    }

    fn push(&mut self, chunk: &str) {
        let head_cap = CAP * 2 / 3;
        let tail_cap = CAP / 3;
        if !self.overflowed {
            self.head.push_str(chunk);
            if self.head.len() > CAP {
                self.overflowed = true;
                let mut split = head_cap.min(self.head.len());
                while split > 0 && !self.head.is_char_boundary(split) {
                    split -= 1;
                }
                self.tail = self.head[split..].to_string();
                self.head.truncate(split);
                self.trim_tail(tail_cap);
            }
        } else {
            self.tail.push_str(chunk);
            self.trim_tail(tail_cap);
        }
    }

    fn trim_tail(&mut self, tail_cap: usize) {
        if self.tail.len() <= tail_cap {
            return;
        }
        let mut drop_to = self.tail.len() - tail_cap;
        while drop_to < self.tail.len() && !self.tail.is_char_boundary(drop_to) {
            drop_to += 1;
        }
        self.cut += drop_to;
        self.tail.drain(..drop_to);
    }

    fn finish(self) -> String {
        if !self.overflowed {
            self.head.trim_end().to_string()
        } else {
            let tail = self.tail.trim_end();
            format!("{}\n… [{} characters cut] …\n{}", self.head, self.cut, tail)
        }
    }
}

fn spawn_reader<R: std::io::Read + Send + 'static>(
    mut r: R,
    tx: std::sync::mpsc::Sender<String>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match r.read(&mut buf) {
                Ok(0) => {
                    if !pending.is_empty() {
                        let s = String::from_utf8_lossy(&pending).into_owned();
                        let _ = tx.send(s);
                    }
                    break;
                }
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    let valid_len = match std::str::from_utf8(&pending) {
                        Ok(_) => pending.len(),
                        Err(e) if e.error_len().is_none() => e.valid_up_to(),
                        Err(_) => pending.len(),
                    };
                    if valid_len > 0 {
                        let chunk = if valid_len == pending.len() {
                            let s = String::from_utf8_lossy(&pending).into_owned();
                            pending.clear();
                            s
                        } else {
                            let s = String::from_utf8_lossy(&pending[..valid_len]).into_owned();
                            pending.drain(..valid_len);
                            s
                        };
                        if !chunk.is_empty() && tx.send(chunk).is_err() {
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if !pending.is_empty() {
                        let s = String::from_utf8_lossy(&pending).into_owned();
                        let _ = tx.send(s);
                    }
                    break;
                }
            }
        }
    })
}

pub fn bash(cmd: &str, cwd: &Path, limit: Duration) -> Result<String, String> {
    bash_streaming(cmd, cwd, limit, None, |_| {})
}

/// Run `bash -lc <cmd>` in its own process group, streaming merged stdout/stderr chunks to
/// `on_chunk` as they arrive and killing `-pgid` on timeout or `cancel`.
pub fn bash_streaming(
    cmd: &str,
    cwd: &Path,
    limit: Duration,
    cancel: Option<&BashCancel>,
    mut on_chunk: impl FnMut(&str),
) -> Result<String, String> {
    use std::os::unix::process::CommandExt;
    use std::sync::mpsc::RecvTimeoutError;

    if cancel.is_some_and(BashCancel::is_cancelled) {
        return Ok("exit killed\n[cancelled]".into());
    }

    let mut child = Command::new("bash")
        .arg("-lc")
        .arg(cmd)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let pgid = child.id() as i32;
    if let Some(c) = cancel {
        c.set_pgid(pgid);
    }

    let (so, se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let r1 = spawn_reader(so, tx.clone());
    let r2 = spawn_reader(se, tx);

    let start = std::time::Instant::now();
    let mut out_buf = OutputBuf::new();
    let mut timed_out = false;
    let mut cancelled = false;
    let mut pipes_closed = false;

    let status = loop {
        if !pipes_closed {
            match rx.recv_timeout(Duration::from_millis(15)) {
                Ok(chunk) => {
                    out_buf.push(&chunk);
                    on_chunk(&chunk);
                    for _ in 0..16 {
                        match rx.try_recv() {
                            Ok(more) => {
                                out_buf.push(&more);
                                on_chunk(&more);
                            }
                            Err(_) => break,
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    pipes_closed = true;
                }
            }
        }
        if cancel.is_some_and(BashCancel::is_cancelled) {
            cancelled = true;
            unsafe { libc_kill(-pgid, 9) };
            let waited = child.wait().ok();
            if let Some(c) = cancel {
                c.clear_pgid();
            }
            break waited;
        }
        if start.elapsed() > limit {
            timed_out = true;
            unsafe { libc_kill(-pgid, 9) };
            let waited = child.wait().ok();
            if let Some(c) = cancel {
                c.clear_pgid();
            }
            break waited;
        }
        match child.try_wait() {
            Ok(Some(s)) => {
                if !pipes_closed {
                    // Kill anything the command left behind in its group, so readers see EOF.
                    unsafe { libc_kill(-pgid, 9) };
                }
                if let Some(c) = cancel {
                    c.clear_pgid();
                }
                break Some(s);
            }
            Ok(None) => {
                if pipes_closed {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Err(_) => {
                if !pipes_closed {
                    unsafe { libc_kill(-pgid, 9) };
                }
                if let Some(c) = cancel {
                    c.clear_pgid();
                }
                break None;
            }
        }
    };

    if let Some(c) = cancel {
        c.clear_pgid();
    }
    while let Ok(chunk) = rx.recv() {
        out_buf.push(&chunk);
        on_chunk(&chunk);
    }
    let _ = r1.join();
    let _ = r2.join();

    let code = status.and_then(|s| s.code()).map(|c| c.to_string()).unwrap_or_else(|| "killed".into());
    let mut text = out_buf.finish();
    if timed_out {
        text.push_str(&format!("\n[timed out after {}s and was killed]", limit.as_secs()));
    } else if cancelled {
        text.push_str("\n[cancelled]");
    }
    Ok(format!("exit {code}\n{text}").trim_end().to_string())
}

unsafe extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

const WEB_MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone)]
struct ParsedUrl {
    url: String,
    scheme: String,
    host: String,
    is_ipv6: bool,
    port: u16,
    tail: String,
}

impl ParsedUrl {
    fn origin(&self) -> String {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        let host_fmt = if self.is_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default_port {
            format!("{}://{host_fmt}", self.scheme)
        } else {
            format!("{}://{host_fmt}:{}", self.scheme, self.port)
        }
    }

    fn path(&self) -> &str {
        self.tail.split(['?', '#']).next().unwrap_or("")
    }
}

fn is_global_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    if o[0] == 0 // 0.0.0.0/8 (unspecified / "this network")
        || ip.is_loopback() // 127.0.0.0/8
        || ip.is_private() // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local() // 169.254.0.0/16 (cloud metadata)
        || ip.is_multicast() // 224.0.0.0/4
        || ip.is_broadcast() // 255.255.255.255
        || (o[0] == 100 && (64..=127).contains(&o[1])) // 100.64.0.0/10 (CGNAT)
        || o[0] >= 240
    {
        return false;
    }
    true
}

fn is_global_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_global_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_global_ipv4(v4);
            }
            if let Some(v4) = v6.to_ipv4() {
                return is_global_ipv4(v4);
            }
            let s = v6.segments();
            // NAT64 well-known prefix 64:ff9b::/96
            if s[0] == 0x0064 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                let v4 = std::net::Ipv4Addr::from(((s[6] as u32) << 16) | (s[7] as u32));
                return is_global_ipv4(v4);
            }
            !v6.is_unspecified()
                && !v6.is_loopback()
                && !v6.is_multicast()
                && (s[0] & 0xfe00) != 0xfc00 // fc00::/7 (unique local)
                && (s[0] & 0xffc0) != 0xfe80 // fe80::/10 (link-local)
        }
    }
}

fn is_allowed_ip(ip: std::net::IpAddr, allow_local: bool) -> bool {
    if allow_local && ip == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) {
        return true;
    }
    is_global_ip(ip)
}

fn is_obfuscated_ipv4_host(host: &str) -> bool {
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return false;
    }
    let last = host.rsplit('.').next().unwrap_or("");
    !last.is_empty()
        && (last.bytes().all(|b| b.is_ascii_digit())
            || last.strip_prefix("0x").is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit())))
}

fn parse_url(raw: &str, allow_local: bool) -> Result<ParsedUrl, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("url is required".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid url: contains whitespace or control characters".into());
    }
    let (scheme, default_port, rest) = if url.len() >= 7 && url[..7].eq_ignore_ascii_case("http://") {
        ("http".to_string(), 80u16, &url[7..])
    } else if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        ("https".to_string(), 443u16, &url[8..])
    } else {
        return Err("invalid url: only http:// and https:// schemes are allowed".into());
    };
    let (authority, tail) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err("invalid url: missing host".into());
    }
    if authority.contains('@') {
        return Err("invalid url: userinfo is not allowed".into());
    }

    let (host, is_ipv6, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some(close) = after_open.find(']') else {
            return Err("invalid url: unclosed IPv6 bracket".into());
        };
        let inner = &after_open[..close];
        let after = &after_open[close + 1..];
        if inner.is_empty() || inner.contains('%') {
            return Err("invalid url: invalid IPv6 host".into());
        }
        let v6: std::net::Ipv6Addr = inner
            .parse()
            .map_err(|_| "invalid url: malformed IPv6 address".to_string())?;
        let port = if after.is_empty() {
            default_port
        } else if let Some(p_str) = after.strip_prefix(':') {
            let p: u16 = p_str
                .parse()
                .map_err(|_| "invalid url: invalid port".to_string())?;
            if p == 0 {
                return Err("invalid url: port 0 is not allowed".into());
            }
            p
        } else {
            return Err("invalid url: unexpected characters after IPv6 host".into());
        };
        if !is_allowed_ip(std::net::IpAddr::V6(v6), allow_local) {
            return Err(format!("blocked non-global IPv6 address [{v6}]"));
        }
        (v6.to_string(), true, port)
    } else {
        if authority.contains(['[', ']']) {
            return Err("invalid url: malformed host brackets".into());
        }
        let mut parts = authority.split(':');
        let raw_host = parts.next().unwrap_or("");
        let port = match (parts.next(), parts.next()) {
            (None, _) => default_port,
            (Some(p_str), None) => {
                if raw_host.is_empty() || p_str.is_empty() {
                    return Err("invalid url: missing host or port".into());
                }
                let p: u16 = p_str
                    .parse()
                    .map_err(|_| "invalid url: invalid port".to_string())?;
                if p == 0 {
                    return Err("invalid url: port 0 is not allowed".into());
                }
                p
            }
            (Some(_), Some(_)) => {
                return Err("invalid url: IPv6 addresses must be bracketed".into());
            }
        };
        let clean_host = raw_host.trim_end_matches('.').to_ascii_lowercase();
        if clean_host.is_empty() || clean_host.contains(['%', '\\']) {
            return Err("invalid url: missing or invalid host".into());
        }
        if clean_host == "localhost"
            || clean_host.ends_with(".localhost")
            || clean_host.ends_with(".local")
            || clean_host.ends_with(".internal")
        {
            return Err(format!("blocked local/internal host {clean_host}"));
        }
        if is_obfuscated_ipv4_host(&clean_host) {
            return Err(format!("blocked non-standard numeric host {clean_host}"));
        }
        if let Ok(v4) = clean_host.parse::<std::net::Ipv4Addr>() {
            if !is_allowed_ip(std::net::IpAddr::V4(v4), allow_local) {
                return Err(format!("blocked non-global IPv4 address {v4}"));
            }
        }
        (clean_host, false, port)
    };

    Ok(ParsedUrl {
        url: url.to_string(),
        scheme,
        host,
        is_ipv6,
        port,
        tail: tail.to_string(),
    })
}

/// Allow only http:// and https:// URLs targeting non-local, global hosts/IPs.
fn validate_url(raw: &str) -> Result<String, String> {
    parse_url(raw, false).map(|p| p.url)
}

pub(crate) fn resolve_public_url(raw: &str) -> Result<String, String> {
    let parsed = parse_url(raw, false)?;
    resolve_global_ips(&parsed, false)?;
    Ok(parsed.url)
}

fn resolve_global_ips(parsed: &ParsedUrl, allow_local: bool) -> Result<Vec<std::net::IpAddr>, String> {
    use std::net::{IpAddr, ToSocketAddrs};
    if let Ok(ip) = parsed.host.parse::<IpAddr>() {
        if !is_allowed_ip(ip, allow_local) {
            return Err(format!("blocked non-global address {ip}"));
        }
        return Ok(vec![ip]);
    }
    let addrs = (parsed.host.as_str(), parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("failed to resolve {}: {e}", parsed.host))?;
    let mut ips = Vec::new();
    for addr in addrs {
        let ip = addr.ip();
        if !is_allowed_ip(ip, allow_local) {
            return Err(format!("blocked non-global resolved address {ip} for {}", parsed.host));
        }
        if !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    if ips.is_empty() {
        return Err(format!("failed to resolve {}: no addresses returned", parsed.host));
    }
    Ok(ips)
}

fn resolve_redirect_url(base: &ParsedUrl, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.is_empty() {
        return Err("empty redirect Location".into());
    }
    if (loc.len() >= 7 && loc[..7].eq_ignore_ascii_case("http://"))
        || (loc.len() >= 8 && loc[..8].eq_ignore_ascii_case("https://"))
    {
        return Ok(loc.to_string());
    }
    if loc.contains("://") || loc.to_ascii_lowercase().starts_with("javascript:") || loc.to_ascii_lowercase().starts_with("data:") {
        return Ok(loc.to_string());
    }
    if let Some(rest) = loc.strip_prefix("//") {
        return Ok(format!("{}://{rest}", base.scheme));
    }
    if loc.starts_with('/') {
        return Ok(format!("{}{loc}", base.origin()));
    }
    if loc.starts_with('?') {
        let p = if base.path().is_empty() { "/" } else { base.path() };
        return Ok(format!("{}{p}{loc}", base.origin()));
    }
    if loc.starts_with('#') {
        let base_no_frag = base.url.split('#').next().unwrap_or(&base.url);
        return Ok(format!("{base_no_frag}{loc}"));
    }
    let p = base.path();
    let dir = match p.rfind('/') {
        Some(idx) => &p[..=idx],
        None => "/",
    };
    Ok(format!("{}{dir}{loc}", base.origin()))
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n");
    let lf = buf.windows(2).position(|w| w == b"\n\n");
    match (crlf, lf) {
        (Some(a), Some(b)) => Some(if a <= b { (a, a + 4) } else { (b, b + 2) }),
        (Some(a), None) => Some((a, a + 4)),
        (None, Some(b)) => Some((b, b + 2)),
        (None, None) => None,
    }
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, Option<String>, &[u8]), String> {
    let mut rest = raw;
    loop {
        let Some((hdr_end, body_start)) = find_header_end(rest) else {
            return Err("malformed HTTP response: missing header terminator".into());
        };
        let hdr_text = String::from_utf8_lossy(&rest[..hdr_end]);
        let mut lines = hdr_text.lines();
        let status_line = lines.next().unwrap_or("").trim();
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;
        let mut location = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("location") {
                    location = Some(v.trim().to_string());
                }
            }
        }
        let body = &rest[body_start..];
        if (100..200).contains(&code) && body.starts_with(b"HTTP/") {
            rest = body;
            continue;
        }
        return Ok((code, location, body));
    }
}

/// Fetch a URL via `curl` with pinned DNS resolution, manual redirect checks, and size bounds.
fn curl_get(url: &str) -> Result<(Vec<u8>, bool), String> {
    curl_get_inner(url, false)
}

fn curl_get_inner(initial_url: &str, allow_local: bool) -> Result<(Vec<u8>, bool), String> {
    use std::io::Read;
    use std::process::Stdio;

    const MAX_HEADER_BYTES: usize = 64 * 1024;
    let read_cap = WEB_MAX_BYTES + MAX_HEADER_BYTES;
    let max_filesize = (WEB_MAX_BYTES * 5).to_string();
    let mut current_url = initial_url.to_string();

    for hop in 0..=WEB_MAX_REDIRECTS {
        let parsed = parse_url(&current_url, allow_local)?;
        let ips = resolve_global_ips(&parsed, allow_local)?;

        let mut cmd = Command::new("curl");
        cmd.args([
            "-q",
            "-sS",
            "-i",
            "--noproxy",
            "*",
            "--globoff",
            "--proto",
            "=http,https",
            "--connect-timeout",
            "10",
            "--max-time",
            "30",
            "--max-filesize",
            &max_filesize,
            "-A",
            WEB_USER_AGENT,
        ]);
        if !parsed.is_ipv6 {
            let addr_list = ips
                .iter()
                .map(|ip| match ip {
                    std::net::IpAddr::V6(v6) => format!("[{v6}]"),
                    std::net::IpAddr::V4(v4) => v4.to_string(),
                })
                .collect::<Vec<_>>()
                .join(",");
            let resolve_entry = format!("{}:{}:{addr_list}", parsed.host, parsed.port);
            cmd.args(["--resolve", &resolve_entry]);
        }
        cmd.args(["--", &parsed.url])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| format!("failed to run curl: {e}"))?;
        let mut so = child.stdout.take().unwrap();
        let mut se = child.stderr.take().unwrap();
        let err_reader = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = se.read_to_end(&mut b);
            b
        });
        let mut out = Vec::new();
        let _ = (&mut so).take(read_cap as u64 + 1).read_to_end(&mut out);
        drop(so);
        let hit_read_cap = out.len() > read_cap;
        if hit_read_cap {
            out.truncate(read_cap);
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| format!("failed waiting for curl: {e}"))?;
        let err_bytes = err_reader.join().unwrap_or_default();
        if !hit_read_cap && !status.success() {
            let err = String::from_utf8_lossy(&err_bytes).trim().to_string();
            if err.is_empty() {
                return Err(format!(
                    "curl failed (exit {})",
                    status.code().map_or_else(|| "unknown".into(), |c| c.to_string())
                ));
            }
            return Err(err);
        }

        let (code, location, body) = parse_http_response(&out)?;
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            if hop >= WEB_MAX_REDIRECTS {
                return Err(format!("too many redirects (max {WEB_MAX_REDIRECTS})"));
            }
            let loc = location.ok_or_else(|| format!("redirect {code} missing Location header"))?;
            current_url = resolve_redirect_url(&parsed, &loc)?;
            continue;
        }
        if code >= 400 {
            return Err(format!("HTTP error {code}"));
        }
        let truncated = hit_read_cap || body.len() > WEB_MAX_BYTES;
        let len = body.len().min(WEB_MAX_BYTES);
        return Ok((body[..len].to_vec(), truncated));
    }

    Err(format!("too many redirects (max {WEB_MAX_REDIRECTS})"))
}

pub(crate) fn web_fetch(a: &Value) -> Result<String, String> {
    web_fetch_inner(a, false)
}

#[cfg(test)]
fn web_fetch_allow_local(a: &Value) -> Result<String, String> {
    web_fetch_inner(a, true)
}

fn web_fetch_inner(a: &Value, allow_local: bool) -> Result<String, String> {
    let url = parse_url(a["url"].as_str().unwrap_or(""), allow_local)?.url;
    let raw = a["raw"].as_bool().unwrap_or(false);
    let max_chars = a["max_chars"].as_u64().map(|n| (n as usize).max(1));
    let (bytes, truncated_bytes) = curl_get_inner(&url, allow_local).map_err(|e| format!("web_fetch failed: {e}"))?;
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Err(format!("response looks binary ({} bytes)", bytes.len()));
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    let mut text = if !raw && looks_like_html(&body) { html_to_text(&body) } else { body };
    if truncated_bytes {
        text.push_str("\n… [response exceeded size cap and was truncated]");
    }
    Ok(apply_limit(text, max_chars))
}

fn apply_limit(text: String, max_chars: Option<usize>) -> String {
    let Some(limit) = max_chars else {
        return clip(text);
    };
    let total = text.chars().count();
    if total <= limit {
        return clip(text);
    }
    let end = text.char_indices().nth(limit).map(|(i, _)| i).unwrap_or(text.len());
    clip(format!("{}\n… [{} characters cut]", &text[..end], total - limit))
}

fn looks_like_html(s: &str) -> bool {
    let head: String = s.chars().take(1024).collect();
    let lower = head.trim_start().to_ascii_lowercase();
    lower.starts_with("<!doctype html")
        || lower.starts_with("<html")
        || ["<head", "<body", "<div", "<p>", "<p ", "<script", "<style", "<h1", "<h2", "<article", "<main", "<table", "<ul", "<ol", "<section", "<span", "<a "]
            .iter()
            .any(|tag| lower.contains(tag))
}

fn find_tag_end(b: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    let mut quote: Option<u8> = None;
    while j < b.len() {
        match (quote, b[j]) {
            (Some(q), c) if c == q => quote = None,
            (None, c @ (b'"' | b'\'')) => quote = Some(c),
            (None, b'>') => return Some(j),
            _ => {}
        }
        j += 1;
    }
    None
}

fn skip_until_close(b: &[u8], from: usize, tag_name: &str) -> usize {
    let pat = format!("</{tag_name}");
    let pat_bytes = pat.as_bytes();
    let mut k = from;
    while k + pat_bytes.len() <= b.len() {
        if b[k] == b'<' && b[k..k + pat_bytes.len()].eq_ignore_ascii_case(pat_bytes) {
            let after = k + pat_bytes.len();
            if after == b.len() || b[after] == b'>' || b[after].is_ascii_whitespace() {
                let mut end = after;
                while end < b.len() && b[end] != b'>' {
                    end += 1;
                }
                return (end + 1).min(b.len());
            }
        }
        k += 1;
    }
    b.len()
}

fn decode_entity(ent: &str) -> Option<String> {
    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    if let Some(dec) = ent.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code).map(|c| c.to_string());
    }
    let s = match ent {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "ndash" => "–",
        "mdash" => "—",
        "hellip" => "…",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "bull" => "•",
        "middot" => "·",
        _ => return None,
    };
    Some(s.to_string())
}

fn decode_entities(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'&' {
            if let Some(rel) = b[i + 1..].iter().take(12).position(|&c| c == b';') {
                let semi = i + 1 + rel;
                let inner = &s[i + 1..semi];
                if !inner.is_empty() && !inner.chars().any(|c| c.is_whitespace() || c == '<' || c == '&') {
                    if let Some(dec) = decode_entity(inner) {
                        out.push_str(&dec);
                        i = semi + 1;
                        continue;
                    }
                }
            }
            out.push('&');
            i += 1;
        } else {
            let start = i;
            while i < b.len() && b[i] != b'&' {
                i += 1;
            }
            out.push_str(&s[start..i]);
        }
    }
    out
}

/// Strip scripts, styles, comments, and tags from HTML into readable plain text.
pub fn html_to_text(html: &str) -> String {
    let b = html.as_bytes();
    let mut raw = String::with_capacity(html.len() / 2);
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'<' {
            if b[i..].starts_with(b"<!--") {
                i = b[i + 4..]
                    .windows(3)
                    .position(|w| w == b"-->")
                    .map_or(b.len(), |p| i + 4 + p + 3);
                continue;
            }
            if i + 1 < b.len() && (b[i + 1].is_ascii_alphabetic() || matches!(b[i + 1], b'/' | b'!' | b'?')) {
                let Some(end) = find_tag_end(b, i) else {
                    break;
                };
                let inner = &b[i + 1..end];
                let is_close = inner.first() == Some(&b'/');
                let name_start = usize::from(is_close);
                let name_end = inner[name_start..]
                    .iter()
                    .position(|c| !c.is_ascii_alphanumeric())
                    .map_or(inner.len(), |p| name_start + p);
                let tag = std::str::from_utf8(&inner[name_start..name_end]).unwrap_or("").to_ascii_lowercase();
                if !is_close && matches!(tag.as_str(), "script" | "style" | "noscript" | "svg") && inner.last() != Some(&b'/') {
                    i = skip_until_close(b, end + 1, &tag);
                    continue;
                }
                let at_line_start = raw.rsplit('\n').next().is_some_and(|l| l.trim().is_empty());
                match tag.as_str() {
                    "br" | "hr" => raw.push('\n'),
                    "li" if !is_close => {
                        if !raw.is_empty() && !at_line_start {
                            raw.push('\n');
                        }
                        raw.push_str("- ");
                    }
                    "li" => {}
                    "td" | "th" if !is_close => raw.push(' '),
                    "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre" | "ul" | "ol" | "table" => {
                        if !is_close {
                            if !raw.is_empty() && !raw.ends_with("\n\n") {
                                if at_line_start {
                                    raw.push('\n');
                                } else {
                                    raw.push_str("\n\n");
                                }
                            }
                        } else if !at_line_start {
                            raw.push('\n');
                        }
                    }
                    "div" | "section" | "article" | "header" | "footer" | "nav" | "main" | "aside" | "tr" | "dt" | "dd" | "title" | "figure" | "figcaption" => {
                        if !raw.is_empty() && !at_line_start {
                            raw.push('\n');
                        }
                    }
                    _ => {}
                }
                i = end + 1;
                continue;
            }
            raw.push('<');
            i += 1;
        } else if b[i] == b'&' {
            if let Some(rel) = b[i + 1..].iter().take(12).position(|&c| c == b';') {
                let semi = i + 1 + rel;
                let inner = &html[i + 1..semi];
                if !inner.is_empty() && !inner.chars().any(|c| c.is_whitespace() || c == '<' || c == '&') {
                    if let Some(dec) = decode_entity(inner) {
                        raw.push_str(&dec);
                        i = semi + 1;
                        continue;
                    }
                }
            }
            raw.push('&');
            i += 1;
        } else {
            let start = i;
            while i < b.len() && b[i] != b'<' && b[i] != b'&' {
                i += 1;
            }
            raw.push_str(&html[start..i]);
        }
    }

    let mut lines = Vec::new();
    let mut prev_blank = true;
    for line in raw.split('\n') {
        let cleaned = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            if !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(cleaned);
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

#[derive(Debug, PartialEq)]
struct SearchResult {
    title: String,
    url: String,
    snippet: String,
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        } else if b[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn attr_value(attrs: &str, key: &str) -> Option<String> {
    let b = attrs.as_bytes();
    let key_b = key.as_bytes();
    let mut i = 0;
    while i + key_b.len() < b.len() {
        let boundary = i == 0 || b[i - 1].is_ascii_whitespace();
        if boundary && b[i..i + key_b.len()].eq_ignore_ascii_case(key_b) {
            let mut j = i + key_b.len();
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && b[j] == b'=' {
                j += 1;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= b.len() {
                    return None;
                }
                let raw = if b[j] == b'"' || b[j] == b'\'' {
                    let q = b[j];
                    let start = j + 1;
                    let end = b[start..].iter().position(|&c| c == q).map_or(b.len(), |p| start + p);
                    &attrs[start..end]
                } else {
                    let start = j;
                    let end = b[start..].iter().position(|c| c.is_ascii_whitespace()).map_or(b.len(), |p| start + p);
                    &attrs[start..end]
                };
                return Some(decode_entities(raw));
            }
        }
        i += 1;
    }
    None
}

fn has_class(attrs: &str, target: &str) -> bool {
    attr_value(attrs, "class").is_some_and(|c| c.split_ascii_whitespace().any(|tok| tok == target))
}

fn unwrap_ddg_url(href: &str) -> Option<String> {
    let trimmed = href.trim();
    let normalized = if trimmed.starts_with("//") { format!("https:{trimmed}") } else { trimmed.to_string() };
    if normalized.contains("duckduckgo.com/y.js") || normalized.contains("ad_domain=") {
        return None;
    }
    let resolved = if let Some(pos) = normalized.find("?uddg=").or_else(|| normalized.find("&uddg=")) {
        let rest = &normalized[pos + 6..];
        let val = rest.split('&').next().unwrap_or("");
        url_decode(val)
    } else {
        normalized
    };
    validate_url(&resolved).ok()
}

fn extract_element_inner<'a>(html: &'a str, open_end: usize, tag: &str) -> (String, usize) {
    let b = html.as_bytes();
    let mut i = open_end + 1;
    let mut depth = 1usize;
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    while i < b.len() {
        if b[i] == b'<' {
            if b[i..].len() >= close_pat.len() && b[i..i + close_pat.len()].eq_ignore_ascii_case(close_pat.as_bytes()) {
                let after = i + close_pat.len();
                if after == b.len() || b[after] == b'>' || b[after].is_ascii_whitespace() {
                    depth -= 1;
                    let end = find_tag_end(b, i).map_or(b.len(), |e| e + 1);
                    if depth == 0 {
                        return (html[open_end + 1..i].to_string(), end);
                    }
                    i = end;
                    continue;
                }
            } else if b[i..].len() >= open_pat.len() && b[i..i + open_pat.len()].eq_ignore_ascii_case(open_pat.as_bytes()) {
                let after = i + open_pat.len();
                if after < b.len() && (b[after] == b'>' || b[after].is_ascii_whitespace()) {
                    if let Some(end) = find_tag_end(b, i) {
                        if b[end - 1] != b'/' {
                            depth += 1;
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    (html[open_end + 1..].to_string(), b.len())
}

fn collapse_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_ddg_html(html: &str, limit: usize) -> Vec<SearchResult> {
    let b = html.as_bytes();
    let mut results: Vec<SearchResult> = Vec::new();
    let mut in_ad = false;
    let mut expect_snippet = false;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"<!--") {
            i = b[i + 4..].windows(3).position(|w| w == b"-->").map_or(b.len(), |p| i + 4 + p + 3);
            continue;
        }
        let Some(end) = find_tag_end(b, i) else { break };
        let inner = &html[i + 1..end];
        let trimmed = inner.trim_start();
        if trimmed.starts_with('/') {
            i = end + 1;
            continue;
        }
        let name_end = trimmed.bytes().position(|c| !c.is_ascii_alphanumeric()).unwrap_or(trimmed.len());
        let tag = trimmed[..name_end].to_ascii_lowercase();
        let attrs = &trimmed[name_end..];

        if matches!(tag.as_str(), "script" | "style" | "noscript") && !inner.ends_with('/') {
            i = skip_until_close(b, end + 1, &tag);
            continue;
        }
        if tag == "div" {
            if has_class(attrs, "result--ad") {
                in_ad = true;
                expect_snippet = false;
                i = end + 1;
                continue;
            }
            if has_class(attrs, "result") || has_class(attrs, "web-result") {
                in_ad = false;
                expect_snippet = false;
            }
        }
        if tag == "a" && has_class(attrs, "result__a") {
            if results.len() >= limit {
                break;
            }
            if !in_ad {
                if let Some(href) = attr_value(attrs, "href").and_then(|h| unwrap_ddg_url(&h)) {
                    let (title_html, next) = extract_element_inner(html, end, "a");
                    let title = collapse_line(&html_to_text(&title_html));
                    if !title.is_empty() {
                        results.push(SearchResult { title, url: href, snippet: String::new() });
                        expect_snippet = true;
                    }
                    i = next;
                    continue;
                }
            }
        } else if matches!(tag.as_str(), "a" | "div") && has_class(attrs, "result__snippet") {
            if !in_ad && expect_snippet {
                let (snip_html, next) = extract_element_inner(html, end, &tag);
                if let Some(last) = results.last_mut() {
                    last.snippet = collapse_line(&html_to_text(&snip_html));
                }
                expect_snippet = false;
                i = next;
                if results.len() >= limit {
                    break;
                }
                continue;
            }
        }
        i = end + 1;
    }
    results
}

pub(crate) fn web_search(a: &Value) -> Result<String, String> {
    let query = a["query"].as_str().unwrap_or("").trim();
    if query.is_empty() {
        return Err("query is required".into());
    }
    let limit = a["limit"].as_u64().unwrap_or(5).clamp(1, 20) as usize;
    let url = format!("https://html.duckduckgo.com/html/?q={}", url_encode(query));
    let (bytes, _) = curl_get(&url).map_err(|e| format!("web_search failed: {e}"))?;
    let html = String::from_utf8_lossy(&bytes);
    let results = parse_ddg_html(&html, limit);
    if results.is_empty() {
        let lower = html.to_ascii_lowercase();
        if lower.contains("anomaly") || lower.contains("captcha") {
            return Err("web_search blocked by anti-bot challenge".into());
        }
        return Ok("no results found".into());
    }
    let out = results
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            if r.snippet.is_empty() {
                format!("{}. {}\n   {}", idx + 1, r.title, r.url)
            } else {
                format!("{}. {}\n   {}\n   {}", idx + 1, r.title, r.url, r.snippet)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(clip(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_handles_double_star_and_segments() {
        assert!(glob_match("src/**/*.rs", "src/a/b/c.rs"));
        assert!(glob_match("src/**/*.rs", "src/c.rs"));
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "src/main.rs"));
        assert!(glob_match("**/*.py", "a/b.py"));
        assert!(!glob_match("src/*.rs", "src/a/b.rs"));
    }

    #[test]
    fn edit_needs_one_exact_match_and_bash_reports_exit() {
        let d = tempfile::tempdir().unwrap();
        let cwd = d.path();
        run("write", &json!({"path":"a.txt","content":"x\nx\ny\n"}), cwd).unwrap();
        assert!(run("edit", &json!({"path":"a.txt","old":"x","new":"z"}), cwd).unwrap_err().contains("2 times"));
        run("edit", &json!({"path":"a.txt","old":"y","new":"w"}), cwd).unwrap();
        assert_eq!(std::fs::read_to_string(cwd.join("a.txt")).unwrap(), "x\nx\nw\n");
        assert!(run("read", &json!({"path":"a.txt"}), cwd).unwrap().contains("     3\tw"));
        let out = run("bash", &json!({"command":"echo hi; exit 3"}), cwd).unwrap();
        assert!(out.starts_with("exit 3") && out.contains("hi"), "{out}");
        let out = run("bash", &json!({"command":"sleep 5","timeout":1}), cwd).unwrap();
        assert!(out.contains("timed out"), "{out}");
    }

    #[test]
    fn web_tools_schemas_approvals_and_labels() {
        assert!(NAMES.contains(&"web_fetch"));
        assert!(NAMES.contains(&"web_search"));
        assert!(!read_only("web_fetch"));
        assert!(!read_only("web_search"));
        let list = schemas();
        let fetch = list.iter().find(|s| s["name"] == "web_fetch").expect("web_fetch schema");
        assert_eq!(fetch["inputSchema"]["required"], json!(["url"]));
        assert!(fetch["inputSchema"]["properties"]["max_chars"].is_object());
        assert!(fetch["inputSchema"]["properties"]["raw"].is_object());
        let search = list.iter().find(|s| s["name"] == "web_search").expect("web_search schema");
        assert_eq!(search["inputSchema"]["required"], json!(["query"]));
        assert!(search["inputSchema"]["properties"]["limit"].is_object());

        assert_eq!(summary("web_fetch", &json!({"url": "https://example.com/docs"})), "https://example.com/docs");
        assert_eq!(summary("web_search", &json!({"query": "rust tokio"})), "rust tokio");
        let long_url = format!("https://example.com/{}", "a".repeat(2000));
        assert_eq!(preview("web_fetch", &json!({"url": long_url})).chars().count(), 1500);
        assert_eq!(preview("web_search", &json!({"query": "kiln mcp"})), "kiln mcp");
    }

    #[test]
    fn web_fetch_validates_url_schemes() {
        assert_eq!(validate_url("https://example.com/path?a=1").unwrap(), "https://example.com/path?a=1");
        assert_eq!(validate_url("  HTTP://example.com:8080/x  ").unwrap(), "HTTP://example.com:8080/x");
        assert!(validate_url("HTTP://localhost:8080/x").is_err());
        assert!(validate_url("").is_err());
        assert!(validate_url("   ").is_err());
        assert!(validate_url("file:///etc/passwd").is_err());
        assert!(validate_url("ftp://example.com/a").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
        assert!(validate_url("example.com").is_err());
        assert!(validate_url("https://").is_err());
        assert!(validate_url("https:///path").is_err());
        assert!(validate_url("https://example.com/bad path").is_err());
        assert!(run("web_fetch", &json!({"url": "file:///etc/passwd"}), Path::new(".")).is_err());
        assert!(run("web_search", &json!({"query": "  "}), Path::new(".")).is_err());
    }

    #[test]
    fn html_to_text_strips_scripts_styles_and_tags() {
        let html = r#"<!DOCTYPE html>
        <html>
        <head>
          <title>Sample &amp; Docs</title>
          <style type="text/css">body { display: none; }</style>
          <SCRIPT>const s = "<p>not visible</p>";</SCRIPT>
        </head>
        <body>
          <!-- hidden comment -->
          <h1>Hello World</h1>
          <p>Read <a href="https://example.com" title="a > b">the &ldquo;guide&rdquo;</a> &amp; test&#x21;</p>
          <ul>
            <li>First item</li>
            <li>Second&#160;item</li>
          </ul>
          <p>Math: 2 < 5 &amp; 5 > 2.</p>
        </body>
        </html>"#;
        let text = html_to_text(html);
        assert!(!text.contains("display: none"), "{text}");
        assert!(!text.contains("not visible"), "{text}");
        assert!(!text.contains("hidden comment"), "{text}");
        assert!(text.contains("Sample & Docs"), "{text}");
        assert!(text.contains("Hello World"), "{text}");
        assert!(text.contains("Read the “guide” & test!"), "{text}");
        assert!(text.contains("- First item\n- Second item"), "{text}");
        assert!(text.contains("Math: 2 < 5 & 5 > 2."), "{text}");
    }

    #[test]
    fn parse_ddg_html_extracts_results_and_skips_ads() {
        let fixture = r##"
        <html><body>
          <div class="result result--ad results_links">
            <div class="links_main result__body">
              <h2 class="result__title">
                <a class="result__a" href="https://duckduckgo.com/y.js?ad_domain=ads.example">Sponsored Ad</a>
              </h2>
              <a class="result__snippet" href="#">Buy something now</a>
            </div>
          </div>
          <div class="result results_links results_links_deep web-result">
            <div class="links_main links_deep result__body">
              <h2 class="result__title">
                <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F&amp;rut=abc">Rust &amp; Tools</a>
              </h2>
              <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2F">A language empowering <b>everyone</b> to build reliable software.</a>
            </div>
          </div>
          <div class="result results_links web-result">
            <div class="links_main result__body">
              <h2 class="result__title">
                <a href="https://docs.rs/serde" class="result__a">Serde Docs</a>
              </h2>
            </div>
          </div>
          <div class="result results_links web-result">
            <div class="links_main result__body">
              <h2 class="result__title">
                <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Ftokio.rs%2F">Tokio Runtime</a>
              </h2>
              <div class="result__snippet">Asynchronous runtime for Rust.</div>
            </div>
          </div>
        </body></html>"##;

        let all = parse_ddg_html(fixture, 5);
        assert_eq!(all.len(), 3);
        assert_eq!(
            all[0],
            SearchResult {
                title: "Rust & Tools".into(),
                url: "https://www.rust-lang.org/".into(),
                snippet: "A language empowering everyone to build reliable software.".into(),
            }
        );
        assert_eq!(
            all[1],
            SearchResult {
                title: "Serde Docs".into(),
                url: "https://docs.rs/serde".into(),
                snippet: String::new(),
            }
        );
        assert_eq!(
            all[2],
            SearchResult {
                title: "Tokio Runtime".into(),
                url: "https://tokio.rs/".into(),
                snippet: "Asynchronous runtime for Rust.".into(),
            }
        );

        let limited = parse_ddg_html(fixture, 1);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].title, "Rust & Tools");
        assert!(!limited[0].snippet.is_empty());
    }

    #[test]
    fn web_fetch_local_http_raw_html_and_max_chars() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = "<html><head><style>x{}</style></head><body><h1>Hi</h1><p>Alpha Beta Gamma</p></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let url = format!("http://{addr}/page");
        // Production web_fetch always blocks 127.0.0.1.
        assert!(run("web_fetch", &json!({"url": url}), Path::new(".")).is_err());

        let plain = web_fetch_allow_local(&json!({"url": url})).unwrap();
        assert_eq!(plain, "Hi\n\nAlpha Beta Gamma");

        let raw = web_fetch_allow_local(&json!({"url": url, "raw": true})).unwrap();
        assert!(raw.contains("<h1>Hi</h1>"), "{raw}");

        let capped = web_fetch_allow_local(&json!({"url": url, "max_chars": 8})).unwrap();
        assert!(capped.starts_with("Hi\n\nAlph"), "{capped}");
        assert!(capped.contains("characters cut"), "{capped}");

        let _ = server.join();
    }

    #[test]
    fn web_fetch_ssrf_blocks_private_loopback_metadata_and_redirects() {
        for bad in [
            "http://169.254.169.254/latest/meta-data/",
            "http://127.0.0.1:8080/admin",
            "http://127.0.0.2/",
            "http://localhost/secret",
            "http://localhost./secret",
            "http://sub.localhost/x",
            "http://printer.local/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::]/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[fe80::1]/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://example.com@127.0.0.1/",
        ] {
            assert!(validate_url(bad).is_err(), "expected {bad} to be rejected");
            assert!(
                run("web_fetch", &json!({"url": bad}), Path::new(".")).is_err(),
                "expected web_fetch to reject {bad}"
            );
        }

        // Redirect from an allowed local test server to cloud metadata must be rejected.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let err = web_fetch_allow_local(&json!({"url": format!("http://{addr}/redirect")})).unwrap_err();
        assert!(err.contains("blocked"), "{err}");
        let _ = server.join();
    }

    #[test]
    fn inside_canonicalizes_and_blocks_symlinks_nul_and_parent_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(cwd.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "topsecret").unwrap();

        assert!(inside(&cwd, "sub/new_dir/file.txt"));
        assert!(inside(&cwd, "."));
        assert!(!inside(&cwd, "../outside/secret.txt"));
        assert!(!inside(&cwd, "sub/../../outside/secret.txt"));
        assert!(!inside(&cwd, "sub/../a.txt"));
        assert!(!inside(&cwd, "a\0b.txt"));
        assert!(!inside(&cwd, outside.to_str().unwrap()));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, cwd.join("link_out")).unwrap();
            assert!(!inside(&cwd, "link_out/secret.txt"));
            assert!(!inside(&cwd, "link_out/nonexistent.txt"));
            std::os::unix::fs::symlink(outside.join("future.txt"), cwd.join("broken_out")).unwrap();
            assert!(!inside(&cwd, "broken_out"));
        }
    }

    #[test]
    fn sensitive_paths_blocked_unconditionally_across_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("kiln-data");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir_all(data_dir.join("memory")).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let secrets = data_dir.join("secrets.json");
        let user_md = data_dir.join("USER.md");
        let mem_file = data_dir.join("memory/proj.md");
        std::fs::write(&secrets, "{\"linear\":\"lin_api_secret\"}").unwrap();
        std::fs::write(&user_md, "private user profile").unwrap();
        std::fs::write(&mem_file, "private memory").unwrap();
        std::fs::write(cwd.join("ok.txt"), "hello").unwrap();

        // Non-sensitive sibling under data_dir (e.g., worktrees) is allowed.
        let wt = data_dir.join("worktrees/room-1");
        assert!(!is_sensitive_path_in(&wt, &data_dir));
        assert!(is_sensitive_path_in(&secrets, &data_dir));
        assert!(is_sensitive_path_in(&user_md, &data_dir));
        assert!(is_sensitive_path_in(&mem_file, &data_dir));

        for target in [&secrets, &user_md, &mem_file] {
            let s = target.to_str().unwrap();
            assert!(run_with_data_dir("read", &json!({"path": s}), &cwd, &data_dir).is_err());
            assert!(run_with_data_dir("write", &json!({"path": s, "content": "x"}), &cwd, &data_dir).is_err());
            assert!(run_with_data_dir("edit", &json!({"path": s, "old": "a", "new": "b"}), &cwd, &data_dir).is_err());
            assert!(run_with_data_dir("grep", &json!({"pattern": ".", "path": s}), &cwd, &data_dir).is_err());
            assert!(run_with_data_dir("glob", &json!({"pattern": s}), &cwd, &data_dir).is_err());
        }
        assert!(run_with_data_dir("grep", &json!({"pattern": "lin_api", "path": data_dir.to_str().unwrap()}), &cwd, &data_dir).is_err());
        assert!(run_with_data_dir("glob", &json!({"pattern": "../kiln-data/secrets.json"}), &cwd, &data_dir).is_err());
        assert!(run_with_data_dir("glob", &json!({"pattern": "~/secrets.json"}), &cwd, &data_dir).is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secrets, cwd.join("sneaky.json")).unwrap();
            assert!(run_with_data_dir("read", &json!({"path": "sneaky.json"}), &cwd, &data_dir).is_err());
            assert!(run_with_data_dir("grep", &json!({"pattern": "lin_api", "path": "sneaky.json"}), &cwd, &data_dir).is_err());
        }
    }

    #[test]
    fn is_read_only_call_gates_outside_cwd_and_unsafe_globs() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("repo");
        std::fs::create_dir_all(&cwd).unwrap();

        assert!(is_read_only_call("read", &json!({"path": "src/main.rs"}), &cwd));
        assert!(is_read_only_call("read", &json!({}), &cwd));
        assert!(is_read_only_call("grep", &json!({"pattern": "foo"}), &cwd));
        assert!(is_read_only_call("ls", &json!({}), &cwd));
        assert!(is_read_only_call("glob", &json!({"pattern": "src/**/*.rs"}), &cwd));

        assert!(!is_read_only_call("read", &json!({"path": "/etc/passwd"}), &cwd));
        assert!(!is_read_only_call("read", &json!({"path": "../secrets.json"}), &cwd));
        assert!(!is_read_only_call("read", &json!({"path": "~/id_rsa"}), &cwd));
        assert!(!is_read_only_call("grep", &json!({"pattern": "x", "path": "/etc"}), &cwd));
        assert!(!is_read_only_call("ls", &json!({"path": "/etc"}), &cwd));
        assert!(!is_read_only_call("glob", &json!({"pattern": "/*"}), &cwd));
        assert!(!is_read_only_call("glob", &json!({"pattern": "../*"}), &cwd));
        assert!(!is_read_only_call("glob", &json!({"pattern": "~/*"}), &cwd));
    }

    #[test]
    fn bash_streams_incremental_chunks_before_exit() {
        let d = tempfile::tempdir().unwrap();
        let mut chunks: Vec<(std::time::Instant, String)> = Vec::new();
        let out = bash_streaming(
            "echo first; sleep 0.25; echo second",
            d.path(),
            Duration::from_secs(5),
            None,
            |c| chunks.push((std::time::Instant::now(), c.to_string())),
        )
        .unwrap();
        assert!(out.starts_with("exit 0"), "{out}");
        assert!(out.contains("first") && out.contains("second"), "{out}");
        let first_at = chunks.iter().find(|(_, s)| s.contains("first")).expect("first chunk").0;
        let second_at = chunks.iter().find(|(_, s)| s.contains("second")).expect("second chunk").0;
        assert!(
            second_at.duration_since(first_at) >= Duration::from_millis(120),
            "first chunk should arrive before sleep finishes; chunks={chunks:?}"
        );
    }

    #[test]
    fn bash_merges_stdout_and_stderr_and_reports_exit_code() {
        let d = tempfile::tempdir().unwrap();
        let mut streamed = String::new();
        let out = bash_streaming(
            "echo out-line; echo err-line >&2; exit 7",
            d.path(),
            Duration::from_secs(5),
            None,
            |c| streamed.push_str(c),
        )
        .unwrap();
        assert!(out.starts_with("exit 7\n"), "{out}");
        assert!(out.contains("out-line") && out.contains("err-line"), "{out}");
        assert!(streamed.contains("out-line") && streamed.contains("err-line"), "{streamed}");

        let empty = bash("exit 0", d.path(), Duration::from_secs(5)).unwrap();
        assert_eq!(empty, "exit 0");
    }

    fn pid_dead(pid: i32) -> bool {
        for _ in 0..40 {
            if unsafe { libc_kill(pid, 0) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    #[test]
    fn bash_timeout_kills_process_group() {
        let d = tempfile::tempdir().unwrap();
        let pid_file = d.path().join("child.pid");
        let cmd = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let started = std::time::Instant::now();
        // Long enough for a slow CI runner to start the child and write its pid.
        let out = bash_streaming(&cmd, d.path(), Duration::from_millis(1000), None, |_| {}).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(out.starts_with("exit killed"), "{out}");
        assert!(out.contains("timed out"), "{out}");
        let child_pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(pid_dead(child_pid), "background child {child_pid} should be dead");
    }

    #[test]
    fn bash_early_cancel_kills_process_group() {
        let d = tempfile::tempdir().unwrap();
        let pid_file = d.path().join("child.pid");
        let cmd = format!("sleep 30 & echo $! > {}; echo ready; wait", pid_file.display());
        let cancel = std::sync::Arc::new(BashCancel::new());
        let mut seen = String::new();
        let mut seen_pgid = None;
        let started = std::time::Instant::now();
        let out = bash_streaming(&cmd, d.path(), Duration::from_secs(30), Some(&cancel), |c| {
            seen.push_str(c);
            if seen.contains("ready") && !cancel.is_cancelled() {
                seen_pgid = cancel.pgid();
                cancel.cancel();
            }
        })
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(seen_pgid.is_some());
        assert!(out.starts_with("exit killed"), "{out}");
        assert!(out.contains("[cancelled]"), "{out}");
        assert!(out.contains("ready"), "{out}");
        let child_pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(pid_dead(child_pid), "background child {child_pid} should be dead");
        assert!(cancel.pgid().is_none());
    }

    #[test]
    fn bash_clears_pgid_on_completion_so_late_cancel_is_safe() {
        let d = tempfile::tempdir().unwrap();
        let cancel = std::sync::Arc::new(BashCancel::new());
        let mut seen_live_pgid = None;
        let out = bash_streaming("echo hello; sleep 0.05; echo done", d.path(), Duration::from_secs(5), Some(&cancel), |_| {
            if seen_live_pgid.is_none() {
                seen_live_pgid = cancel.pgid();
            }
        })
        .unwrap();
        assert!(out.starts_with("exit 0"), "{out}");
        assert!(seen_live_pgid.is_some());
        assert!(cancel.pgid().is_none());
        cancel.cancel();
        assert!(cancel.pgid().is_none());
    }

    #[test]
    fn append_tailed_and_output_buf_bound_memory_and_utf8() {
        let mut s = String::new();
        for i in 0..40 {
            append_tailed(&mut s, &format!("line-{i:02}-🦀\n"), 64);
            assert!(s.len() <= 64, "len={}", s.len());
        }
        assert!(s.contains("line-39-🦀"), "{s}");

        let mut ob = OutputBuf::new();
        let big = "a".repeat(25_000);
        let tail = "z".repeat(12_000);
        ob.push(&big);
        ob.push(&tail);
        let formatted = ob.finish();
        assert!(formatted.contains("characters cut"), "missing cut marker");
        assert!(formatted.ends_with(&"z".repeat(100)));
        assert_eq!(formatted, clip(format!("{big}{tail}")));
    }

    #[test]
    fn computer_and_chrome_ask_first_and_refuse_a_made_up_action() {
        assert!(NAMES.contains(&"computer") && NAMES.contains(&"chrome"));
        assert!(!read_only("computer") && !read_only("chrome"));
        assert!(!is_read_only_call("computer", &json!({"action": "screenshot"}), Path::new(".")));
        assert!(!is_read_only_call("chrome", &json!({"action": "tabs"}), Path::new(".")));
        let list = schemas();
        assert!(list.iter().any(|s| s["name"] == "computer"));
        assert!(list.iter().any(|s| s["name"] == "chrome"));
        match desktop(&json!({"action": "click", "x": 12, "y": 40})).unwrap() {
            Desktop::Script(s) => assert!(s.contains("click at {12, 40}"), "{s}"),
            Desktop::Shot => panic!("click is not a screenshot"),
        }
        assert!(desktop(&json!({"action": "click"})).is_err());
        assert!(matches!(desktop(&json!({"action": "screenshot"})).unwrap(), Desktop::Shot));
        match desktop(&json!({"action": "type", "text": "a\"b"})).unwrap() {
            Desktop::Script(s) => assert!(s.contains("a\\\"b"), "{s}"),
            Desktop::Shot => panic!("type"),
        }
        assert!(crate::chrome::parse(&json!({"action": "open", "url": "javascript:alert(1)"})).is_err());
        assert!(crate::chrome::parse(&json!({"action": "snapshot"})).is_ok());
        assert!(crate::chrome::parse(&json!({"action": "click", "ref": 3})).is_ok());
        assert!(crate::chrome::parse(&json!({"action": "click"})).is_err());
        assert_eq!(summary("chrome", &json!({"action": "click", "ref": 4})), "click 4");
        assert_eq!(summary("computer", &json!({"action": "screenshot"})), "screenshot");
    }
}
