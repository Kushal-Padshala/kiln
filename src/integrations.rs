//! GitHub, Linear and Slack, called by the app on an agent's behalf.
//!
//! Secrets live in the macOS keychain (service "kiln") and never reach an agent:
//! the agent asks kiln over its socket, kiln makes the call. GitHub goes through the
//! signed-in `gh` CLI, picking the account that owns the repo; Linear and Slack go
//! through curl with headers fed on stdin, so no key shows up in `ps`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Stdio};

/// Non-secret connection settings (data dir / connect.json).
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Linear team id issues are filed in, and its key/name for display.
    pub linear_team: Option<(String, String)>,
    /// Slack channel for bot-token posts (webhooks carry their own channel).
    pub slack_channel: Option<String>,
    /// The user's own MCP servers (from ~/.claude.json) they switched on in kiln.
    pub mcp_on: Vec<String>,
    /// Per repo, per local day: issues filed by standing agents.
    pub filed: std::collections::HashMap<String, (i64, u32)>,
}

fn config_path() -> std::path::PathBuf {
    crate::store::data_dir().join("connect.json")
}

pub fn config() -> Config {
    std::fs::read_to_string(config_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_config(c: &Config) {
    let _ = std::fs::create_dir_all(crate::store::data_dir());
    let _ = std::fs::write(config_path(), serde_json::to_string_pretty(c).unwrap_or_default());
}

// ---------- keychain ----------

pub fn secret(name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(format!("KILN_SECRET_{}", name.to_uppercase())) {
        return (!v.is_empty()).then_some(v);
    }
    let out = Command::new("security").args(["find-generic-password", "-s", "kiln", "-a", name, "-w"]).stderr(Stdio::null()).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// Store a secret through `security -i` on stdin, so it never appears in argv.
pub fn set_secret(name: &str, value: &str) -> Result<(), String> {
    if value.contains(['"', '\n', '\\']) {
        return Err("that key has characters a key can't contain".into());
    }
    let mut child = Command::new("security").arg("-i").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().ok_or("no stdin")?;
        writeln!(stdin, "add-generic-password -U -s kiln -a {name} -w \"{value}\"").map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

pub fn forget(name: &str) {
    let _ = Command::new("security").args(["delete-generic-password", "-s", "kiln", "-a", name]).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// A typed line that carries a key (kept out of input history).
pub fn secretish(line: &str) -> bool {
    line.starts_with("/connect") && (line.contains("lin_api") || line.contains("xox") || line.contains("hooks.slack") || line.split_whitespace().count() == 3 && line.contains("linear "))
}

/// Strip anything shaped like a credential from text kiln is about to publish.
pub fn redact(s: &str) -> String {
    const PREFIXES: [&str; 9] = ["ghp_", "gho_", "ghs_", "ghu_", "github_pat_", "xoxb-", "xoxp-", "lin_api_", "sk-ant-"];
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    'outer: while !rest.is_empty() {
        for p in PREFIXES {
            if rest.starts_with(p) {
                let n = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
                if n > p.len() + 6 {
                    out.push_str("[redacted]");
                    rest = &rest[n..];
                    continue 'outer;
                }
            }
        }
        if let Some(h) = rest.strip_prefix("https://hooks.slack.com/") {
            let n = h.find(char::is_whitespace).unwrap_or(h.len());
            out.push_str("[redacted]");
            rest = &h[n..];
            continue;
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

// ---------- GitHub ----------

/// Accounts `gh` is signed in to.
pub fn gh_accounts() -> Vec<String> {
    let Ok(out) = Command::new("gh").args(["auth", "status"]).output() else { return Vec::new() };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    text.lines()
        .filter_map(|l| l.split("account ").nth(1))
        .filter_map(|r| r.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// `owner/name` of the repo's origin remote.
pub fn origin(cwd: &Path) -> Option<String> {
    let out = Command::new("git").args(["remote", "get-url", "origin"]).current_dir(cwd).output().ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let path = url.split("github.com").nth(1)?.trim_start_matches([':', '/']);
    let path = path.trim_end_matches(".git");
    path.contains('/').then(|| path.to_string())
}

/// The signed-in account that owns the repo, if there is one; else gh's active account.
fn account_for(repo: &str) -> Option<String> {
    let owner = repo.split('/').next()?;
    gh_accounts().into_iter().find(|a| a.eq_ignore_ascii_case(owner))
}

fn token_for(repo: &str) -> Option<String> {
    let a = account_for(repo)?;
    let out = Command::new("gh").args(["auth", "token", "-u", &a]).output().ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!t.is_empty()).then_some(t)
}

fn gh(cwd: &Path, repo: &str, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new("gh");
    c.args(args).current_dir(cwd).stdin(Stdio::null());
    if let Some(t) = token_for(repo) {
        c.env("GH_TOKEN", t);
    }
    let out = c.output().map_err(|e| format!("gh isn't available: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Which account kiln uses for this folder, for display.
pub fn gh_who(cwd: &Path) -> Option<(String, String)> {
    let repo = origin(cwd)?;
    let acct = account_for(&repo).or_else(|| gh_accounts().into_iter().next())?;
    Some((repo, acct))
}

pub fn repo_public(cwd: &Path, repo: &str) -> bool {
    gh(cwd, repo, &["repo", "view", repo, "--json", "visibility", "-q", ".visibility"]).map_or(true, |v| v.eq_ignore_ascii_case("public"))
}

fn local_day() -> i64 {
    (crate::todo::now() + crate::usage::utc_offset()) / 86_400
}

/// Daily cap on issues a standing agent may open in one repo.
pub const ISSUES_PER_DAY: u32 = 2;
/// Open kiln pull requests a standing agent may have in one repo.
pub const OPEN_PRS: usize = 2;

fn sv(a: &Value, k: &str) -> String {
    a[k].as_str().unwrap_or("").trim().to_string()
}

/// Run one integration call. `standing` = the asking room is a standing agent, so
/// caps and dedupe apply.
pub fn call(op: &str, a: &Value, cwd: &Path, standing: bool) -> Result<String, String> {
    match op {
        "github_issues" | "github_issue_create" | "github_pr" | "github_ci" => {
            let repo = origin(cwd).ok_or("this folder has no GitHub origin remote")?;
            github(op, a, cwd, &repo, standing)
        }
        "linear_issues" | "linear_create" => linear(op, a),
        "slack_post" => slack_post(&sv(a, "text")),
        _ => Err(format!("unknown integration {op}")),
    }
}

fn github(op: &str, a: &Value, cwd: &Path, repo: &str, standing: bool) -> Result<String, String> {
    match op {
        "github_issues" => {
            let q = sv(a, "query");
            let mut args = vec!["issue", "list", "-R", repo, "--state", "open", "--limit", "15", "--json", "number,title,url,labels"];
            if !q.is_empty() {
                args.extend(["--search", q.as_str()]);
            }
            gh(cwd, repo, &args)
        }
        "github_ci" => gh(cwd, repo, &["run", "list", "-R", repo, "--limit", "8", "--json", "status,conclusion,name,headBranch,url,createdAt"]),
        "github_issue_create" => {
            let title = redact(&sv(a, "title"));
            let mut body = redact(&sv(a, "body"));
            let fp = sv(a, "fingerprint");
            if title.is_empty() {
                return Err("title is required".into());
            }
            if standing {
                if fp.is_empty() {
                    return Err("standing agents must pass a fingerprint (a short stable id for the problem, e.g. the failing test name)".into());
                }
                let found = gh(cwd, repo, &["issue", "list", "-R", repo, "--state", "open", "--label", "kiln", "--search", &format!("\"kiln:{fp}\" in:body"), "--json", "url", "-q", ".[0].url"])?;
                let found = found.trim().trim_matches('"');
                if found.starts_with("http") {
                    return Ok(format!("already filed: {found} (not filed again)"));
                }
                let mut c = config();
                let day = local_day();
                let e = c.filed.entry(repo.to_string()).or_insert((day, 0));
                if e.0 != day {
                    *e = (day, 0);
                }
                if e.1 >= ISSUES_PER_DAY {
                    return Err(format!("daily limit reached ({ISSUES_PER_DAY} issues in {repo} today). Post a card instead."));
                }
                e.1 += 1;
                save_config(&c);
            }
            if !fp.is_empty() {
                body.push_str(&format!("\n\n<!-- kiln:{fp} -->\n_Filed by a kiln agent._"));
            }
            let _ = gh(cwd, repo, &["label", "create", "kiln", "-R", repo, "--color", "E07A2E", "--description", "found by a kiln agent", "--force"]);
            gh(cwd, repo, &["issue", "create", "-R", repo, "--title", &title, "--body", &body, "--label", "kiln"])
        }
        "github_pr" => {
            let title = redact(&sv(a, "title"));
            let body = redact(&sv(a, "body"));
            if title.is_empty() {
                return Err("title is required".into());
            }
            let branch = crate::git::branch(cwd).unwrap_or_default();
            if !branch.starts_with("kiln/") {
                return Err(format!("pull requests come only from kiln/* branches; this folder is on {branch:?}"));
            }
            if standing {
                let open = gh(cwd, repo, &["pr", "list", "-R", repo, "--state", "open", "--label", "kiln", "--json", "number", "-q", "length"])?;
                if open.parse::<usize>().unwrap_or(0) >= OPEN_PRS {
                    return Err(format!("{OPEN_PRS} kiln pull requests are already open in {repo}; wait for review"));
                }
            }
            push_branch(cwd, repo, &branch)?;
            let _ = gh(cwd, repo, &["label", "create", "kiln", "-R", repo, "--color", "E07A2E", "--description", "found by a kiln agent", "--force"]);
            gh(cwd, repo, &["pr", "create", "-R", repo, "--head", &branch, "--title", &title, "--body", &body, "--label", "kiln"])
        }
        _ => unreachable!(),
    }
}

/// Push the kiln branch (only that branch; never forced) with the owning account.
fn push_branch(cwd: &Path, repo: &str, branch: &str) -> Result<(), String> {
    let spec = format!("HEAD:refs/heads/{branch}");
    let mut c = Command::new("git");
    if let Some(t) = token_for(repo) {
        c.env("GH_TOKEN", t).args(["-c", "credential.helper=", "-c", "credential.helper=!f(){ echo username=x-access-token; echo password=$GH_TOKEN; };f"]);
    }
    let out = c.args(["push", "-q", "origin", &spec]).current_dir(cwd).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(format!("push failed: {}", String::from_utf8_lossy(&out.stderr).trim())) }
}

// ---------- curl (Linear, Slack) ----------

fn quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// POST JSON with curl; the whole request (url, headers, body) goes in on stdin.
fn post(url: &str, headers: &[String], body: &Value) -> Result<String, String> {
    let mut cfg = format!("url = {}\nsilent\nshow-error\nmax-time = 20\nheader = \"Content-Type: application/json\"\n", quote(url));
    for h in headers {
        cfg.push_str(&format!("header = {}\n", quote(h)));
    }
    cfg.push_str(&format!("data = {}\n", quote(&body.to_string())));
    let mut child = Command::new("curl").args(["--config", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        child.stdin.take().ok_or("no stdin")?.write_all(cfg.as_bytes()).map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        Err(redact(String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn linear_url() -> String {
    std::env::var("KILN_LINEAR_URL").unwrap_or_else(|_| "https://api.linear.app/graphql".into())
}

fn linear_q(key: &str, query: &str, vars: Value) -> Result<Value, String> {
    let text = post(&linear_url(), &[format!("Authorization: {key}")], &json!({"query": query, "variables": vars}))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| format!("Linear answered: {}", text.chars().take(200).collect::<String>()))?;
    if let Some(e) = v["errors"].as_array().and_then(|a| a.first()) {
        return Err(format!("Linear: {}", e["message"].as_str().unwrap_or("error")));
    }
    Ok(v["data"].clone())
}

/// Check a Linear key; returns (who, teams as (id, key)).
pub fn linear_check(key: &str) -> Result<(String, Vec<(String, String)>), String> {
    let d = linear_q(key, "{ viewer { name } teams { nodes { id key name } } }", json!({}))?;
    let who = d["viewer"]["name"].as_str().unwrap_or("?").to_string();
    let teams = d["teams"]["nodes"].as_array().map(|a| a.iter().map(|t| (t["id"].as_str().unwrap_or("").to_string(), t["key"].as_str().unwrap_or("").to_string())).collect()).unwrap_or_default();
    Ok((who, teams))
}

fn linear(op: &str, a: &Value) -> Result<String, String> {
    let key = secret("linear").ok_or("Linear isn't connected. The user can add a key with /connect linear <key>.")?;
    match op {
        "linear_issues" => {
            let q = sv(a, "query");
            let d = linear_q(&key, "query($q: String!) { issues(first: 15, filter: { title: { containsIgnoreCase: $q } }) { nodes { identifier title url state { name } } } }", json!({"q": q}))?;
            Ok(d["issues"]["nodes"].to_string())
        }
        "linear_create" => {
            let c = config();
            let (team, _) = c.linear_team.ok_or("no Linear team chosen; /connect linear team <KEY>")?;
            let d = linear_q(
                &key,
                "mutation($t: String!, $d: String, $team: String!) { issueCreate(input: { title: $t, description: $d, teamId: $team }) { success issue { identifier url } } }",
                json!({"t": redact(&sv(a, "title")), "d": redact(&sv(a, "description")), "team": team}),
            )?;
            let i = &d["issueCreate"]["issue"];
            Ok(format!("{} {}", i["identifier"].as_str().unwrap_or(""), i["url"].as_str().unwrap_or("")))
        }
        _ => unreachable!(),
    }
}

/// Check a Slack secret: a webhook URL is taken as given; a bot token is tested.
pub fn slack_check(secret: &str) -> Result<String, String> {
    if secret.starts_with("https://hooks.slack.com/") {
        return Ok("incoming webhook (posts to the channel it was made for)".into());
    }
    if !secret.starts_with("xoxb-") {
        return Err("give an incoming-webhook URL (https://hooks.slack.com/...) or a bot token (xoxb-...)".into());
    }
    let base = std::env::var("KILN_SLACK_URL").unwrap_or_else(|_| "https://slack.com/api".into());
    let v: Value = serde_json::from_str(&post(&format!("{base}/auth.test"), &[format!("Authorization: Bearer {secret}")], &json!({}))?).map_err(|e| e.to_string())?;
    if v["ok"].as_bool() == Some(true) {
        Ok(format!("bot in {}", v["team"].as_str().unwrap_or("Slack")))
    } else {
        Err(format!("Slack: {}", v["error"].as_str().unwrap_or("not ok")))
    }
}

fn slack_post(text: &str) -> Result<String, String> {
    if text.is_empty() {
        return Err("text is required".into());
    }
    let s = secret("slack").ok_or("Slack isn't connected. The user can add one with /connect slack <webhook-url or xoxb token>.")?;
    let text = redact(text);
    if s.starts_with("https://") {
        let url = std::env::var("KILN_SLACK_HOOK").unwrap_or(s);
        post(&url, &[], &json!({"text": text}))?;
        return Ok("posted".into());
    }
    let ch = config().slack_channel.ok_or("no Slack channel chosen; /connect slack channel #name")?;
    let base = std::env::var("KILN_SLACK_URL").unwrap_or_else(|_| "https://slack.com/api".into());
    let v: Value = serde_json::from_str(&post(&format!("{base}/chat.postMessage"), &[format!("Authorization: Bearer {s}")], &json!({"channel": ch, "text": text}))?).map_err(|e| e.to_string())?;
    if v["ok"].as_bool() == Some(true) { Ok(format!("posted to {ch}")) } else { Err(format!("Slack: {}", v["error"].as_str().unwrap_or("not ok"))) }
}

// ---------- status ----------

/// What's connected, for the welcome rows, the `connect` tool and /connect.
/// Built off the UI thread: `gh auth status` takes a moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Linked {
    /// Signed-in gh accounts.
    pub github: Vec<String>,
    /// This folder's repo and the account kiln uses for it.
    pub repo: Option<(String, String)>,
    pub linear: bool,
    pub linear_team: Option<String>,
    /// "webhook" or "bot".
    pub slack: Option<&'static str>,
    pub slack_channel: Option<String>,
    /// The person's MCP servers and whether each is on in kiln.
    pub mcp: Vec<(String, bool)>,
}

pub fn linked(cwd: &Path) -> Linked {
    let c = config();
    let github = gh_accounts();
    let repo = if github.is_empty() { None } else { gh_who(cwd) };
    Linked {
        github,
        repo,
        linear: secret("linear").is_some(),
        linear_team: c.linear_team.map(|t| t.1),
        slack: secret("slack").map(|s| if s.starts_with("https://") { "webhook" } else { "bot" }),
        slack_channel: c.slack_channel.clone(),
        mcp: user_mcp().into_iter().map(|(k, _)| { let on = c.mcp_on.contains(&k); (k, on) }).collect(),
    }
}

impl Linked {
    /// One line per service, in words a person (or an agent relaying to one) can use.
    pub fn describe(&self) -> String {
        let gh = match (&self.repo, self.github.is_empty()) {
            (_, true) => "GitHub   not connected".to_string(),
            (Some((repo, a)), _) => format!("GitHub   connected · {repo} as {a}"),
            (None, _) => format!("GitHub   connected as {} · this folder has no GitHub remote", self.github.join(", ")),
        };
        let lin = match (self.linear, &self.linear_team) {
            (true, Some(k)) => format!("Linear   connected · team {k}"),
            (true, None) => "Linear   connected · no team chosen yet".into(),
            _ => "Linear   not connected".into(),
        };
        let sl = match self.slack {
            Some("webhook") => "Slack    connected (incoming webhook)".to_string(),
            Some(_) => format!("Slack    connected (bot) · channel {}", self.slack_channel.as_deref().unwrap_or("not set")),
            None => "Slack    not connected".into(),
        };
        let mcp = if self.mcp.is_empty() {
            "MCP      none found in ~/.claude.json".to_string()
        } else {
            let v: Vec<String> = self.mcp.iter().map(|(k, on)| format!("{}{k}", if *on { "● " } else { "○ " })).collect();
            format!("MCP      {}", v.join("  "))
        };
        format!("{gh}\n{lin}\n{sl}\n{mcp}")
    }
}

/// What the person pastes for a service, and where to get it.
pub fn key_prompt(service: &str) -> (&'static str, &'static str) {
    match service {
        "linear" => ("Linear API key", "Linear › Settings › Security & access › Personal API keys"),
        _ => ("Slack webhook URL or xoxb- bot token", "api.slack.com/apps › your app › Incoming Webhooks"),
    }
}

// ---------- the user's own MCP servers ----------

/// MCP servers from ~/.claude.json (name, config), for the Connect list.
pub fn user_mcp() -> Vec<(String, Value)> {
    let Some(home) = std::env::var_os("HOME") else { return Vec::new() };
    let path = Path::new(&home).join(".claude.json");
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let mut out: Vec<(String, Value)> = v["mcpServers"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    out.retain(|(k, _)| k != "kiln");
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The servers the user switched on, with their configs.
pub fn enabled_mcp() -> Vec<(String, Value)> {
    let on = config().mcp_on;
    if on.is_empty() {
        return Vec::new();
    }
    user_mcp().into_iter().filter(|(k, _)| on.contains(k)).collect()
}

/// Tool schemas the agents see (forwarded to the app over the socket).
pub fn schemas() -> Vec<Value> {
    let s = |p: Value, req: &[&str]| json!({"type": "object", "properties": p, "required": req});
    vec![
        json!({"name": "github_issues", "description": "List open GitHub issues in this repo (optional search query). Use before filing to avoid duplicates.", "inputSchema": s(json!({"query": {"type": "string"}}), &[])}),
        json!({"name": "github_ci", "description": "Recent CI (GitHub Actions) runs for this repo with status and conclusion.", "inputSchema": s(json!({}), &[])}),
        json!({"name": "github_issue_create", "description": "Open a GitHub issue in this repo. Include a fingerprint: a short stable id for the problem (e.g. failing test name) so it is never filed twice. kiln may ask the user first.", "inputSchema": s(json!({"title": {"type": "string"}, "body": {"type": "string"}, "fingerprint": {"type": "string"}}), &["title", "body"])}),
        json!({"name": "github_pr", "description": "Push the current kiln/* branch and open a pull request. Commit your work first. Put 'Fixes #N' in the body when it fixes an issue. Never merges.", "inputSchema": s(json!({"title": {"type": "string"}, "body": {"type": "string"}}), &["title", "body"])}),
        json!({"name": "linear_issues", "description": "Search Linear issues by title.", "inputSchema": s(json!({"query": {"type": "string"}}), &["query"])}),
        json!({"name": "linear_create", "description": "Create a Linear issue in the user's chosen team.", "inputSchema": s(json!({"title": {"type": "string"}, "description": {"type": "string"}}), &["title"])}),
        json!({"name": "slack_post", "description": "Post a short message to the user's chosen Slack channel.", "inputSchema": s(json!({"text": {"type": "string"}}), &["text"])}),
    ]
}

pub const NAMES: [&str; 7] = ["github_issues", "github_ci", "github_issue_create", "github_pr", "linear_issues", "linear_create", "slack_post"];

pub fn read_only(op: &str) -> bool {
    matches!(op, "github_issues" | "github_ci" | "linear_issues")
}

/// Bash a standing agent must not run itself: publishing goes through github_pr.
pub fn forbidden_bash(cmd: &str) -> bool {
    let c = format!(" {} ", cmd.replace(['\n', ';', '&', '|', '(', ')'], " "));
    c.contains(" git push ") || c.contains(" gh ") || c.contains(" hub ") || c.contains("git push")
}

/// Commands an autopilot agent may run without asking: checks and local git on
/// kiln/* branches. Anything with shell plumbing (pipes, redirects, `;`,
/// substitution) asks.
pub fn autopilot_bash(cmd: &str) -> bool {
    if cmd.contains([';', '|', '`', '>', '<', '\n']) || cmd.contains("$(") || forbidden_bash(cmd) {
        return false;
    }
    const OK: [&str; 22] = [
        "cargo test", "cargo check", "cargo clippy", "cargo fmt", "cargo build", "npm test", "npm run test", "npm run lint", "pnpm test", "yarn test", "pytest",
        "python -m pytest", "go test", "go vet", "make test", "git status", "git diff", "git log", "git add", "git commit", "git switch -c kiln/", "git checkout -b kiln/",
    ];
    cmd.split("&&").map(str::trim).all(|part| !part.is_empty() && OK.iter().any(|p| part == p.trim_end_matches('/') || part.starts_with(&format!("{p} ")) || (p.ends_with('/') && part.starts_with(p))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_and_hooks() {
        let s = redact("token ghp_abcdefghijklmnop and xoxb-1234567890-abc hook https://hooks.slack.com/services/T/B/x end");
        assert!(!s.contains("ghp_abc") && !s.contains("xoxb-123") && !s.contains("hooks.slack"), "{s}");
        assert!(s.ends_with(" end"));
        assert_eq!(redact("gh_ is fine"), "gh_ is fine");
    }

    #[test]
    fn standing_bash_cannot_push() {
        assert!(forbidden_bash("git push origin main"));
        assert!(forbidden_bash("cargo test && git push"));
        assert!(forbidden_bash("gh pr merge 3"));
        assert!(!forbidden_bash("cargo test"));
        assert!(!forbidden_bash("git status"));
    }

    #[test]
    fn autopilot_runs_checks_only() {
        assert!(autopilot_bash("cargo test"));
        assert!(autopilot_bash("git switch -c kiln/fix-parse && cargo test -q"));
        assert!(autopilot_bash("git commit -am \"fix\""));
        assert!(!autopilot_bash("rm -rf target"));
        assert!(!autopilot_bash("cargo test; rm -rf /"));
        assert!(!autopilot_bash("git switch main"));
        assert!(!autopilot_bash("cargo test && git push"));
        assert!(!autopilot_bash("cargo testx"));
    }

    #[test]
    fn curl_config_quotes() {
        assert_eq!(quote("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
    }

    #[test]
    fn describes_connections_without_secrets() {
        let off = Linked::default().describe();
        assert!(off.contains("GitHub   not connected") && off.contains("Linear   not connected") && off.contains("Slack    not connected"));
        let on = Linked {
            github: vec!["octo".into()],
            repo: Some(("octo/demo".into(), "octo".into())),
            linear: true,
            linear_team: Some("ENG".into()),
            slack: Some("bot"),
            slack_channel: Some("#eng".into()),
            mcp: vec![("pencil".into(), true), ("bili".into(), false)],
        }
        .describe();
        assert!(on.contains("octo/demo as octo"), "{on}");
        assert!(on.contains("team ENG") && on.contains("channel #eng"), "{on}");
        assert!(on.contains("● pencil") && on.contains("○ bili"), "{on}");
        assert_eq!(key_prompt("linear").0, "Linear API key");
    }
}

#[cfg(test)]
mod shim_tests {
    use super::*;

    /// File, dedupe and cap issues, and open a PR, against a fake `gh` and a local remote.
    #[test]
    fn standing_issue_flow_against_fake_gh() {
        let tmp = std::env::temp_dir().join(format!("kiln-int-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (bin, repo, data, bare) = (tmp.join("bin"), tmp.join("repo"), tmp.join("data"), tmp.join("bare.git"));
        for d in [&bin, &repo, &data] {
            std::fs::create_dir_all(d).unwrap();
        }
        let log = tmp.join("gh.log");
        // Fake gh: logs argv; "issue list" finds the fingerprint only once an issue was created.
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$1 $2\" in\n\"auth status\") echo '  ✓ Logged in to github.com account octo (keyring)';;\n\"auth token\") echo tok;;\n\"issue list\") grep -q 'issue create' {log} && echo https://github.com/octo/demo/issues/1; true;;\n\"issue create\") echo https://github.com/octo/demo/issues/1;;\n\"pr list\") echo 0;;\n\"pr create\") echo https://github.com/octo/demo/pull/2;;\nesac\n",
            log = log.display()
        );
        std::fs::write(bin.join("gh"), script).unwrap();
        std::process::Command::new("chmod").args(["+x"]).arg(bin.join("gh")).status().unwrap();
        let git = |dir: &Path, a: &[&str]| assert!(std::process::Command::new("git").args(a).current_dir(dir).output().unwrap().status.success(), "{a:?}");
        git(&tmp, &["init", "-q", "--bare", bare.to_str().unwrap()]);
        git(&repo, &["init", "-q"]);
        git(&repo, &["-c", "user.email=a@b", "-c", "user.name=a", "commit", "-q", "--allow-empty", "-m", "x"]);
        git(&repo, &["remote", "add", "origin", "https://github.com/octo/demo.git"]);
        // SAFETY: only this test reads gh or connect.json; nothing else sets these.
        unsafe { std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())) };
        unsafe { std::env::set_var("KILN_DATA", &data) };

        let a = json!({"title": "test x fails", "body": "see log ghp_abcdefghijklmnop", "fingerprint": "test-x"});
        assert!(call("github_issue_create", &json!({"title": "t", "body": "b"}), &repo, true).unwrap_err().contains("fingerprint"));
        assert!(call("github_issue_create", &a, &repo, true).unwrap().contains("issues/1"));
        assert!(call("github_issue_create", &a, &repo, true).unwrap().starts_with("already filed"));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert_eq!(logged.matches("issue create").count(), 1);
        assert!(!logged.contains("ghp_abc"), "token leaked to GitHub: {logged}");

        // Daily cap: a different problem still files, the third is refused.
        std::fs::write(&log, "").unwrap();
        assert!(call("github_issue_create", &json!({"title": "y", "body": "b", "fingerprint": "y"}), &repo, true).is_ok());
        std::fs::write(&log, "").unwrap();
        assert!(call("github_issue_create", &json!({"title": "z", "body": "b", "fingerprint": "z"}), &repo, true).unwrap_err().contains("daily limit"));

        // PRs only from kiln/* branches, pushed to the remote, never forced.
        assert!(call("github_pr", &json!({"title": "fix", "body": "Fixes #1"}), &repo, true).unwrap_err().contains("kiln/"));
        git(&repo, &["switch", "-q", "-c", "kiln/fix-x"]);
        git(&repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]);
        // origin is now local, so github_pr can't find the repo; call the inner fn with the name.
        assert!(github("github_pr", &json!({"title": "fix", "body": "Fixes #1"}), &repo, "octo/demo", true).unwrap().contains("pull/2"));
        let pushed = std::process::Command::new("git").args(["branch", "--list", "kiln/fix-x"]).current_dir(&bare).output().unwrap();
        assert!(String::from_utf8_lossy(&pushed.stdout).contains("kiln/fix-x"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
