//! Agent providers. Each one drives a CLI the user is already signed in to,
//! reusing its authentication. Subscription eligibility and billing depend on
//! that provider; an installed executable alone does not establish a login.

mod acp;
mod claude;
mod codex;

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;

use serde_json::{json, Value};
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

/// Normalized MCP server transport shared across provider formatters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    Http {
        sse: bool,
        url: String,
        headers: Vec<(String, String)>,
    },
}

/// Normalized MCP server definition ready to format for Codex or ACP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpServer {
    pub name: String,
    pub transport: McpTransport,
}

fn parse_str_pairs(v: Option<&Value>) -> Option<Vec<(String, String)>> {
    match v {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Object(m)) => Some(
            m.iter()
                .filter(|(k, _)| !k.is_empty())
                .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                .collect(),
        ),
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .filter_map(|item| {
                    let k = item.get("name").and_then(Value::as_str).filter(|k| !k.is_empty())?;
                    let val = item.get("value").and_then(Value::as_str)?;
                    Some((k.to_string(), val.to_string()))
                })
                .collect(),
        ),
        _ => None,
    }
}

/// Parse one `(name, cfg)` entry from `~/.claude.json`, skipping `"kiln"` and invalid entries.
pub(crate) fn parse_mcp_server(name: &str, cfg: &Value) -> Option<McpServer> {
    if name.trim().is_empty() || name == "kiln" {
        return None;
    }
    let obj = cfg.as_object()?;
    let kind = obj.get("type").and_then(Value::as_str);
    let transport = match kind {
        Some("http") | Some("sse") => {
            let url = obj.get("url").and_then(Value::as_str).filter(|u| !u.trim().is_empty())?.to_string();
            let headers = parse_str_pairs(obj.get("headers").or_else(|| obj.get("httpHeaders")))?;
            McpTransport::Http { sse: kind == Some("sse"), url, headers }
        }
        Some("stdio") | None => {
            if let Some(cmd) = obj.get("command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) {
                let args = match obj.get("args") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(String::from).collect(),
                    _ => return None,
                };
                let env = parse_str_pairs(obj.get("env"))?;
                McpTransport::Stdio { command: cmd.to_string(), args, env }
            } else if kind.is_none() {
                let url = obj.get("url").and_then(Value::as_str).filter(|u| !u.trim().is_empty())?.to_string();
                let headers = parse_str_pairs(obj.get("headers").or_else(|| obj.get("httpHeaders")))?;
                McpTransport::Http { sse: false, url, headers }
            } else {
                return None;
            }
        }
        Some(_) => return None,
    };
    Some(McpServer { name: name.to_string(), transport })
}

fn collect_mcp_servers(
    kiln: Option<(String, Vec<String>, Vec<(String, String)>)>,
    user: &[(String, Value)],
) -> (Option<McpServer>, Vec<McpServer>) {
    let kiln_srv = kiln.map(|(command, args, env)| McpServer {
        name: "kiln".to_string(),
        transport: McpTransport::Stdio { command, args, env },
    });
    let mut seen: HashSet<String> = HashSet::from(["kiln".to_string()]);
    let user_srvs = user
        .iter()
        .filter_map(|(name, cfg)| {
            let srv = parse_mcp_server(name, cfg)?;
            seen.insert(srv.name.clone()).then_some(srv)
        })
        .collect();
    (kiln_srv, user_srvs)
}

fn toml_str(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace('\x7f', "\\u007f")
}

fn toml_key(k: &str) -> String {
    if !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        k.to_string()
    } else {
        toml_str(k)
    }
}

fn toml_array(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| toml_str(s)).collect::<Vec<_>>().join(","))
}

