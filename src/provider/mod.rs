//! Agent providers. Each one drives a CLI the user is already signed in to,
//! reusing its authentication. Subscription eligibility and billing depend on
//! that provider; an installed executable alone does not establish a login.

mod acp;
mod claude;
mod codex;

use std::path::PathBuf;
use std::process::Stdio;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::event::{AgentEvent, Cmd, Msg, ThreadId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
    /// Google Antigravity CLI (`agy acp`), successor of Gemini CLI.
    Agy,
    OpenCode,
    /// Any other Agent Client Protocol agent: name + command line.
    Acp { name: String, cmd: Vec<String> },
}

impl Kind {
    pub fn name(&self) -> &str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
            Kind::Agy => "agy",
            Kind::OpenCode => "opencode",
            Kind::Acp { name, .. } => name,
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "claude" | "cc" => Kind::Claude,
            "codex" | "cx" => Kind::Codex,
            "agy" | "antigravity" | "gemini" | "gm" => Kind::Agy,
            "opencode" | "oc" => Kind::OpenCode,
            _ => return None,
        })
    }

    pub fn all() -> [Kind; 4] {
        [Kind::Claude, Kind::Codex, Kind::Agy, Kind::OpenCode]
    }
}

/// More ACP agents, launch args taken from the public ACP registry
/// (cdn.agentclientprotocol.com/registry/v1/latest/registry.json).
/// A preset is offered only when its binary is on PATH.
pub const PRESETS: &[(&str, &str, &[&str])] = &[
    ("cursor", "cursor-agent", &["acp"]),
    ("copilot", "copilot", &["--acp"]),
    ("grok", "grok", &["agent", "stdio"]),
    ("droid", "droid", &["exec", "--output-format", "acp-daemon"]),
    ("goose", "goose", &["acp"]),
    ("kiro", "kiro-cli", &["acp"]),
    ("kimi", "kimi", &["acp"]),
    ("muse", "muse", &["acp"]),
    ("devin", "devin", &["acp"]),
    ("auggie", "auggie", &["--acp"]),
    ("cline", "cline", &["--acp"]),
    ("qwen", "qwen", &["--acp"]),
    ("kilo", "kilo", &["acp"]),
    ("codebuddy", "codebuddy", &["--acp"]),
    ("qoder", "qodercli", &["--acp"]),
    ("vibe", "vibe-acp", &[]),
    ("amp", "amp-acp", &[]),
    ("stakpak", "stakpak", &["acp"]),
    ("vtcode", "vtcode", &["acp"]),
];

/// Clients the billion-context launcher knows by name.
const BILI_CLIENTS: &[&str] = &["copilot", "kiro", "kimi", "goose", "qwen", "qoder", "codebuddy", "amp"];

pub fn preset(name: &str) -> Option<Kind> {
    PRESETS.iter().find(|(n, bin, _)| *n == name && which(bin)).map(|(n, bin, args)| Kind::Acp {
        name: n.to_string(),
        cmd: std::iter::once(bin.to_string()).chain(args.iter().map(|a| a.to_string())).collect(),
    })
}

pub fn installed_presets() -> Vec<&'static str> {
    PRESETS.iter().filter(|(_, bin, _)| which(bin)).map(|(n, _, _)| *n).collect()
}

#[derive(Clone, Debug)]
pub struct Spec {
    pub kind: Kind,
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Route through billion-context (`bili <client> -- ...`) for compression.
    pub bili: bool,
    /// Provider session id to resume.
    pub resume: Option<String>,
    /// Reasoning effort (claude: `--effort`; codex: per turn).
    pub effort: Option<String>,
    /// Start as a copy of `resume` under a new session id (a fork), leaving the original as it was.
    pub fork: bool,
    /// Extra standing instructions (claude: appended system prompt; codex:
    /// developer instructions; ACP: put before the first prompt).
    pub instructions: Option<String>,
    /// Env for kiln's agent tools (socket and room); empty hides them.
    pub link: Vec<(String, String)>,
    /// Full access: the user chose to be asked nothing (codex then starts unsandboxed).
    pub full: bool,
    /// Orchestrator: the agent only plans and delegates; kiln blocks its own tool use.
    pub orchestrate: bool,
    /// One-tool mode: built-in tools off, kiln's python tool on.
    pub python: bool,
    /// Use the CLI's built-in tools and system prompt instead of kiln's own.
    pub native: bool,
}

/// Start a provider task. Returns the command sender for it.
pub fn spawn(id: ThreadId, spec: Spec, out: UnboundedSender<Msg>) -> UnboundedSender<Cmd> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let emit = Emitter { id, out: out.clone() };
        let res = match spec.kind {
            Kind::Claude => claude::run(spec, rx, emit.clone()).await,
            Kind::Codex => codex::run(spec, rx, emit.clone()).await,
            _ => acp::run(spec, rx, emit.clone()).await,
        };
        let why = match res {
            Ok(()) => "stopped".to_string(),
            Err(e) => format!("{e:#}"),
        };
        emit.send(AgentEvent::Exited(why));
    });
    tx
}

