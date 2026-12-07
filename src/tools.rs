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
pub const NAMES: [&str; 9] = ["read", "write", "edit", "bash", "grep", "glob", "ls", "web_fetch", "web_search"];
pub const CAP: usize = 30_000;
const WEB_MAX_BYTES: usize = 2 * 1024 * 1024;
const WEB_USER_AGENT: &str = "kiln/0.1";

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
        json!({"name":"web_fetch","description":"Fetch an http:// or https:// URL and return its readable text (HTML tags and scripts stripped) or raw body when raw=true. Optional max_chars truncates output.",
            "inputSchema":s(json!({"url":{"type":"string"},"max_chars":{"type":"integer"},"raw":{"type":"boolean"}}),&["url"])}),
        json!({"name":"web_search","description":"Search the web via DuckDuckGo and return top results (title, URL, snippet). Optional limit (default 5, max 20).",
            "inputSchema":s(json!({"query":{"type":"string"},"limit":{"type":"integer"}}),&["query"])}),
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
        "web_fetch" => web_fetch(a),
        "web_search" => web_search(a),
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

/// Allow only http:// and https:// URLs with a non-empty host.
fn validate_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("url is required".into());
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid url: contains whitespace or control characters".into());
    }
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("http://") {
        r
    } else if let Some(r) = lower.strip_prefix("https://") {
        r
    } else {
        return Err("invalid url: only http:// and https:// schemes are allowed".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() || host_port.starts_with(':') {
        return Err("invalid url: missing host".into());
    }
    Ok(url.to_string())
}

/// Fetch a URL via `curl` with strict protocol, timeout, and size bounds.
fn curl_get(url: &str) -> Result<(Vec<u8>, bool), String> {
    use std::io::Read;
    use std::process::Stdio;
    let max_filesize = (WEB_MAX_BYTES * 5).to_string();
    let mut child = Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--connect-timeout",
            "10",
            "--max-time",
            "30",
            "--max-filesize",
            &max_filesize,
            "-A",
            WEB_USER_AGENT,
            "--",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let err_reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let mut out = Vec::new();
    let _ = (&mut so).take(WEB_MAX_BYTES as u64 + 1).read_to_end(&mut out);
    drop(so);
    let truncated = out.len() > WEB_MAX_BYTES;
    if truncated {
        out.truncate(WEB_MAX_BYTES);
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| format!("failed waiting for curl: {e}"))?;
    let err_bytes = err_reader.join().unwrap_or_default();
    if !truncated && !status.success() {
        let err = String::from_utf8_lossy(&err_bytes).trim().to_string();
        if err.is_empty() {
            return Err(format!(
                "curl failed (exit {})",
                status.code().map_or_else(|| "unknown".into(), |c| c.to_string())
            ));
        }
        return Err(err);
    }
    Ok((out, truncated))
}

fn web_fetch(a: &Value) -> Result<String, String> {
    let url = validate_url(a["url"].as_str().unwrap_or(""))?;
    let raw = a["raw"].as_bool().unwrap_or(false);
    let max_chars = a["max_chars"].as_u64().map(|n| (n as usize).max(1));
    let (bytes, truncated_bytes) = curl_get(&url).map_err(|e| format!("web_fetch failed: {e}"))?;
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

fn web_search(a: &Value) -> Result<String, String> {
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
        assert_eq!(validate_url("  HTTP://localhost:8080/x  ").unwrap(), "HTTP://localhost:8080/x");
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
        let plain = run("web_fetch", &json!({"url": url}), Path::new(".")).unwrap();
        assert_eq!(plain, "Hi\n\nAlpha Beta Gamma");

        let raw = run("web_fetch", &json!({"url": url, "raw": true}), Path::new(".")).unwrap();
        assert!(raw.contains("<h1>Hi</h1>"), "{raw}");

        let capped = run("web_fetch", &json!({"url": url, "max_chars": 8}), Path::new(".")).unwrap();
        assert!(capped.starts_with("Hi\n\nAlph"), "{capped}");
        assert!(capped.contains("characters cut"), "{capped}");

        let _ = server.join();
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
}