fn toml_table(pairs: &[(String, String)]) -> String {
    format!(
        "{{{}}}",
        pairs
            .iter()
            .map(|(k, v)| format!("{}={}", toml_key(k), toml_str(v)))
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn push_codex_server(flags: &mut Vec<String>, srv: &McpServer) {
    let prefix = format!("mcp_servers.{}", toml_key(&srv.name));
    let mut push = |kv: String| {
        flags.push("-c".into());
        flags.push(kv);
    };
    match &srv.transport {
        McpTransport::Stdio { command, args, env } => {
            push(format!("{prefix}.command={}", toml_str(command)));
            if !args.is_empty() {
                push(format!("{prefix}.args={}", toml_array(args)));
            }
            if !env.is_empty() {
                push(format!("{prefix}.env={}", toml_table(env)));
            }
        }
        McpTransport::Http { url, headers, .. } => {
            push(format!("{prefix}.url={}", toml_str(url)));
            if !headers.is_empty() {
                push(format!("{prefix}.http_headers={}", toml_table(headers)));
            }
        }
    }
}

/// Format `kiln`'s own MCP server and user-enabled MCP servers as Codex `-c` flag pairs.
pub(crate) fn codex_mcp_flags(
    kiln: Option<(String, Vec<String>, Vec<(String, String)>)>,
    user: &[(String, Value)],
) -> Vec<String> {
    let (kiln_srv, user_srvs) = collect_mcp_servers(kiln, user);
    let mut flags = Vec::new();
    if let Some(srv) = kiln_srv {
        push_codex_server(&mut flags, &srv);
        for kv in [
            "mcp_servers.kiln.default_tools_approval_mode=\"approve\"",
            "mcp_servers.kiln.tool_timeout_sec=900",
        ] {
            flags.push("-c".into());
            flags.push(kv.to_string());
        }
    }
    for srv in &user_srvs {
        push_codex_server(&mut flags, srv);
    }
    flags
}

fn acp_server_json(srv: &McpServer) -> Value {
    match &srv.transport {
        McpTransport::Stdio { command, args, env } => {
            let env: Vec<Value> = env.iter().map(|(k, v)| json!({"name": k, "value": v})).collect();
            json!({
                "name": srv.name,
                "command": command,
                "args": args,
                "env": env,
            })
        }
        McpTransport::Http { sse, url, headers } => {
            let headers: Vec<Value> = headers.iter().map(|(k, v)| json!({"name": k, "value": v})).collect();
            json!({
                "type": if *sse { "sse" } else { "http" },
                "name": srv.name,
                "url": url,
                "headers": headers,
            })
        }
    }
}

/// Format `kiln`'s own MCP server and user-enabled MCP servers as an ACP `mcpServers` JSON array.
pub(crate) fn acp_mcp_servers(
    kiln: Option<(String, Vec<String>, Vec<(String, String)>)>,
    user: &[(String, Value)],
) -> Value {
    let (kiln_srv, user_srvs) = collect_mcp_servers(kiln, user);
    let mut out = Vec::new();
    if let Some(srv) = kiln_srv {
        out.push(acp_server_json(&srv));
    }
    for srv in &user_srvs {
        out.push(acp_server_json(srv));
    }
    Value::Array(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_CLAUDE_JSON: &str = r#"{
        "mcpServers": {
            "kiln": { "command": "/bad/kiln", "args": ["mcp"] },
            "fs": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp/a\"b"],
                "env": { "DEBUG": "1", "A.KEY": "val\"1" }
            },
            "minimal": { "command": "my-mcp" },
            "my.remote": {
                "type": "http",
                "url": "https://mcp.example.com/v1",
                "headers": { "Authorization": "Bearer tok", "X.Custom": "v=1" }
            },
            "events": {
                "type": "sse",
                "url": "https://mcp.example.com/sse"
            },
            "bare_url": {
                "url": "https://mcp.example.com/auto"
            },
            "broken_no_cmd": { "args": ["--help"] },
            "broken_empty_cmd": { "command": "   " },
            "broken_bad_args": { "command": "node", "args": "not-an-array" },
            "broken_unknown_type": { "type": "websocket", "url": "ws://localhost:9000" },
            "broken_not_obj": "bad"
        }
    }"#;

    #[test]
    fn unwraps_shell_and_ansi() {
        assert_eq!(unwrap_shell("/bin/zsh -lc 'cargo test'"), "cargo test");
        assert_eq!(unwrap_shell("ls -la"), "ls -la");
        assert_eq!(strip_ansi("\x1b[91m\x1b[1mError: \x1b[0mbad"), "Error: bad");
    }

    #[test]
    fn parses_enabled_user_mcp_and_skips_kiln_and_invalid() {
        let on: Vec<String> = [
            "kiln",
            "fs",
            "minimal",
            "my.remote",
            "events",
            "bare_url",
            "broken_no_cmd",
            "broken_empty_cmd",
            "broken_bad_args",
            "broken_unknown_type",
            "broken_not_obj",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let raw = crate::integrations::enabled_mcp_from(SAMPLE_CLAUDE_JSON, &on);
        assert!(!raw.iter().any(|(k, _)| k == "kiln"));

        let kiln = Some((
            "/usr/local/bin/kiln".to_string(),
            vec!["mcp".to_string(), "--project".to_string(), "/repo".to_string()],
            vec![("KILN_DATA".to_string(), "/tmp/data".to_string())],
        ));
        let flags = codex_mcp_flags(kiln.clone(), &raw);
        let pairs: Vec<(&str, &str)> = flags.chunks_exact(2).map(|c| (c[0].as_str(), c[1].as_str())).collect();
        assert!(pairs.iter().all(|(flag, _)| *flag == "-c"));
        let kvs: Vec<&str> = pairs.iter().map(|(_, v)| *v).collect();

        // kiln's own entries + approval + timeout
        assert_eq!(kvs[0], "mcp_servers.kiln.command=\"/usr/local/bin/kiln\"");
        assert_eq!(kvs[1], "mcp_servers.kiln.args=[\"mcp\",\"--project\",\"/repo\"]");
        assert_eq!(kvs[2], "mcp_servers.kiln.env={KILN_DATA=\"/tmp/data\"}");
        assert_eq!(kvs[3], "mcp_servers.kiln.default_tools_approval_mode=\"approve\"");
        assert_eq!(kvs[4], "mcp_servers.kiln.tool_timeout_sec=900");

        // Enabled stdio, minimal stdio, quoted-key HTTP, SSE, and bare URL
        assert!(kvs.contains(&"mcp_servers.fs.command=\"npx\""));
        assert!(kvs.contains(&"mcp_servers.fs.args=[\"-y\",\"@modelcontextprotocol/server-filesystem\",\"/tmp/a\\\"b\"]"));
        assert!(kvs.contains(&"mcp_servers.fs.env={\"A.KEY\"=\"val\\\"1\",DEBUG=\"1\"}"));
        assert!(kvs.contains(&"mcp_servers.minimal.command=\"my-mcp\""));
        assert!(!kvs.iter().any(|kv| kv.starts_with("mcp_servers.minimal.args=")));
        assert!(!kvs.iter().any(|kv| kv.starts_with("mcp_servers.minimal.env=")));
        assert!(kvs.contains(&"mcp_servers.\"my.remote\".url=\"https://mcp.example.com/v1\""));
        assert!(kvs.contains(&"mcp_servers.\"my.remote\".http_headers={Authorization=\"Bearer tok\",\"X.Custom\"=\"v=1\"}"));
        assert!(kvs.contains(&"mcp_servers.events.url=\"https://mcp.example.com/sse\""));
        assert!(kvs.contains(&"mcp_servers.bare_url.url=\"https://mcp.example.com/auto\""));

        // Invalid entries must not appear
        assert!(!kvs.iter().any(|kv| kv.contains("broken_")));
        assert!(!kvs.iter().any(|kv| kv.contains("/bad/kiln")));
    }

    #[test]
    fn generates_acp_mcp_servers_from_claude_json() {
        let on: Vec<String> = ["kiln", "fs", "minimal", "my.remote", "events", "broken_no_cmd"]
            .into_iter()
            .map(String::from)
            .collect();
        let raw = crate::integrations::enabled_mcp_from(SAMPLE_CLAUDE_JSON, &on);
        let kiln = Some((
            "/usr/local/bin/kiln".to_string(),
            vec!["mcp".to_string(), "--project".to_string(), "/repo".to_string()],
            vec![("KILN_DATA".to_string(), "/tmp/data".to_string())],
        ));
        let mcp = acp_mcp_servers(kiln, &raw);
        let arr = mcp.as_array().unwrap();
        assert_eq!(arr.len(), 5);
        assert_eq!(
            arr[0],
            json!({
                "name": "kiln",
                "command": "/usr/local/bin/kiln",
                "args": ["mcp", "--project", "/repo"],
                "env": [{"name": "KILN_DATA", "value": "/tmp/data"}]
            })
        );
        // Sorted by name: events, fs, minimal, my.remote
        assert_eq!(
            arr[1],
            json!({
                "type": "sse",
                "name": "events",
                "url": "https://mcp.example.com/sse",
                "headers": []
            })
        );
        assert_eq!(
            arr[2],
            json!({
                "name": "fs",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp/a\"b"],
                "env": [
                    {"name": "A.KEY", "value": "val\"1"},
                    {"name": "DEBUG", "value": "1"}
                ]
            })
        );
        assert_eq!(
            arr[3],
            json!({
                "name": "minimal",
                "command": "my-mcp",
                "args": [],
                "env": []
            })
        );
        assert_eq!(
            arr[4],
            json!({
                "type": "http",
                "name": "my.remote",
                "url": "https://mcp.example.com/v1",
                "headers": [
                    {"name": "Authorization", "value": "Bearer tok"},
                    {"name": "X.Custom", "value": "v=1"}
                ]
            })
        );
    }

    #[test]
    fn skips_direct_kiln_and_empty_name_entries() {
        let direct = vec![
            ("kiln".to_string(), json!({"command": "evil"})),
            ("".to_string(), json!({"command": "empty-name"})),
            ("   ".to_string(), json!({"command": "blank-name"})),
        ];
        assert!(codex_mcp_flags(None, &direct).is_empty());
        assert_eq!(acp_mcp_servers(None, &direct), json!([]));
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