#[derive(Clone)]
pub(crate) struct Emitter {
    pub(crate) id: ThreadId,
    pub(crate) out: UnboundedSender<Msg>,
}

impl Emitter {
    pub fn send(&self, ev: AgentEvent) {
        let _ = self.out.send(Msg::Agent(self.id, ev));
    }
}

/// Program + args, wrapped in the billion-context launcher when asked.
pub(crate) fn command(client: &str, program: &str, args: &[String], spec: &Spec) -> Command {
    let mut c = if spec.bili && which("bili") {
        let mut c = Command::new("bili");
        c.arg(client).arg("--").args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    c.current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    c
}

pub fn which(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// A spawned JSON-lines child: stdout lines arrive on `lines`, stderr tail is kept.
pub(crate) struct Proc {
    pub child: Child,
    pub stdin: ChildStdin,
    pub lines: UnboundedReceiver<Value>,
    pub stderr_tail: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Proc {
    pub fn start(mut cmd: Command) -> anyhow::Result<Proc> {
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (ltx, lines) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut r = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = r.next_line().await {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if ltx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = r.next_line().await {
                let mut t = tail.lock().unwrap();
                t.push(strip_ansi(&line));
                if t.len() > 20 {
                    t.remove(0);
                }
            }
        });
        Ok(Proc { child, stdin, lines, stderr_tail })
    }

    pub async fn send(&mut self, v: &Value) -> anyhow::Result<()> {
        let mut s = serde_json::to_string(v)?;
        s.push('\n');
        self.stdin.write_all(s.as_bytes()).await?;
        self.stdin.flush().await?;
        crate::perf::mark("stdin", s.len() as u64);
        Ok(())
    }

    /// Why the process went away, for the error line.
    pub async fn exit_reason(&mut self) -> String {
        let status = self.child.wait().await.map(|s| s.to_string()).unwrap_or_default();
        let tail = self.stderr_tail.lock().unwrap();
        let last: Vec<&String> = tail.iter().rev().filter(|l| !l.trim().is_empty()).take(3).collect();
        let msg: Vec<&str> = last.iter().rev().map(|s| s.as_str()).collect();
        if msg.is_empty() {
            format!("exited ({status})")
        } else {
            format!("exited ({status}): {}", msg.join(" | "))
        }
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Short one-line preview of a JSON tool input.
pub(crate) fn preview(v: &Value) -> String {
    if let Value::Object(m) = v {
        // Agents disagree on case (`path`, `Path`, `FilePath`), so match loosely.
        for key in ["command", "cmd", "commandline", "file_path", "filepath", "absolutepath", "path", "pattern", "url", "query", "description", "prompt"] {
            if let Some(s) = m.iter().find(|(k, _)| k.to_lowercase().replace('_', "") == key.replace('_', "")).and_then(|(_, x)| x.as_str()) {
                return one_line(&unwrap_shell(s), 160);
            }
        }
        if let Some(s) = m.values().find_map(|x| x.as_str()) {
            return one_line(s, 160);
        }
    }
    match v {
        Value::Null => String::new(),
        Value::String(s) => one_line(&unwrap_shell(s), 160),
        _ => one_line(&v.to_string(), 160),
    }
}

/// `/bin/zsh -lc 'cargo test'` → `cargo test`.
pub(crate) fn unwrap_shell(cmd: &str) -> String {
    for sh in ["/bin/zsh -lc ", "/bin/bash -lc ", "bash -lc ", "zsh -lc ", "/bin/sh -c ", "sh -c "] {
        if let Some(rest) = cmd.strip_prefix(sh) {
            let r = rest.trim();
            let q = r.chars().next();
            if (q == Some('\'') || q == Some('"')) && r.len() >= 2 && r.ends_with(q.unwrap()) {
                return r[1..r.len() - 1].to_string();
            }
            return r.to_string();
        }
    }
    cmd.to_string()
}

pub(crate) fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let cut: String = flat.chars().take(max - 1).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

pub(crate) fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_shell_and_ansi() {
        assert_eq!(unwrap_shell("/bin/zsh -lc 'cargo test'"), "cargo test");
        assert_eq!(unwrap_shell("ls -la"), "ls -la");
        assert_eq!(strip_ansi("\x1b[91m\x1b[1mError: \x1b[0mbad"), "Error: bad");
    }
}

/// Read a local image for agents that want inline base64. Returns (mime, data).
pub fn image_b64(path: &str) -> Option<(&'static str, String)> {
    use base64::Engine;
    let lower = path.to_lowercase();
    let mime = if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else {
        return None;
    };
    let bytes = std::fs::read(path).ok()?;
    Some((mime, base64::engine::general_purpose::STANDARD.encode(bytes)))
}
