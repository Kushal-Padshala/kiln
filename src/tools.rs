//! kiln's own tools. Every room's agent works through these (served by `kiln mcp`, run here in
//! the app) instead of the CLI's built-ins, so kiln decides what a tool does, what needs asking
//! and how results are cut, the same way for every provider.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Tool names (bare; agents see them as mcp__kiln__<name>).
pub const NAMES: [&str; 7] = ["read", "write", "edit", "bash", "grep", "glob", "ls"];
const CAP: usize = 30_000;

/// Read-only tools run without asking.
pub fn read_only(name: &str) -> bool {
    matches!(name, "read" | "grep" | "glob" | "ls")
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
    ]
}

/// One line saying what the call will do, for approvals and tool rows.
pub fn summary(name: &str, a: &Value) -> String {
    let g = |k: &str| a[k].as_str().unwrap_or("").to_string();
    match name {
        "bash" => g("command"),
        "grep" => format!("{} {}", g("pattern"), g("path")).trim().to_string(),
        "glob" => g("pattern"),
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
        _ => summary(name, a),
    }
}

/// The path stays inside `cwd` (no `..` escapes, no absolute paths elsewhere).
pub fn inside(cwd: &Path, p: &str) -> bool {
    let full = resolve(cwd, p);
    !full.components().any(|c| matches!(c, std::path::Component::ParentDir)) && full.starts_with(cwd)
}

fn resolve(cwd: &Path, p: &str) -> PathBuf {
    let p = p.trim();
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h).join(rest);
        }
    }
    let p = Path::new(p);
    if p.is_absolute() { p.to_path_buf() } else { cwd.join(p) }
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
    let g = |k: &str| a[k].as_str().unwrap_or("");
    match name {
        "read" => {
            let path = resolve(cwd, g("path"));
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
            let path = resolve(cwd, g("path"));
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            let content = g("content");
            std::fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(format!("wrote {} ({} lines)", path.display(), content.lines().count()))
        }
        "edit" => {
            let path = resolve(cwd, g("path"));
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
            let path = if g("path").is_empty() { cwd.to_path_buf() } else { resolve(cwd, g("path")) };
            let rg = crate::provider::which("rg");
            let mut c = Command::new(if rg { "rg" } else { "grep" });
            if rg {
                c.args(["-n", "--no-heading", "--color=never", "-M", "400"]);
                if a["ignore_case"].as_bool() == Some(true) {
                    c.arg("-i");
                }
                if !g("glob").is_empty() {
                    c.args(["-g", g("glob")]);
                }
                c.arg("-e").arg(g("pattern")).arg(&path);
            } else {
                c.args(["-rnE", "--exclude-dir=.git", "--exclude-dir=node_modules", "--exclude-dir=target"]);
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
            let pat = g("pattern");
            let (base, pat) = match pat.strip_prefix('/') {
                Some(_) => (PathBuf::from("/"), pat.trim_start_matches('/').to_string()),
                None => (cwd.to_path_buf(), pat.to_string()),
            };
            let mut hits: Vec<(std::time::SystemTime, String)> = Vec::new();
            walk(&base, &base, &pat, &mut hits, 0);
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
            let path = if g("path").is_empty() { cwd.to_path_buf() } else { resolve(cwd, g("path")) };
            let mut rows: Vec<String> = std::fs::read_dir(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .flatten()
                .map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    if e.file_type().is_ok_and(|t| t.is_dir()) { format!("{name}/") } else { name }
                })
                .collect();
            rows.sort();
            Ok(if rows.is_empty() { "(empty)".into() } else { rows.join("\n") })
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

fn walk(root: &Path, dir: &Path, pat: &str, hits: &mut Vec<(std::time::SystemTime, String)>, depth: usize) {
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
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(root, &p, pat, hits, depth + 1);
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

fn bash(cmd: &str, cwd: &Path, limit: Duration) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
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
    let (mut so, mut se) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let r1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let r2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let start = std::time::Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() > limit => {
                timed_out = true;
                unsafe { libc_kill(-pgid, 9) };
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break None,
        }
    };
    // Kill anything the command left behind in its group, so readers see EOF.
    unsafe { libc_kill(-pgid, 9) };
    let mut out = String::from_utf8_lossy(&r1.join().unwrap_or_default()).to_string();
    let err = String::from_utf8_lossy(&r2.join().unwrap_or_default()).to_string();
    if !err.trim().is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&err);
    }
    let code = status.and_then(|s| s.code()).map(|c| c.to_string()).unwrap_or_else(|| "killed".into());
    let mut text = clip(out.trim_end().to_string());
    if timed_out {
        text.push_str(&format!("\n[timed out after {}s and was killed]", limit.as_secs()));
    }
    Ok(format!("exit {code}\n{text}").trim_end().to_string())
}

unsafe extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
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
}
