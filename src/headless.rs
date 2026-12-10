//! Headless CLI runner (`kiln run`) for one-shot prompts, goal loops, standing jobs,
//! Harness² self-evolution, and CI.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use serde_json::{json, Value};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::app::{Block, ThreadMeta, ToolState};
use crate::drive::{self, Drive};
use crate::event::{AgentEvent, ApprovalReq, Cmd, Msg, ThreadId};
use crate::kernel::{Kernel, Reply};
use crate::provider::{self, Kind, Spec};
use crate::standing::{self, Card, Standing};
use crate::store::Store;

pub const HELP: &str = "\
kiln run — run a coding agent headlessly for CI, goal loops, or standing jobs

USAGE:
  kiln run [OPTIONS] <prompt...>
  kiln run [OPTIONS] --goal <text> [--check <cmd>] [--budget <n>]
  kiln run [OPTIONS] --standing <room_id|all>
  kiln run [OPTIONS] --evolve [--k <n>] [--mode sequential|parallel] [--check <cmd>] <task...>

OPTIONS:
  -a, --agent <name>         Agent provider: claude (default), codex, agy, opencode,
                             a preset (cursor, copilot, grok, ...), or agents.json entry
  -m, --model <model>        Model id override
  -d, --dir <path>           Working directory (default: current directory)
      --auto                 Auto-allow risky tools (write, edit, bash, integrations,
                             memory upsert/remove, skill create/patch/delete)
      --ephemeral            Do not read/write kiln.db (invalid with --standing or --evolve)
      --goal <text>          Run a goal loop until --check passes or agent says GOAL MET
      --check <cmd>          Goal: shell command after each turn (requires --goal).
                             Evolve: Harness² verification gate (requires --evolve).
      --budget <n>           Maximum turns for --goal (default: 8; requires --goal)
      --standing <id|all>    Run due standing job(s) from Store and record runs_today/note/cards
      --force                Run specified --standing job(s) even if next run is in the future
      --evolve               Evolve this project's harness on the task (Harness²), then adopt on ADOPT
      --k <n>                Sequential rounds or parallel candidates (default: 1; requires --evolve)
      --mode <mode>          sequential (default) or parallel (requires --evolve)
  -h, --help                 Show this help message

POLICY:
  Read-only tools (read, grep, glob, ls, github_issues, github_ci, linear_issues) and
  read-only memory/skill actions (memory_manage read|list, skill_manage list|read) are
  always allowed. Without --auto, mutating tools, including memory upsert/remove and
  skill create/patch/delete, are denied unless a standing room's autopilot allows them.

EXIT STATUS:
  0  Turn, goal, standing, or evolve run succeeded (KEEP keeps the baseline;
     no standing jobs due is success)
  1  Invalid arguments, provider error/exit, goal budget exhausted, or harness evolution failed";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StandingTarget {
    All,
    Room(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    Help,
    Prompt(String),
    Goal {
        text: String,
        check: Option<String>,
        budget: u32,
    },
    Standing(StandingTarget),
    /// Harness² self-evolution (`kiln run --evolve`).
    Evolve {
        task: String,
        k: usize,
        harness_mode: crate::harness::Mode,
        check: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOpts {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub dir: Option<PathBuf>,
    pub auto: bool,
    pub ephemeral: bool,
    pub force: bool,
    pub mode: Mode,
}

/// Parse arguments after `kiln run`.
pub fn parse_args(args: &[String]) -> Result<RunOpts, String> {
    let mut agent: Option<String> = None;
    let mut model: Option<String> = None;
    let mut dir: Option<PathBuf> = None;
    let mut auto = false;
    let mut ephemeral = false;
    let mut force = false;
    let mut goal: Option<String> = None;
    let mut check: Option<String> = None;
    let mut budget: Option<u32> = None;
    let mut standing_target: Option<StandingTarget> = None;
    let mut evolve = false;
    let mut evolve_k: Option<usize> = None;
    let mut evolve_mode: Option<crate::harness::Mode> = None;
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut rest_positional = false;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if rest_positional {
            prompt_parts.push(a.clone());
            i += 1;
            continue;
        }
        if a == "--" {
            rest_positional = true;
            i += 1;
            continue;
        }
        if a == "-h" || a == "--help" {
            return Ok(RunOpts {
                agent,
                model,
                dir,
                auto,
                ephemeral,
                force,
                mode: Mode::Help,
            });
        }

        let next_val = |flag: &str, inline: Option<&str>, idx: &mut usize| -> Result<String, String> {
            if let Some(v) = inline {
                return Ok(v.to_string());
            }
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };

        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (a.as_str(), None),
        };

        match flag {
            "-a" | "--agent" => agent = Some(next_val(flag, inline, &mut i)?),
            "-m" | "--model" => model = Some(next_val(flag, inline, &mut i)?),
            "-d" | "--dir" | "--cwd" => dir = Some(PathBuf::from(next_val(flag, inline, &mut i)?)),
            "--auto" if inline.is_none() => auto = true,
            "--ephemeral" if inline.is_none() => ephemeral = true,
            "--force" if inline.is_none() => force = true,
            "--goal" => goal = Some(next_val(flag, inline, &mut i)?),
            "--check" => check = Some(next_val(flag, inline, &mut i)?),
            "--budget" => {
                let raw = next_val(flag, inline, &mut i)?;
                let n: u32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --budget {raw:?}: expected positive integer"))?;
                if n == 0 {
                    return Err("--budget must be at least 1".into());
                }
                budget = Some(n);
            }
            "--standing" => {
                let raw = next_val(flag, inline, &mut i)?;
                standing_target = Some(parse_standing_target(&raw)?);
            }
            "--evolve" if inline.is_none() => evolve = true,
            "--k" => {
                let raw = next_val(flag, inline, &mut i)?;
                let n: usize = raw
                    .parse()
                    .map_err(|_| format!("invalid --k {raw:?}: expected an integer >= 1"))?;
                if n == 0 {
                    return Err("--k must be at least 1".into());
                }
                evolve_k = Some(n.clamp(1, 16));
            }
            "--mode" => {
                let raw = next_val(flag, inline, &mut i)?;
                evolve_mode = Some(parse_evolve_mode(&raw)?);
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option: {a} (see `kiln run --help`)"));
            }
            _ => prompt_parts.push(a.clone()),
        }
        i += 1;
    }

    let prompt = prompt_parts.join(" ");
    let has_prompt = !prompt.trim().is_empty();

    if evolve_k.is_some() && !evolve {
        return Err("--k requires --evolve".into());
    }
    if evolve_mode.is_some() && !evolve {
        return Err("--mode requires --evolve".into());
    }
    let selected = usize::from(standing_target.is_some()) + usize::from(goal.is_some()) + usize::from(evolve);
    if selected > 1 {
        return Err("--evolve, --goal, and --standing are mutually exclusive".into());
    }

    if let Some(target) = standing_target {
        if goal.is_some() || check.is_some() || budget.is_some() || has_prompt {
            return Err("--standing cannot be combined with --goal, --check, --budget, or a prompt".into());
        }
        if ephemeral {
            return Err("--standing requires Store and cannot be used with --ephemeral".into());
        }
        return Ok(RunOpts {
            agent,
            model,
            dir,
            auto,
            ephemeral,
            force,
            mode: Mode::Standing(target),
        });
    }

    if evolve {
        if ephemeral {
            return Err("--evolve requires Store and cannot be used with --ephemeral".into());
        }
        if budget.is_some() {
            return Err("--budget requires --goal".into());
        }
        if !has_prompt {
            return Err("--evolve requires a task (see `kiln run --help`)".into());
        }
        if let Some(ref c) = check {
            if c.trim().is_empty() {
                return Err("--check command cannot be empty".into());
            }
        }
        return Ok(RunOpts {
            agent,
            model,
            dir,
            auto,
            ephemeral,
            force,
            mode: Mode::Evolve {
                task: prompt.trim().to_string(),
                k: evolve_k.unwrap_or(1),
                harness_mode: evolve_mode.unwrap_or(crate::harness::Mode::Sequential),
                check: check.map(|c| c.trim().to_string()),
            },
        });
    }

    if let Some(text) = goal {
        if text.trim().is_empty() {
            return Err("--goal text cannot be empty".into());
        }
        if has_prompt {
            return Err("--goal cannot be combined with a positional prompt".into());
        }
        if let Some(ref c) = check {
            if c.trim().is_empty() {
                return Err("--check command cannot be empty".into());
            }
        }
        return Ok(RunOpts {
            agent,
            model,
            dir,
            auto,
            ephemeral,
            force,
            mode: Mode::Goal {
                text: text.trim().to_string(),
                check: check.map(|c| c.trim().to_string()),
                budget: budget.unwrap_or(drive::GOAL_BUDGET),
            },
        });
    }

    if check.is_some() || budget.is_some() {
        return Err("--check requires --goal or --evolve; --budget requires --goal".into());
    }

    if !has_prompt {
        return Err("missing prompt, --goal, --standing, or --evolve (see `kiln run --help`)".into());
    }

    Ok(RunOpts {
        agent,
        model,
        dir,
        auto,
        ephemeral,
        force,
        mode: Mode::Prompt(prompt),
    })
}

fn parse_evolve_mode(raw: &str) -> Result<crate::harness::Mode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sequential" => Ok(crate::harness::Mode::Sequential),
        "parallel" => Ok(crate::harness::Mode::Parallel),
        _ => Err(format!("invalid --mode {raw:?}: expected sequential or parallel")),
    }
}

fn parse_standing_target(raw: &str) -> Result<StandingTarget, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok(StandingTarget::All);
    }
    trimmed
        .parse::<u64>()
        .map(StandingTarget::Room)
        .map_err(|_| format!("invalid --standing target {raw:?}: expected 'all' or a numeric room id"))
}

/// Resolve an agent name into a `provider::Kind`.
pub fn resolve_kind(name: &str) -> anyhow::Result<Kind> {
    let trimmed = name.trim();
    let lower = trimmed.to_lowercase();
    if let Some(k) = Kind::parse(&lower) {
        return Ok(k);
    }
    let agents = crate::app::load_agents();
    if let Some(cmd) = agents.get(&lower).or_else(|| agents.get(trimmed)) {
        return Ok(Kind::Acp {
            name: lower,
            cmd: cmd.clone(),
        });
    }
    if let Some(k) = provider::preset(&lower) {
        return Ok(k);
    }
    anyhow::bail!(
        "unknown agent {name:?} (expected claude, codex, agy, opencode, a preset, or an entry in agents.json)"
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolPolicy {
    Allow,
    AutopilotAllow,
    Deny(String),
}

fn in_worktrees(cwd: &Path, worktrees_dir: &Path) -> bool {
    let logical = !cwd.components().any(|c| matches!(c, std::path::Component::ParentDir))
        && cwd.starts_with(worktrees_dir)
        && cwd != worktrees_dir;
    if !logical {
        return false;
    }
    if let (Ok(c_cwd), Ok(c_wt)) = (std::fs::canonicalize(cwd), std::fs::canonicalize(worktrees_dir)) {
        return c_cwd.starts_with(&c_wt) && c_cwd != c_wt;
    }
    true
}

fn evolve_read_only(name: &str, args: &Value) -> bool {
    let action = args["action"].as_str().unwrap_or("").trim();
    match name {
        "memory_manage" => matches!(action, "read" | "list"),
        "skill_manage" => matches!(action, "list" | "read"),
        _ => false,
    }
}

/// Decide whether a `kiln mcp` tool call (`tools.rs` / `integrations.rs`) is permitted in headless mode.
pub fn check_tool_policy(
    name: &str,
    args: &Value,
    cwd: &Path,
    auto: bool,
    standing: Option<&Standing>,
    worktrees_dir: &Path,
) -> ToolPolicy {
    if standing.is_some() && name == "bash" {
        let cmd = args["command"].as_str().unwrap_or("");
        if crate::integrations::forbidden_bash(cmd) {
            return ToolPolicy::Deny(
                "Standing agents don't push or call gh themselves. Commit, then use github_pr (it pushes your kiln/* branch) or github_issue_create.".into(),
            );
        }
    }
    if crate::tools::is_read_only_call(name, args, cwd)
        || crate::integrations::read_only(name)
        || evolve_read_only(name, args)
    {
        return ToolPolicy::Allow;
    }
    if let Some(st) = standing {
        let autopilot = st.autopilot && in_worktrees(cwd, worktrees_dir);
        let scope_is_user = args["scope"]
            .as_str()
            .map(str::trim)
            .is_some_and(|s| s.eq_ignore_ascii_case("user"));
        let pilot_ok = autopilot
            && match name {
                "write" | "edit" => crate::tools::inside(cwd, args["path"].as_str().unwrap_or("/")),
                "bash" => crate::integrations::autopilot_bash(args["command"].as_str().unwrap_or("")),
                "github_issue_create" => !st.public,
                "github_pr" | "linear_create" | "slack_post" => true,
                "memory_manage" | "skill_manage" => !scope_is_user,
                _ => false,
            };
        if pilot_ok {
            return ToolPolicy::AutopilotAllow;
        }
    }
    if auto {
        return ToolPolicy::Allow;
    }
    ToolPolicy::Deny(format!(
        "tool '{name}' denied in headless mode without --auto"
    ))
}

/// Decide the response value for a provider-level `ApprovalReq`.
pub fn decide_approval(req: &ApprovalReq, auto: bool) -> Value {
    if auto {
        if let Some(allow) = &req.allow {
            return allow.clone();
        }
    }
    req.choices
        .iter()
        .find(|c| c.key == 'n')
        .or_else(|| req.choices.last())
        .map(|c| c.value.clone())
        .unwrap_or_else(|| json!("deny"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalOutcome {
    Met { turns: u32, reason: String },
    Exhausted { turns: u32, reason: String },
    Continue { next_prompt: String },
}

/// Evaluate a completed goal turn against `Drive::Goal` termination rules.
pub fn evaluate_goal_turn(
    goal: &mut Drive,
    turn_failed: bool,
    reply: &str,
    check_result: Option<(bool, &str)>,
) -> GoalOutcome {
    let Drive::Goal {
        text,
        check,
        turns,
        budget,
        status,
        paused,
    } = goal
    else {
        return GoalOutcome::Exhausted {
            turns: 0,
            reason: "expected Drive::Goal".into(),
        };
    };

    if turn_failed {
        *paused = true;
        *status = "turn failed".into();
        return GoalOutcome::Exhausted {
            turns: *turns,
            reason: format!("turn {turns} failed"),
        };
    }

    if let Some(cmd) = check.as_deref() {
        let (passed, out) = check_result.unwrap_or((false, "check was not run"));
        if passed {
            *status = "met".into();
            return GoalOutcome::Met {
                turns: *turns,
                reason: format!("`{cmd}` passes"),
            };
        }
        if *turns >= *budget {
            *paused = true;
            *status = format!("check failing after {turns} turns");
            return GoalOutcome::Exhausted {
                turns: *turns,
                reason: format!("goal not met after {turns} turns; `{cmd}` still fails"),
            };
        }
        *status = "check failing".into();
        return GoalOutcome::Continue {
            next_prompt: drive::retry_prompt(text, Some(cmd), Some(out)),
        };
    }

    if drive::says_met(reply) {
        *status = "met".into();
        return GoalOutcome::Met {
            turns: *turns,
            reason: "agent reported GOAL MET".into(),
        };
    }

    if *turns >= *budget {
        *paused = true;
        *status = format!("not met after {turns} turns");
        return GoalOutcome::Exhausted {
            turns: *turns,
            reason: format!("goal not met after {turns} turns (agent did not report GOAL MET)"),
        };
    }

    *status = "working".into();
    GoalOutcome::Continue {
        next_prompt: drive::retry_prompt(text, None, None),
    }
}

/// Entrypoint for `kiln run ...`.
pub async fn cli(args: &[String]) -> anyhow::Result<()> {
    let opts = parse_args(args).map_err(|e| anyhow!("{e}"))?;
    if matches!(opts.mode, Mode::Help) {
        println!("{HELP}");
        return Ok(());
    }
    run_opts(opts).await
}

async fn run_opts(opts: RunOpts) -> anyhow::Result<()> {
    match &opts.mode {
        Mode::Help => {
            println!("{HELP}");
            Ok(())
        }
        Mode::Standing(target) => {
            let store = Store::open()?;
            run_standing(&opts, target.clone(), store).await
        }
        Mode::Prompt(prompt) => {
            let cwd = resolve_dir(opts.dir.as_deref())?;
            let kind = match opts.agent.as_deref() {
                Some(a) => resolve_kind(a)?,
                None => Kind::Claude,
            };
            let store = if opts.ephemeral { None } else { Store::open().ok() };
            run_prompt(&opts, kind, cwd, prompt.clone(), store).await
        }
        Mode::Goal { text, check, budget } => {
            let cwd = resolve_dir(opts.dir.as_deref())?;
            let kind = match opts.agent.as_deref() {
                Some(a) => resolve_kind(a)?,
                None => Kind::Claude,
            };
            let store = if opts.ephemeral { None } else { Store::open().ok() };
            run_goal(&opts, kind, cwd, text.clone(), check.clone(), *budget, store).await
        }
        Mode::Evolve { task, k, harness_mode, check } => {
            let cwd = resolve_dir(opts.dir.as_deref())?;
            let kind = match opts.agent.as_deref() {
                Some(a) => resolve_kind(a)?,
                None => Kind::Claude,
            };
            let store = Store::open()?;
            run_evolve(
                kind,
                cwd,
                opts.model.clone(),
                task.clone(),
                *k,
                *harness_mode,
                check.clone(),
                store,
            )
            .await
        }
    }
}

fn resolve_dir(dir: Option<&Path>) -> anyhow::Result<PathBuf> {
    let p = match dir {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir()?,
    };
    Ok(p.canonicalize()?)
}

/// RAII guard for the temporary Unix socket and its private directory.
struct SockGuard {
    path: PathBuf,
    accept_task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for SockGuard {
    fn drop(&mut self) {
        self.accept_task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Owner-only directory (`0700`) created with that mode, so the socket path is
/// not a predictable name in `/tmp` and is never briefly world-accessible.
fn private_sock_dir() -> Option<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("kiln-run-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    Some(dir)
}

fn bind_socket(out: UnboundedSender<Msg>) -> Option<(PathBuf, SockGuard)> {
    let dir = private_sock_dir()?;
    let path = dir.path().join("kiln.sock");
    let listener = tokio::net::UnixListener::bind(&path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve_link(stream, out.clone()));
        }
    });
    Some((
        path.clone(),
        SockGuard {
            path,
            accept_task,
            _dir: dir,
        },
    ))
}

/// Ctrl-C ends a standing run immediately. Any other turn error is recorded
/// and later due rooms still run.
fn standing_interrupted(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| cause.to_string() == "interrupted")
}

fn push_standing_failure(failures: &mut Vec<String>, room: ThreadId, err: &anyhow::Error) -> anyhow::Result<()> {
    if standing_interrupted(err) {
        anyhow::bail!("interrupted");
    }
    failures.push(format!("room #{room}: {err:#}"));
    Ok(())
}

async fn serve_link(stream: tokio::net::UnixStream, out: UnboundedSender<Msg>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (r, mut w) = stream.into_split();
    let mut line = String::new();
    if BufReader::new(r).read_line(&mut line).await.is_err() {
        return;
    }
    let Ok(req) = serde_json::from_str::<Value>(&line) else { return };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let reply = if out.send(Msg::Delegate(req, tx)).is_err() {
        json!({"error": "kiln headless runner is closing"})
    } else {
        rx.await
            .unwrap_or_else(|_| json!({"error": "kiln headless runner closed the request"}))
    };
    let mut s = reply.to_string();
    s.push('\n');
    let _ = w.write_all(s.as_bytes()).await;
}

struct HeadlessContext {
    room_id: ThreadId,
    cwd: PathBuf,
    auto: bool,
    standing: Option<Standing>,
    store: Option<Store>,
    cards: Vec<Card>,
    posted_card: bool,
    kernel: Option<Kernel>,
    /// Durable-memory directory (`USER.md`, `memory/`). Tests pass a temp dir.
    data_dir: PathBuf,
    /// User skill config dir (`~/.config/kiln`). Project skills use `cwd`'s git root.
    user_kiln: PathBuf,
}

fn kiln_dirs() -> (PathBuf, PathBuf) {
    (crate::store::data_dir(), crate::memory::user_kiln_dir())
}

fn evolve_write_allowed(
    auto: bool,
    standing: Option<&Standing>,
    cwd: &Path,
    worktrees_dir: &Path,
    scope: Option<&str>,
) -> Result<(), String> {
    if auto {
        return Ok(());
    }
    let is_user_scope = scope.map(str::trim).is_some_and(|s| s.eq_ignore_ascii_case("user"));
    if standing.is_some_and(|st| st.autopilot) && in_worktrees(cwd, worktrees_dir) {
        if is_user_scope {
            return Err("on scope \"user\" denied for standing autopilot without --auto".into());
        }
        return Ok(());
    }
    Err("denied in headless mode without --auto or standing autopilot in worktrees".into())
}

fn evolve_scope(cwd: &Path, raw: Option<&str>) -> Result<crate::memory::Scope, String> {
    let scope = raw.unwrap_or("project").trim();
    let scope = if scope.is_empty() { "project" } else { scope };
    match scope.to_ascii_lowercase().as_str() {
        "user" => Ok(crate::memory::Scope::User),
        "project" => {
            let root = crate::git::root(cwd).unwrap_or_else(|| cwd.to_path_buf());
            Ok(crate::memory::Scope::Project {
                id: crate::todo::project_of(cwd),
                root,
            })
        }
        other => Err(format!("unknown scope {other:?}: expected \"user\" or \"project\"")),
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

fn format_memory_entries(entries: &[crate::memory::MemoryEntry]) -> String {
    if entries.is_empty() {
        return "no memory entries".into();
    }
    entries
        .iter()
        .map(|e| {
            if e.text.is_empty() {
                format!("## {}", e.key)
            } else {
                format!("## {}\n{}", e.key, e.text.trim_end())
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl HeadlessContext {
    fn handle_delegate(&mut self, req: Value, reply: Reply) {
        let op = req["op"].as_str().unwrap_or("").to_string();
        let mut args = req.clone();
        if let Some(o) = args.as_object_mut() {
            o.remove("op");
            o.remove("room");
        }

        if crate::todo::EVOLVE_TOOLS.contains(&op.as_str()) {
            let res = self.dispatch_evolve(&op, &args);
            let _ = reply.send(res);
            return;
        }

        if crate::tools::NAMES.contains(&op.as_str()) || crate::integrations::NAMES.contains(&op.as_str()) {
            let worktrees = self.data_dir.join("worktrees");
            match check_tool_policy(
                &op,
                &args,
                &self.cwd,
                self.auto,
                self.standing.as_ref(),
                &worktrees,
            ) {
                ToolPolicy::Allow | ToolPolicy::AutopilotAllow => {
                    let cwd = self.cwd.clone();
                    let standing = self.standing.is_some();
                    let summary = crate::tools::summary(&op, &args);
                    if summary.is_empty() {
                        eprintln!("[mcp] {op}");
                    } else {
                        eprintln!("[mcp] {op}: {}", provider::one_line(&summary, 120));
                    }
                    tokio::task::spawn_blocking(move || {
                        let res = if crate::integrations::NAMES.contains(&op.as_str()) {
                            crate::integrations::call(&op, &args, &cwd, standing)
                        } else {
                            crate::tools::run(&op, &args, &cwd)
                        };
                        let payload = match res {
                            Ok(text) => json!({"text": text}),
                            Err(e) => json!({"error": e}),
                        };
                        let _ = reply.send(payload);
                    });
                }
                ToolPolicy::Deny(reason) => {
                    eprintln!("[mcp] denied {op}: {reason}");
                    let _ = reply.send(json!({"error": reason}));
                }
            }
            return;
        }

        match op.as_str() {
            "python" => {
                if !self.auto {
                    let _ = reply.send(json!({"error": "python tool denied in headless mode without --auto"}));
                    return;
                }
                let code = args["code"].as_str().unwrap_or("").to_string();
                if code.trim().is_empty() {
                    let _ = reply.send(json!({"error": "code is empty"}));
                    return;
                }
                if !self.kernel.as_ref().is_some_and(Kernel::alive) {
                    self.kernel = Kernel::start(&self.cwd);
                }
                let Some(k) = self.kernel.as_ref() else {
                    let _ = reply.send(json!({"error": "couldn't start python3"}));
                    return;
                };
                if let Err(r) = k.run(code, reply) {
                    self.kernel = None;
                    let _ = r.send(json!({"error": "the python kernel exited"}));
                }
            }
            "card" => {
                let res = self.handle_card(&args);
                let _ = reply.send(res);
            }
            "connect" => {
                let action = args["action"].as_str().unwrap_or("");
                let res = if action == "status" {
                    json!({"text": crate::integrations::linked(&self.cwd).describe()})
                } else {
                    json!({"error": "connecting services requires interactive kiln UI"})
                };
                let _ = reply.send(res);
            }
            "agent_start" | "agent_wait" | "side_chat" => {
                let _ = reply.send(json!({"error": "sub-agent hand-off and side_chat are only available in interactive kiln"}));
            }
            other => {
                let _ = reply.send(json!({"error": format!("unknown request {other}")}));
            }
        }
    }

    fn dispatch_evolve(&self, op: &str, args: &Value) -> Value {
        let action = args["action"].as_str().unwrap_or("").trim();
        if action.is_empty() {
            return json!({"error": format!("{op} requires action")});
        }
        let write = matches!(
            (op, action),
            ("memory_manage", "upsert" | "remove") | ("skill_manage", "create" | "patch" | "delete")
        );
        let read = matches!(
            (op, action),
            ("memory_manage", "read" | "list") | ("skill_manage", "list" | "read")
        );
        if !read && !write {
            return json!({"error": format!("unknown {op} action {action:?}")});
        }
        if write {
            let worktrees = self.data_dir.join("worktrees");
            if let Err(detail) = evolve_write_allowed(
                self.auto,
                self.standing.as_ref(),
                &self.cwd,
                &worktrees,
                args["scope"].as_str(),
            ) {
                let reason = format!("{op} {action} {detail}");
                eprintln!("[mcp] denied {op} {action}: {reason}");
                return json!({"error": reason});
            }
        }
        eprintln!("[mcp] {op} {action}");
        match self.run_evolve_action(op, action, args) {
            Ok(text) => json!({"text": text}),
            Err(e) => json!({"error": e}),
        }
    }

    fn run_evolve_action(&self, op: &str, action: &str, args: &Value) -> Result<String, String> {
        let scope = evolve_scope(&self.cwd, args["scope"].as_str())?;
        match (op, action) {
            ("memory_manage", "read") => self.memory_read(&scope, args),
            ("memory_manage", "list") => self.memory_list(&scope),
            ("memory_manage", "upsert") => self.memory_upsert(&scope, args),
            ("memory_manage", "remove") => self.memory_remove(&scope, args),
            ("skill_manage", "list") => self.skill_list(&scope),
            ("skill_manage", "read") => self.skill_read(&scope, args),
            ("skill_manage", "create") => self.skill_create(&scope, args),
            ("skill_manage", "patch") => self.skill_patch(&scope, args),
            ("skill_manage", "delete") => self.skill_delete(&scope, args),
            _ => Err(format!("unknown {op} action {action:?}")),
        }
    }

    fn memory_read(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let entries = crate::memory::read_memory_at(&self.data_dir, scope).map_err(|e| format!("{e:#}"))?;
        if let Some(key) = arg_str(args, "key") {
            return match entries.iter().find(|e| e.key == key) {
                Some(e) if e.text.is_empty() => Ok(format!("## {key}")),
                Some(e) => Ok(format!("## {key}\n{}", e.text.trim_end())),
                None => Ok(format!("no memory entry {key}")),
            };
        }
        Ok(format_memory_entries(&entries))
    }

    fn memory_list(&self, scope: &crate::memory::Scope) -> Result<String, String> {
        let keys = crate::memory::list_memory_at(&self.data_dir, scope).map_err(|e| format!("{e:#}"))?;
        if keys.is_empty() {
            Ok("no memory entries".into())
        } else {
            Ok(keys.join("\n"))
        }
    }

    fn memory_upsert(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let key = arg_str(args, "key").ok_or_else(|| "upsert requires key".to_string())?;
        let Some(entry) = args.get("entry").and_then(|v| v.as_str()) else {
            return Err("upsert requires entry".into());
        };
        crate::memory::upsert_memory_at(&self.data_dir, scope, key, entry).map_err(|e| format!("{e:#}"))?;
        Ok(format!("remembered {key}"))
    }

    fn memory_remove(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let key = arg_str(args, "key").ok_or_else(|| "remove requires key".to_string())?;
        let removed = crate::memory::remove_memory_at(&self.data_dir, scope, key).map_err(|e| format!("{e:#}"))?;
        if removed {
            Ok(format!("removed {key}"))
        } else {
            Ok(format!("no memory entry {key}"))
        }
    }

    fn skill_list(&self, scope: &crate::memory::Scope) -> Result<String, String> {
        let skills = crate::memory::list_skills_at(&self.user_kiln, scope).map_err(|e| format!("{e:#}"))?;
        if skills.is_empty() {
            Ok("no skills".into())
        } else {
            Ok(crate::memory::format_skills_index(&skills))
        }
    }

    fn skill_read(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let name = arg_str(args, "name").ok_or_else(|| "read requires name".to_string())?;
        let skill = crate::memory::read_skill_at(&self.user_kiln, scope, name).map_err(|e| format!("{e:#}"))?;
        let mut text = format!("# {}\n", skill.name);
        if !skill.description.is_empty() {
            text.push('\n');
            text.push_str(&skill.description);
            text.push('\n');
        }
        if !skill.body.is_empty() {
            text.push('\n');
            text.push_str(skill.body.trim_end());
            text.push('\n');
        }
        Ok(text)
    }

    fn skill_create(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let name = arg_str(args, "name").ok_or_else(|| "create requires name".to_string())?;
        let draft = crate::memory::SkillDraft {
            name: name.to_string(),
            description: args["description"].as_str().unwrap_or("").to_string(),
            tags: Vec::new(),
            body: args["content"].as_str().unwrap_or("").to_string(),
        };
        let skill = crate::memory::create_skill_at(&self.user_kiln, scope, name, &draft).map_err(|e| format!("{e:#}"))?;
        Ok(format!("created skill {} at {}", skill.slug, skill.path.display()))
    }

    fn skill_patch(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let name = arg_str(args, "name").ok_or_else(|| "patch requires name".to_string())?;
        let body = match (args["old"].as_str(), args["new"].as_str()) {
            (Some(old), Some(new)) => crate::memory::BodyPatch::ReplaceExact {
                from: old.to_string(),
                to: new.to_string(),
            },
            _ => {
                let Some(content) = args["content"].as_str() else {
                    return Err("patch requires old and new, or content".into());
                };
                crate::memory::BodyPatch::Overwrite(content.to_string())
            }
        };
        let patch = crate::memory::SkillPatch {
            name: None,
            description: args["description"].as_str().map(str::to_string),
            tags: None,
            body,
        };
        let skill = crate::memory::patch_skill_at(&self.user_kiln, scope, name, &patch).map_err(|e| format!("{e:#}"))?;
        Ok(format!("patched skill {} (version {})", skill.slug, skill.version))
    }

    fn skill_delete(&self, scope: &crate::memory::Scope, args: &Value) -> Result<String, String> {
        let name = arg_str(args, "name").ok_or_else(|| "delete requires name".to_string())?;
        let removed = crate::memory::delete_skill_at(&self.user_kiln, scope, name).map_err(|e| format!("{e:#}"))?;
        if removed {
            Ok(format!("deleted skill {name}"))
        } else {
            Ok(format!("no skill {name}"))
        }
    }

    fn handle_card(&mut self, args: &Value) -> Value {
        let q = args["question"].as_str().unwrap_or("").trim().to_string();
        if q.is_empty() {
            return json!({"error": "question is empty"});
        }
        let bullets: Vec<String> = args["facts"]
            .as_array()
            .or_else(|| args["bullets"].as_array())
            .map(|v| {
                v.iter()
                    .filter_map(|x| x.as_str())
                    .map(|x| provider::one_line(x, 160))
                    .filter(|x| !x.is_empty())
                    .take(4)
                    .collect()
            })
            .unwrap_or_default();
        let mut c = Card {
            id: 0,
            room: self.room_id,
            question: provider::one_line(&q, 240),
            bullets,
            recommend: provider::one_line(args["recommend"].as_str().unwrap_or(""), 160),
            at: crate::todo::now(),
            answer: None,
            snooze: None,
            delivered: false,
        };
        c.id = self
            .store
            .as_ref()
            .and_then(|st| st.save_card(&c).ok())
            .unwrap_or_else(|| self.cards.iter().map(|x| x.id).max().unwrap_or(0) + 1);
        let n = c.id;
        for old in self
            .cards
            .iter_mut()
            .filter(|o| o.room == self.room_id && o.answer.is_none())
        {
            old.answer = Some("(replaced by a newer card)".into());
            old.delivered = true;
            if let Some(st) = &self.store {
                let _ = st.save_card(old);
            }
        }
        self.cards.retain(|o| !o.delivered);
        eprintln!("[card #{n}] {} (recommend: {})", c.question, c.recommend);
        self.cards.push(c);
        self.posted_card = true;
        json!({"text": format!("Card {n} recorded. End your turn now.")})
    }
}

fn build_spec(
    kind: Kind,
    cwd: PathBuf,
    model: Option<String>,
    auto: bool,
    sock: Option<&Path>,
    room_id: ThreadId,
    meta: Option<&ThreadMeta>,
    handoff: Option<String>,
    store: Option<&Store>,
) -> Spec {
    let python = meta.is_some_and(|m| m.python);
    let orchestrate = meta.is_some_and(|m| m.orchestrate);
    let native = meta.is_some_and(|m| m.native);
    let own_tools = !native && !python && !orchestrate;
    let py_here = python && !orchestrate && crate::kernel::available();

    let mut link = Vec::new();
    if let Some(sock_path) = sock {
        link.push(("KILN_SOCK".into(), sock_path.display().to_string()));
        link.push(("KILN_ROOM".into(), room_id.to_string()));
        if py_here {
            link.push(("KILN_PY".into(), "1".into()));
        }
        if own_tools {
            link.push(("KILN_TOOLS".into(), "1".into()));
        }
        if meta.and_then(|m| m.standing.as_ref()).is_some() {
            link.push(("KILN_AGENTS".into(), "1".into()));
        }
    }

    let mut instructions = String::new();
    if python && !orchestrate {
        instructions.push_str(drive::PYTHON);
    }
    if meta.is_none_or(|m| m.session.is_none()) {
        if let Some(ctx) = handoff {
            if !instructions.is_empty() {
                instructions.push('\n');
            }
            instructions.push_str(
                "Continue this conversation. Earlier messages are context, subject to current user instructions.\n",
            );
            instructions.push_str(&ctx);
        }
    }

    let project_id = crate::todo::project_of(&cwd);
    let harness = provider::build_harness_spec(store, &kind, &project_id, &cwd);

    Spec {
        kind,
        cwd,
        model,
        bili: meta.is_some_and(|m| m.bili),
        resume: meta
            .and_then(|m| m.session.as_deref())
            .map(|s| s.strip_prefix("fork:").unwrap_or(s).to_string()),
        effort: meta.and_then(|m| m.effort.clone()),
        fork: meta
            .and_then(|m| m.session.as_deref())
            .is_some_and(|s| s.starts_with("fork:")),
        instructions: (!instructions.is_empty()).then_some(instructions),
        harness,
        link,
        full: auto,
        orchestrate,
        python,
        native,
        research: false,
        discover: false,
    }
}

struct TurnResult {
    last_assistant: String,
    failed: bool,
    exited: Option<String>,
    error: Option<String>,
    session: Option<String>,
    spend: f64,
    tokens: Option<u64>,
    blocks: Vec<Block>,
}

async fn run_turn<F>(
    cmd_tx: &UnboundedSender<Cmd>,
    msg_rx: &mut UnboundedReceiver<Msg>,
    ctx: &mut HeadlessContext,
    prompt: String,
    ctrl_c: &mut std::pin::Pin<&mut F>,
) -> anyhow::Result<TurnResult>
where
    F: std::future::Future<Output = std::io::Result<()>>,
{
    cmd_tx
        .send(Cmd::Prompt {
            text: prompt,
            images: Vec::new(),
        })
        .map_err(|_| anyhow!("provider channel closed before prompt could be sent"))?;

    let mut res = TurnResult {
        last_assistant: String::new(),
        failed: false,
        exited: None,
        error: None,
        session: None,
        spend: 0.0,
        tokens: None,
        blocks: Vec::new(),
    };
    let mut in_assistant = false;
    let mut printed_any = false;
    let mut last_char_nl = true;

    loop {
        tokio::select! {
            msg = msg_rx.recv() => {
                let Some(msg) = msg else {
                    res.exited = Some("provider closed event channel".into());
                    break;
                };
                match msg {
                    Msg::Delegate(req, reply) => ctx.handle_delegate(req, reply),
                    Msg::Agent(_, ev) => match ev {
                        AgentEvent::Ready { session, .. } => {
                            res.session = Some(session);
                        }
                        AgentEvent::TextDelta(s) => {
                            if !s.is_empty() {
                                let _ = std::io::stdout().write_all(s.as_bytes());
                                let _ = std::io::stdout().flush();
                                printed_any = true;
                                last_char_nl = s.ends_with('\n');
                            }
                            if !in_assistant {
                                res.last_assistant.clear();
                                res.blocks.push(Block::Assistant(String::new()));
                                in_assistant = true;
                            }
                            res.last_assistant.push_str(&s);
                            if let Some(Block::Assistant(buf)) = res.blocks.last_mut() {
                                buf.push_str(&s);
                            }
                        }
                        AgentEvent::Break => {
                            if in_assistant {
                                if !last_char_nl {
                                    let _ = std::io::stdout().write_all(b"\n");
                                    let _ = std::io::stdout().flush();
                                    last_char_nl = true;
                                }
                                in_assistant = false;
                            }
                        }
                        AgentEvent::ToolStart { id, title, detail } => {
                            in_assistant = false;
                            if printed_any && !last_char_nl {
                                let _ = std::io::stdout().write_all(b"\n");
                                let _ = std::io::stdout().flush();
                                last_char_nl = true;
                            }
                            if detail.is_empty() {
                                eprintln!("[tool] {title}");
                            } else {
                                eprintln!("[tool] {title}: {detail}");
                            }
                            res.blocks.push(Block::Tool {
                                id,
                                title,
                                detail,
                                state: ToolState::Running,
                                output: String::new(),
                            });
                        }
                        AgentEvent::ToolEnd { id, ok, output } => {
                            if !ok {
                                eprintln!("[tool failed] {}", provider::one_line(&output, 160));
                            }
                            if let Some(Block::Tool { state, output: out, .. }) = res.blocks.iter_mut().rev().find(|b| matches!(b, Block::Tool { id: tid, .. } if *tid == id)) {
                                *state = if ok { ToolState::Ok } else { ToolState::Failed };
                                *out = output;
                            }
                        }
                        AgentEvent::Approval(req) => {
                            let val = decide_approval(&req, ctx.auto);
                            let allowed = ctx.auto && req.allow.is_some();
                            eprintln!(
                                "[approval] {} -> {}",
                                req.title,
                                if allowed { "allowed" } else { "denied" }
                            );
                            let _ = cmd_tx.send(Cmd::Answer {
                                token: req.token,
                                value: val,
                            });
                        }
                        AgentEvent::Notice(s) => {
                            in_assistant = false;
                            eprintln!("[notice] {s}");
                        }
                        AgentEvent::Error(e) => {
                            in_assistant = false;
                            eprintln!("[error] {e}");
                            res.failed = true;
                            res.error = Some(e.clone());
                            res.blocks.push(Block::Error(e));
                        }
                        AgentEvent::Spend { cost, tokens } => {
                            res.spend += cost;
                            if let Some(t) = tokens {
                                res.tokens = Some(res.tokens.map_or(t, |cur| cur.max(t)));
                            }
                        }
                        AgentEvent::TurnDone { usage } => {
                            if let Some(u) = usage {
                                eprintln!("[usage] {u}");
                            }
                            for b in &mut res.blocks {
                                if let Block::Tool { state: s @ ToolState::Running, .. } = b {
                                    *s = ToolState::Failed;
                                }
                            }
                            break;
                        }
                        AgentEvent::Exited(why) => {
                            res.exited = Some(why);
                            break;
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            // One listener for the whole turn: a fresh `ctrl_c()` each iteration
            // drops the previous waiter and can miss SIGINT in the gap.
            _ = ctrl_c.as_mut() => {
                let _ = cmd_tx.send(Cmd::Interrupt);
                anyhow::bail!("interrupted");
            }
        }
    }

    if printed_any && !last_char_nl {
        println!();
    }
    Ok(res)
}

/// Fold an ADOPT [`crate::harness::Outcome`] into `bundle`.
/// A KEEP outcome leaves `bundle` unchanged and returns false.
fn apply_harness_outcome(
    bundle: &mut crate::store::HarnessBundle,
    outcome: &crate::harness::Outcome,
    task: &str,
    new_revision: i64,
    at: i64,
) -> bool {
    if !outcome.adopted {
        return false;
    }
    bundle.instructions.clone_from(&outcome.components.instructions);
    bundle.tool_guidance.clone_from(&outcome.components.tool_guidance);
    bundle.guardrails.clone_from(&outcome.components.guardrails);
    bundle.subagent_policy.clone_from(&outcome.components.subagent_policy);
    bundle.meta_prompt.clone_from(&outcome.components.meta_prompt);
    bundle.lessons.push(crate::store::LessonEntry {
        revision: new_revision,
        task: task.to_string(),
        verdict: "ADOPT".into(),
        lesson: outcome.lesson.clone(),
        score: None,
        at,
    });
    true
}

fn bundle_recipe(bundle: &crate::store::HarnessBundle) -> String {
    crate::harness::Components {
        instructions: bundle.instructions.clone(),
        tool_guidance: bundle.tool_guidance.clone(),
        guardrails: bundle.guardrails.clone(),
        subagent_policy: bundle.subagent_policy.clone(),
        meta_prompt: bundle.meta_prompt.clone(),
    }
    .to_json()
}

fn report_evolve(event: &crate::harness::Update) {
    use crate::harness::{Update, STAGES};
    let stage_name = |stage: usize| STAGES.get(stage).copied().unwrap_or("stage");
    match event {
        Update::Source(label) => eprintln!("[evolve] {label}"),
        Update::Started(stage) => eprintln!("[evolve] {}", stage_name(*stage)),
        Update::Evidence { stage, answer, cost } => {
            let line = provider::one_line(answer, 160);
            if line.is_empty() {
                eprintln!("[evolve] {} · ${cost:.4}", stage_name(*stage));
            } else {
                eprintln!("[evolve] {} · ${cost:.4} · {line}", stage_name(*stage));
            }
        }
        Update::Finished(_) => {}
    }
}

async fn run_evolve(
    kind: Kind,
    cwd: PathBuf,
    model: Option<String>,
    task: String,
    k: usize,
    harness_mode: crate::harness::Mode,
    check: Option<String>,
    store: Store,
) -> anyhow::Result<()> {
    let project_id = crate::todo::project_of(&cwd);
    let project_key = format!("{}:{project_id}", kind.name());
    let column_lesson = store
        .recipe(&project_key)?
        .map(|(_, lesson, _)| lesson)
        .unwrap_or_default();
    let (mut bundle, revision) = match store.load_harness(&project_key)? {
        Some((bundle, revision)) => (bundle, revision),
        None => {
            let mut bundle = crate::store::HarnessBundle::default();
            bundle.instructions = "Complete the supplied task accurately.".into();
            (bundle, 0)
        }
    };
    let prior_lesson = bundle
        .lessons
        .last()
        .map(|l| l.lesson.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(column_lesson);
    let mode_label = match harness_mode {
        crate::harness::Mode::Sequential => "sequential",
        crate::harness::Mode::Parallel => "parallel",
    };
    eprintln!(
        "[evolve] {project_key} · revision {revision} · {mode_label} · k={k}{}",
        check.as_deref().map(|c| format!(" · check `{c}`")).unwrap_or_default()
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = crate::harness::Run {
        id: 1,
        serial: 1,
        dir: cwd,
        kind,
        lesson: prior_lesson,
        model,
        effort: None,
        objective: task.clone(),
        recipe: bundle_recipe(&bundle),
        out: tx,
    };
    let cfg = crate::harness::Config {
        mode: harness_mode,
        k,
        verify_cmd: check,
        ..crate::harness::Config::default()
    };
    let worker = tokio::spawn(async move {
        run.execute_with(cfg).await;
    });

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut finished: Option<Result<Option<(String, String)>, String>> = None;
    loop {
        tokio::select! {
            biased;
            _ = ctrl_c.as_mut() => {
                worker.abort();
                anyhow::bail!("interrupted");
            }
            msg = rx.recv() => {
                let Some(msg) = msg else { break };
                if let Msg::Experiment(_, _, event) = msg {
                    if let crate::harness::Update::Finished(res) = event {
                        finished = Some(res);
                    } else {
                        report_evolve(&event);
                    }
                }
            }
        }
    }
    let joined = worker.await;

    match finished {
        Some(Ok(Some((recipe_json, lesson)))) => {
            let outcome = crate::harness::Outcome {
                adopted: true,
                components: crate::harness::Components::from_legacy_or_json(&recipe_json),
                lesson: lesson.clone(),
                reflection: String::new(),
                verify_passed: None,
                verify_output: None,
                total_cost: 0.0,
            };
            let new_rev = revision.saturating_add(1);
            if !apply_harness_outcome(&mut bundle, &outcome, &task, new_rev, crate::todo::now()) {
                anyhow::bail!("expected an ADOPT outcome");
            }
            match store.adopt_harness(&project_key, revision, &bundle, &lesson, "headless")? {
                Some(saved) => {
                    println!("harness revision {saved}");
                    eprintln!("[evolve] adopted revision {saved}");
                    Ok(())
                }
                None => anyhow::bail!("harness revision changed while evolving; kept the newer version"),
            }
        }
        Some(Ok(None)) => {
            eprintln!("[evolve] kept baseline harness");
            Ok(())
        }
        Some(Err(e)) => anyhow::bail!("harness evolution failed: {e}"),
        None => match joined {
            Err(e) => anyhow::bail!("harness evolution ended without a result: {e}"),
            Ok(()) => anyhow::bail!("harness evolution ended without a result"),
        },
    }
}

async fn run_prompt(
    opts: &RunOpts,
    kind: Kind,
    cwd: PathBuf,
    prompt: String,
    store: Option<Store>,
) -> anyhow::Result<()> {
    let room_id: ThreadId = 1;
    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
    let (sock_path, _sock_guard) = match bind_socket(msg_tx.clone()) {
        Some((p, g)) => (Some(p), Some(g)),
        None => (None, None),
    };
    let cards = store
        .as_ref()
        .and_then(|s| s.cards().ok())
        .unwrap_or_default();
    let spec = build_spec(
        kind,
        cwd.clone(),
        opts.model.clone(),
        opts.auto,
        sock_path.as_deref(),
        room_id,
        None,
        None,
        store.as_ref(),
    );
    let (data_dir, user_kiln) = kiln_dirs();
    let mut ctx = HeadlessContext {
        room_id,
        cwd,
        auto: opts.auto,
        standing: None,
        store,
        cards,
        posted_card: false,
        kernel: None,
        data_dir,
        user_kiln,
    };
    let cmd_tx = provider::spawn(room_id, spec, msg_tx);
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let turn = run_turn(&cmd_tx, &mut msg_rx, &mut ctx, prompt, &mut ctrl_c).await?;
    drop(cmd_tx);

    if let Some(why) = turn.exited {
        anyhow::bail!("provider exited: {why}");
    }
    if turn.failed {
        anyhow::bail!(
            "{}",
            turn.error.unwrap_or_else(|| "turn failed".to_string())
        );
    }
    Ok(())
}

async fn run_goal(
    opts: &RunOpts,
    kind: Kind,
    cwd: PathBuf,
    text: String,
    check: Option<String>,
    budget: u32,
    store: Option<Store>,
) -> anyhow::Result<()> {
    let room_id: ThreadId = 1;
    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
    let (sock_path, _sock_guard) = match bind_socket(msg_tx.clone()) {
        Some((p, g)) => (Some(p), Some(g)),
        None => (None, None),
    };
    let cards = store
        .as_ref()
        .and_then(|s| s.cards().ok())
        .unwrap_or_default();
    let spec = build_spec(
        kind,
        cwd.clone(),
        opts.model.clone(),
        opts.auto,
        sock_path.as_deref(),
        room_id,
        None,
        None,
        store.as_ref(),
    );
    let (data_dir, user_kiln) = kiln_dirs();
    let mut ctx = HeadlessContext {
        room_id,
        cwd: cwd.clone(),
        auto: opts.auto,
        standing: None,
        store,
        cards,
        posted_card: false,
        kernel: None,
        data_dir,
        user_kiln,
    };
    let cmd_tx = provider::spawn(room_id, spec, msg_tx);

    let mut goal = Drive::Goal {
        text: text.clone(),
        check: check.clone(),
        turns: 1,
        budget,
        status: "working".into(),
        paused: false,
    };
    let mut prompt = drive::goal_prompt(&text, check.as_deref());
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    let outcome = loop {
        tokio::select! {
            biased;
            _ = ctrl_c.as_mut() => anyhow::bail!("interrupted"),
            _ = std::future::ready(()) => {}
        }
        let turn_num = match &goal {
            Drive::Goal { turns, .. } => *turns,
            _ => 0,
        };
        eprintln!("[goal {turn_num}/{budget}] starting turn");
        let turn = run_turn(&cmd_tx, &mut msg_rx, &mut ctx, prompt, &mut ctrl_c).await?;
        if let Some(why) = turn.exited {
            drop(cmd_tx);
            anyhow::bail!("provider exited during goal turn {turn_num}: {why}");
        }

        let check_res = if !turn.failed {
            if let Some(cmd) = check.as_ref() {
                let (passed, out) = drive::run_check(cwd.clone(), cmd.clone()).await;
                eprintln!(
                    "[goal {turn_num}/{budget}] check `{cmd}`: {}",
                    if passed { "passed" } else { "failed" }
                );
                Some((passed, out))
            } else {
                None
            }
        } else {
            None
        };

        let eval = evaluate_goal_turn(
            &mut goal,
            turn.failed,
            &turn.last_assistant,
            check_res.as_ref().map(|(ok, out)| (*ok, out.as_str())),
        );
        match eval {
            GoalOutcome::Met { turns, reason } => {
                eprintln!("[goal {turns}/{budget}] met ({reason})");
                break Ok(());
            }
            GoalOutcome::Exhausted { reason, .. } => {
                break Err(anyhow!("{reason}"));
            }
            GoalOutcome::Continue { next_prompt } => {
                if let Drive::Goal { turns, .. } = &mut goal {
                    *turns += 1;
                }
                prompt = next_prompt;
            }
        }
    };

    drop(cmd_tx);
    outcome
}

async fn run_standing(opts: &RunOpts, target: StandingTarget, mut store: Store) -> anyhow::Result<()> {
    let mut rooms: Vec<ThreadMeta> = match target {
        StandingTarget::Room(id) => {
            let loaded = store.load_room(id)?;
            let meta = loaded
                .into_iter()
                .map(|(m, _)| m)
                .find(|m| m.id == id)
                .ok_or_else(|| anyhow!("room #{id} not found in Store"))?;
            if meta.standing.is_none() {
                anyhow::bail!("room #{id} ({}) does not have a standing job", meta.title);
            }
            vec![meta]
        }
        StandingTarget::All => store
            .load()?
            .into_iter()
            .map(|(m, _)| m)
            .filter(|m| m.parent.is_none() && m.standing.is_some())
            .collect(),
    };

    let now = crate::todo::now();
    let off = crate::usage::utc_offset();

    let mut due_rooms: Vec<ThreadMeta> = rooms
        .drain(..)
        .filter(|m| {
            let Some(st) = m.standing.as_ref() else { return false };
            !st.paused && (opts.force || st.next <= now)
        })
        .collect();

    if due_rooms.is_empty() {
        match target {
            StandingTarget::Room(id) => eprintln!("standing room #{id} is paused or not due yet"),
            StandingTarget::All => eprintln!("no standing rooms due"),
        }
        return Ok(());
    }

    let mut failures: Vec<String> = Vec::new();
    let mut ran = 0usize;
    // One SIGINT listener for every due room. Recreating it per turn drops
    // signals that arrive between rooms, and an interrupt must not start the next one.
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    for mut meta in due_rooms.drain(..) {
        tokio::select! {
            biased;
            _ = ctrl_c.as_mut() => anyhow::bail!("interrupted"),
            _ = std::future::ready(()) => {}
        }
        let mut blocks = store.blocks(meta.id).unwrap_or_default();
        let cards = store.cards().unwrap_or_default();
        let waiting = cards
            .iter()
            .rev()
            .find(|c| c.room == meta.id && c.answer.is_none())
            .map(|c| c.question.clone());

        let cwd = match opts.dir.as_deref() {
            Some(d) => d.canonicalize()?,
            None => meta.cwd.clone(),
        };
        if !cwd.is_dir() {
            let msg = format!("room #{} ({}) cwd does not exist: {}", meta.id, meta.title, cwd.display());
            eprintln!("[standing] {msg}");
            failures.push(msg);
            continue;
        }

        let Some(st) = meta.standing.as_mut() else { continue };
        let last = st.last;
        if let Err(why) = st.start(now, off) {
            let _ = store.save(&meta, &blocks, None);
            eprintln!("[standing #{} {}] {}", meta.id, meta.title, why);
            continue;
        }
        let st_snapshot = st.clone();
        let changes = (last > 0 && crate::git::root(&cwd).is_some())
            .then(|| {
                std::process::Command::new("git")
                    .args(["log", "--oneline", "-n", "20", &format!("--since=@{last}")])
                    .current_dir(&cwd)
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            })
            .flatten();
        let prompt = standing::prompt(&st_snapshot, now, changes, waiting.as_deref());

        let run_from = blocks.len();
        blocks.push(Block::Notice("⟳ scheduled check".into()));
        store.save(&meta, &blocks, None)?;

        let kind = match opts.agent.as_deref() {
            Some(a) => resolve_kind(a)?,
            None => meta.kind.clone(),
        };
        let model = opts.model.clone().or_else(|| meta.model.clone());
        let auto = meta.auto || opts.auto;
        let handoff = if meta.session.is_none() {
            store.handoff(meta.id)
        } else {
            None
        };

        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel();
        let (sock_path, _sock_guard) = match bind_socket(msg_tx.clone()) {
            Some((p, g)) => (Some(p), Some(g)),
            None => (None, None),
        };
        let spec = build_spec(
            kind,
            cwd.clone(),
            model,
            auto,
            sock_path.as_deref(),
            meta.id,
            Some(&meta),
            handoff,
            Some(&store),
        );
        let (data_dir, user_kiln) = kiln_dirs();
        let mut ctx = HeadlessContext {
            room_id: meta.id,
            cwd,
            auto,
            standing: Some(st_snapshot),
            store: Some(store),
            cards,
            posted_card: false,
            kernel: None,
            data_dir,
            user_kiln,
        };

        eprintln!(
            "[standing #{} {}] running check (runs_today={}/{})",
            meta.id,
            meta.title,
            meta.standing.as_ref().map_or(0, |s| s.runs_today),
            meta.standing.as_ref().map_or(0, |s| s.budget),
        );
        let cmd_tx = provider::spawn(meta.id, spec, msg_tx);
        let turn_res = run_turn(&cmd_tx, &mut msg_rx, &mut ctx, prompt, &mut ctrl_c).await;
        drop(cmd_tx);
        drop(_sock_guard);

        store = ctx.store.take().expect("store remains in HeadlessContext");

        match turn_res {
            Ok(turn) => {
                if let Some(s) = turn.session {
                    meta.session = Some(s);
                }
                meta.spend += turn.spend;
                if let Some(tok) = turn.tokens {
                    meta.tokens = meta.tokens.max(tok);
                }
                blocks.extend(turn.blocks);

                let posted = ctx.posted_card
                    || ctx.cards.iter().any(|c| {
                        c.room == meta.id
                            && c.at >= meta.standing.as_ref().map_or(0, |s| s.last)
                    });
                let errored = turn.failed || turn.exited.is_some();
                let note = if !errored && !posted && standing::says_nothing(&turn.last_assistant) {
                    blocks.truncate(run_from);
                    "nothing new"
                } else if posted {
                    "brought a card"
                } else if errored {
                    "failed"
                } else {
                    "reported"
                };
                if let Some(st) = &mut meta.standing {
                    st.note = note.into();
                }
                store.save(&meta, &blocks, Some(run_from.min(blocks.len())))?;
                eprintln!(
                    "[standing #{} {}] {note} (runs_today={})",
                    meta.id,
                    meta.title,
                    meta.standing.as_ref().map_or(0, |s| s.runs_today),
                );
                ran += 1;
                if let Some(why) = turn.exited {
                    failures.push(format!("room #{}: provider exited: {why}", meta.id));
                } else if turn.failed {
                    failures.push(format!(
                        "room #{}: {}",
                        meta.id,
                        turn.error.unwrap_or_else(|| "turn failed".into())
                    ));
                }
            }
            Err(e) => {
                let interrupted = standing_interrupted(&e);
                if let Some(st) = &mut meta.standing {
                    st.note = if interrupted { "interrupted".into() } else { "failed".into() };
                }
                store.save(&meta, &blocks, Some(run_from.min(blocks.len())))?;
                // Interrupt stops the whole standing run. Other errors are recorded
                // and the next due room still runs.
                push_standing_failure(&mut failures, meta.id, &e)?;
            }
        }
    }

    if !failures.is_empty() {
        anyhow::bail!("standing run failed ({ran} completed): {}", failures.join("; "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Choice;

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cli_parses_prompt_goal_standing_and_help() {
        let o = parse_args(&sv(&["--agent", "codex", "--model", "gpt-5", "--dir", "/tmp", "--auto", "--ephemeral", "fix", "tests"])).unwrap();
        assert_eq!(o.agent.as_deref(), Some("codex"));
        assert_eq!(o.model.as_deref(), Some("gpt-5"));
        assert_eq!(o.dir, Some(PathBuf::from("/tmp")));
        assert!(o.auto);
        assert!(o.ephemeral);
        assert_eq!(o.mode, Mode::Prompt("fix tests".into()));

        let o = parse_args(&sv(&["--goal=make tests green", "--check", "cargo test -q", "--budget=4"])).unwrap();
        assert_eq!(
            o.mode,
            Mode::Goal {
                text: "make tests green".into(),
                check: Some("cargo test -q".into()),
                budget: 4,
            }
        );

        let o = parse_args(&sv(&["--goal", "refactor parser"])).unwrap();
        assert_eq!(
            o.mode,
            Mode::Goal {
                text: "refactor parser".into(),
                check: None,
                budget: drive::GOAL_BUDGET,
            }
        );

        let o = parse_args(&sv(&["--standing", "all", "--force"])).unwrap();
        assert!(o.force);
        assert_eq!(o.mode, Mode::Standing(StandingTarget::All));

        let o = parse_args(&sv(&["--standing=42"])).unwrap();
        assert_eq!(o.mode, Mode::Standing(StandingTarget::Room(42)));

        let o = parse_args(&sv(&["--help"])).unwrap();
        assert_eq!(o.mode, Mode::Help);

        let o = parse_args(&sv(&["--", "--not-a-flag", "hello"])).unwrap();
        assert_eq!(o.mode, Mode::Prompt("--not-a-flag hello".into()));
    }

    #[test]
    fn cli_rejects_invalid_and_conflicting_flags() {
        assert!(parse_args(&sv(&[])).is_err());
        assert!(parse_args(&sv(&["--unknown", "hi"])).is_err());
        assert!(parse_args(&sv(&["--agent"])).is_err());
        assert!(parse_args(&sv(&["--budget", "0", "--goal", "x"])).is_err());
        assert!(parse_args(&sv(&["--budget", "abc", "--goal", "x"])).is_err());
        assert!(parse_args(&sv(&["--check", "true"])).is_err());
        assert!(parse_args(&sv(&["--budget", "3"])).is_err());
        assert!(parse_args(&sv(&["--goal", "   "])).is_err());
        assert!(parse_args(&sv(&["--goal", "x", "extra prompt"])).is_err());
        assert!(parse_args(&sv(&["--goal", "x", "--standing", "all"])).is_err());
        assert!(parse_args(&sv(&["--standing", "all", "extra"])).is_err());
        assert!(parse_args(&sv(&["--standing", "nope"])).is_err());
        assert!(parse_args(&sv(&["--standing", "1", "--ephemeral"])).is_err());
    }

    #[test]
    fn tool_policy_allows_readonly_respects_auto_and_standing_guardrails() {
        let cwd = Path::new("/tmp/repo");
        let worktrees = Path::new("/tmp/kiln/worktrees");

        // Read-only tools and integrations always pass without --auto.
        for ro in ["read", "grep", "glob", "ls", "github_issues", "github_ci", "linear_issues"] {
            assert_eq!(
                check_tool_policy(ro, &json!({}), cwd, false, None, worktrees),
                ToolPolicy::Allow,
                "{ro} should be auto-allowed"
            );
        }

        // Risky tools are denied without --auto, allowed with --auto.
        for risky in ["write", "edit", "bash", "github_pr", "github_issue_create", "linear_create", "slack_post"] {
            assert!(
                matches!(
                    check_tool_policy(risky, &json!({"command": "echo hi", "path": "a.rs"}), cwd, false, None, worktrees),
                    ToolPolicy::Deny(_)
                ),
                "{risky} should be denied without --auto"
            );
            assert_eq!(
                check_tool_policy(risky, &json!({"command": "echo hi", "path": "a.rs"}), cwd, true, None, worktrees),
                ToolPolicy::Allow,
                "{risky} should be allowed with --auto"
            );
        }

        // Standing rooms: forbidden_bash is denied even with --auto or autopilot.
        let mut st = Standing::new("watch CI".into(), 1800, 100);
        st.autopilot = true;
        let wt_cwd = Path::new("/tmp/kiln/worktrees/room-1");
        assert!(matches!(
            check_tool_policy("bash", &json!({"command": "git push origin main"}), wt_cwd, true, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("bash", &json!({"command": "gh pr create"}), wt_cwd, true, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));

        // Autopilot standing room inside worktrees allows safe tests and inside-cwd edits without --auto.
        assert_eq!(
            check_tool_policy("bash", &json!({"command": "cargo test -q"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::AutopilotAllow
        );
        assert_eq!(
            check_tool_policy("edit", &json!({"path": "src/lib.rs"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::AutopilotAllow
        );
        // Escaping cwd or shell pipes are denied without --auto.
        assert!(matches!(
            check_tool_policy("edit", &json!({"path": "/etc/passwd"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("bash", &json!({"command": "cargo test | tee out"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        // Public repo standing room does not autopilot-allow issue creation without --auto.
        st.public = true;
        assert!(matches!(
            check_tool_policy("github_issue_create", &json!({}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        // Non-worktree cwd does not get autopilot.
        assert!(matches!(
            check_tool_policy("bash", &json!({"command": "cargo test"}), cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        // Outside-cwd read/grep/glob/ls are denied without --auto and allowed with --auto.
        assert!(matches!(
            check_tool_policy("read", &json!({"path": "/etc/passwd"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("read", &json!({"path": "../secret.txt"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("glob", &json!({"pattern": "/*"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("glob", &json!({"pattern": "../*"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("glob", &json!({"pattern": "~/*"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("grep", &json!({"pattern": "root", "path": "/etc"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("ls", &json!({"path": "/etc"}), cwd, false, None, worktrees),
            ToolPolicy::Deny(_)
        ));
        assert_eq!(
            check_tool_policy("read", &json!({"path": "/etc/passwd"}), cwd, true, None, worktrees),
            ToolPolicy::Allow
        );
        assert!(matches!(
            check_tool_policy("bash", &json!({"command": "cargo test"}), worktrees, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        // Evolve tools: project-scoped writes pass under worktree autopilot, user-scoped and outside-worktree are denied.
        assert_eq!(
            check_tool_policy("memory_manage", &json!({"action": "read"}), cwd, false, None, worktrees),
            ToolPolicy::Allow
        );
        assert_eq!(
            check_tool_policy("memory_manage", &json!({"action": "upsert", "scope": "project"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::AutopilotAllow
        );
        assert_eq!(
            check_tool_policy("skill_manage", &json!({"action": "create", "scope": "project"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::AutopilotAllow
        );
        assert!(matches!(
            check_tool_policy("memory_manage", &json!({"action": "upsert", "scope": "user"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("skill_manage", &json!({"action": "create", "scope": "user"}), wt_cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
        assert!(matches!(
            check_tool_policy("memory_manage", &json!({"action": "upsert", "scope": "project"}), cwd, false, Some(&st), worktrees),
            ToolPolicy::Deny(_)
        ));
    }

    #[test]
    fn approval_req_policy_handles_auto_and_non_auto() {
        let req = ApprovalReq {
            token: json!("t1"),
            title: "bash".into(),
            detail: "rm -rf build".into(),
            choices: vec![
                Choice { key: 'y', label: "allow".into(), value: json!("allow") },
                Choice { key: 'n', label: "deny".into(), value: json!("deny") },
            ],
            allow: Some(json!("allow")),
        };
        assert_eq!(decide_approval(&req, true), json!("allow"));
        assert_eq!(decide_approval(&req, false), json!("deny"));

        // Interactive questions (`allow: None`) are denied even when --auto is set.
        let question = ApprovalReq {
            token: json!("t2"),
            title: "question".into(),
            detail: "pick one".into(),
            choices: vec![
                Choice { key: 'y', label: "a".into(), value: json!("allow") },
                Choice { key: 'n', label: "deny".into(), value: json!("deny") },
            ],
            allow: None,
        };
        assert_eq!(decide_approval(&question, true), json!("deny"));
    }

    #[test]
    fn goal_termination_with_and_without_check() {
        // With check: continues while failing under budget, passes when check passes, exhausts at budget.
        let mut g = Drive::Goal {
            text: "fix tests".into(),
            check: Some("cargo test".into()),
            turns: 1,
            budget: 3,
            status: "working".into(),
            paused: false,
        };
        match evaluate_goal_turn(&mut g, false, "trying", Some((false, "1 failed"))) {
            GoalOutcome::Continue { next_prompt } => {
                assert!(next_prompt.contains("cargo test"));
                assert!(next_prompt.contains("1 failed"));
            }
            other => panic!("expected Continue, got {other:?}"),
        }
        if let Drive::Goal { turns, .. } = &mut g {
            *turns = 2;
        }
        assert!(matches!(
            evaluate_goal_turn(&mut g, false, "fixed", Some((true, "ok"))),
            GoalOutcome::Met { turns: 2, .. }
        ));

        // Exhausted when turns == budget and check fails.
        let mut g2 = Drive::Goal {
            text: "fix".into(),
            check: Some("false".into()),
            turns: 2,
            budget: 2,
            status: "working".into(),
            paused: false,
        };
        assert!(matches!(
            evaluate_goal_turn(&mut g2, false, "still broken", Some((false, "err"))),
            GoalOutcome::Exhausted { turns: 2, .. }
        ));
        assert!(g2.paused());

        // Without check: GOAL MET ends cleanly, otherwise continues until budget exhausted.
        let mut g3 = Drive::Goal {
            text: "clean up".into(),
            check: None,
            turns: 1,
            budget: 2,
            status: "working".into(),
            paused: false,
        };
        assert!(matches!(
            evaluate_goal_turn(&mut g3, false, "Still working on it", None),
            GoalOutcome::Continue { .. }
        ));
        if let Drive::Goal { turns, .. } = &mut g3 {
            *turns = 2;
        }
        assert!(matches!(
            evaluate_goal_turn(&mut g3, false, "All cleaned up.\nGOAL MET", None),
            GoalOutcome::Met { turns: 2, .. }
        ));

        // Failed turn immediately exhausts the goal.
        let mut g4 = Drive::Goal {
            text: "clean up".into(),
            check: None,
            turns: 1,
            budget: 5,
            status: "working".into(),
            paused: false,
        };
        assert!(matches!(
            evaluate_goal_turn(&mut g4, true, "GOAL MET", Some((true, ""))),
            GoalOutcome::Exhausted { turns: 1, .. }
        ));
    }

    #[tokio::test]
    async fn headless_context_records_cards_and_enforces_mcp_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("kiln.db")).unwrap();
        std::fs::write(dir.path().join("hello.txt"), "world\n").unwrap();

        let mut ctx = HeadlessContext {
            room_id: 7,
            cwd: dir.path().to_path_buf(),
            auto: false,
            standing: Some(Standing::new("watch CI".into(), 1800, 100)),
            store: Some(store),
            cards: Vec::new(),
            posted_card: false,
            kernel: None,
            data_dir: dir.path().to_path_buf(),
            user_kiln: dir.path().to_path_buf(),
        };

        // Read-only tool succeeds without --auto.
        let (tx, rx) = tokio::sync::oneshot::channel();
        ctx.handle_delegate(json!({"op": "read", "room": 7, "path": "hello.txt"}), tx);
        let resp = rx.await.unwrap();
        assert!(resp["text"].as_str().unwrap().contains("world"), "{resp}");

        // Write tool is denied without --auto.
        let (tx, rx) = tokio::sync::oneshot::channel();
        ctx.handle_delegate(json!({"op": "write", "room": 7, "path": "x.txt", "content": "hi"}), tx);
        let resp = rx.await.unwrap();
        assert!(resp["error"].as_str().unwrap().contains("--auto"), "{resp}");

        // Card tool persists to Store and replaces previous open card for the room.
        let (tx, rx) = tokio::sync::oneshot::channel();
        ctx.handle_delegate(
            json!({"op": "card", "room": 7, "question": "Deploy?", "facts": ["green"], "recommend": "yes"}),
            tx,
        );
        let resp = rx.await.unwrap();
        assert!(resp["text"].as_str().unwrap().contains("Card "), "{resp}");
        assert!(ctx.posted_card);
        let saved = ctx.store.as_ref().unwrap().cards().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].question, "Deploy?");

        let (tx, rx) = tokio::sync::oneshot::channel();
        ctx.handle_delegate(
            json!({"op": "card", "room": 7, "question": "Rollback?", "facts": ["red"], "recommend": "yes"}),
            tx,
        );
        let _ = rx.await.unwrap();
        let saved = ctx.store.as_ref().unwrap().cards().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].question, "Rollback?");
    }

    #[test]
    fn standing_interrupt_stops_before_later_rooms() {
        let rooms = [
            (1u64, None),
            (2, Some("interrupted")),
            (3, Some("provider exploded")),
        ];
        let mut seen = Vec::new();
        let mut failures = Vec::new();
        let stopped = (|| {
            for (id, err) in rooms {
                seen.push(id);
                if let Some(msg) = err {
                    push_standing_failure(&mut failures, id, &anyhow::anyhow!(msg))?;
                }
            }
            Ok::<(), anyhow::Error>(())
        })();
        assert!(stopped.unwrap_err().to_string() == "interrupted");
        assert_eq!(seen, vec![1, 2], "interrupt must not start the next due room");
        assert!(failures.is_empty(), "{failures:?}");

        let mut seen = Vec::new();
        let mut failures = Vec::new();
        let done = (|| {
            for (id, err) in [(1u64, Some("provider exploded")), (2, None)] {
                seen.push(id);
                if let Some(msg) = err {
                    push_standing_failure(&mut failures, id, &anyhow::anyhow!(msg))?;
                }
            }
            Ok::<(), anyhow::Error>(())
        })();
        assert!(done.is_ok());
        assert_eq!(seen, vec![1, 2]);
        assert_eq!(failures, vec!["room #1: provider exploded".to_string()]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn headless_socket_lives_in_private_dir() {
        use std::os::unix::fs::PermissionsExt;
        let (tx, _rx) = mpsc::unbounded_channel();
        let (path, guard) = bind_socket(tx).expect("bind socket");
        let dir = path.parent().expect("socket dir");
        assert_ne!(dir, std::env::temp_dir().as_path());
        let dir_mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let sock_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600);
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("kiln.sock"));
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn cli_parses_evolve_flags() {
        assert!(HELP.contains("--evolve"));
        assert!(HELP.contains("--k"));
        assert!(HELP.contains("sequential"));
        assert!(HELP.contains("parallel"));
        assert!(HELP.contains("--check"));

        let o = parse_args(&sv(&[
            "--evolve",
            "--k",
            "2",
            "--mode",
            "parallel",
            "--check",
            "cargo test",
            "tighten",
            "the",
            "harness",
        ]))
        .unwrap();
        assert_eq!(
            o.mode,
            Mode::Evolve {
                task: "tighten the harness".into(),
                k: 2,
                harness_mode: crate::harness::Mode::Parallel,
                check: Some("cargo test".into()),
            }
        );

        let o = parse_args(&sv(&["--evolve", "--mode=sequential", "--k=1", "do the thing"])).unwrap();
        assert_eq!(
            o.mode,
            Mode::Evolve {
                task: "do the thing".into(),
                k: 1,
                harness_mode: crate::harness::Mode::Sequential,
                check: None,
            }
        );

        let o = parse_args(&sv(&["--agent", "codex", "--evolve", "ship it"])).unwrap();
        assert_eq!(o.agent.as_deref(), Some("codex"));
        assert!(matches!(
            o.mode,
            Mode::Evolve {
                k: 1,
                harness_mode: crate::harness::Mode::Sequential,
                check: None,
                ..
            }
        ));

        let o = parse_args(&sv(&["--evolve", "--k", "99", "ship it"])).unwrap();
        assert!(matches!(o.mode, Mode::Evolve { k: 16, .. }));
        let o = parse_args(&sv(&["--evolve", "--k=42", "ship it"])).unwrap();
        assert!(matches!(o.mode, Mode::Evolve { k: 16, .. }));

        assert!(parse_args(&sv(&["--evolve"])).is_err());
        assert!(parse_args(&sv(&["--k", "2", "task"])).is_err());
        assert!(parse_args(&sv(&["--mode", "parallel", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--k", "0", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--k", "nope", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--mode", "sideways", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--goal", "x", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--standing", "all", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--ephemeral", "task"])).is_err());
        assert!(parse_args(&sv(&["--evolve", "--budget", "2", "task"])).is_err());
        assert!(parse_args(&sv(&["--check", "cargo test", "--evolve"])).is_err());
    }

    async fn ask(ctx: &mut HeadlessContext, req: Value) -> Value {
        let (tx, rx) = tokio::sync::oneshot::channel();
        ctx.handle_delegate(req, tx);
        rx.await.unwrap()
    }

    #[tokio::test]
    async fn evolve_tools_allow_reads_and_gate_writes() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("proj");
        let data = dir.path().join("data");
        let config = dir.path().join("config");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&config).unwrap();

        let mut ctx = HeadlessContext {
            room_id: 3,
            cwd: cwd.clone(),
            auto: false,
            standing: None,
            store: None,
            cards: Vec::new(),
            posted_card: false,
            kernel: None,
            data_dir: data.clone(),
            user_kiln: config,
        };

        let listed = ask(&mut ctx, json!({"op": "memory_manage", "action": "list", "scope": "project"})).await;
        assert_eq!(listed["text"].as_str(), Some("no memory entries"), "{listed}");
        let read = ask(&mut ctx, json!({"op": "memory_manage", "action": "read"})).await;
        assert!(read["text"].as_str().unwrap_or("").contains("no memory"), "{read}");
        let skills = ask(&mut ctx, json!({"op": "skill_manage", "action": "list"})).await;
        assert_eq!(skills["text"].as_str(), Some("no skills"), "{skills}");
        let missing = ask(&mut ctx, json!({"op": "skill_manage", "action": "read", "name": "review"})).await;
        let err = missing["error"].as_str().unwrap_or("");
        assert!(!err.contains("--auto"), "{missing}");
        assert!(err.contains("not found"), "{missing}");

        for req in [
            json!({"op": "memory_manage", "action": "upsert", "key": "style", "entry": "be brief"}),
            json!({"op": "memory_manage", "action": "remove", "key": "style"}),
            json!({"op": "skill_manage", "action": "create", "name": "review", "description": "Check diffs", "content": "Look at the diff."}),
            json!({"op": "skill_manage", "action": "patch", "name": "review", "old": "Look at the diff.", "new": "Read the diff."}),
            json!({"op": "skill_manage", "action": "delete", "name": "review"}),
        ] {
            let resp = ask(&mut ctx, req).await;
            assert!(resp["error"].as_str().unwrap_or("").contains("--auto"), "{resp}");
        }

        let mut st = Standing::new("watch".into(), 1800, 0);
        st.autopilot = true;
        ctx.standing = Some(st);
        // Outside data_dir()/worktrees: standing autopilot must deny mutating memory/skill/file writes.
        let denied_outside = ask(
            &mut ctx,
            json!({"op": "memory_manage", "action": "upsert", "scope": "project", "key": "pilot", "entry": "on"}),
        )
        .await;
        assert!(denied_outside["error"].as_str().unwrap_or("").contains("--auto"), "{denied_outside}");
        let denied_skill_outside = ask(
            &mut ctx,
            json!({"op": "skill_manage", "action": "create", "scope": "project", "name": "review", "description": "Check", "content": "x"}),
        )
        .await;
        assert!(denied_skill_outside["error"].as_str().unwrap_or("").contains("--auto"), "{denied_skill_outside}");
        let denied_write_outside = ask(
            &mut ctx,
            json!({"op": "write", "path": "out.txt", "content": "nope"}),
        )
        .await;
        assert!(denied_write_outside["error"].as_str().unwrap_or("").contains("--auto"), "{denied_write_outside}");

        // Inside data_dir()/worktrees: standing autopilot allows project-scoped writes, but denies scope: "user".
        let wt_cwd = data.join("worktrees").join("room-1");
        std::fs::create_dir_all(&wt_cwd).unwrap();
        ctx.cwd = wt_cwd.clone();
        let remembered = ask(
            &mut ctx,
            json!({"op": "memory_manage", "action": "upsert", "scope": "project", "key": "pilot", "entry": "on"}),
        )
        .await;
        assert_eq!(remembered["text"].as_str(), Some("remembered pilot"), "{remembered}");
        let wt_skill = ask(
            &mut ctx,
            json!({"op": "skill_manage", "action": "create", "scope": "project", "name": "wt-skill", "description": "Check", "content": "Look."}),
        )
        .await;
        assert!(wt_skill["text"].as_str().unwrap_or("").contains("created skill wt-skill"), "{wt_skill}");
        let wt_write = ask(
            &mut ctx,
            json!({"op": "write", "path": "ok.txt", "content": "inside worktree"}),
        )
        .await;
        assert!(wt_write.get("error").is_none(), "{wt_write}");

        for user_req in [
            json!({"op": "memory_manage", "action": "upsert", "scope": "user", "key": "global", "entry": "bad"}),
            json!({"op": "memory_manage", "action": "remove", "scope": "USER", "key": "global"}),
            json!({"op": "skill_manage", "action": "create", "scope": "user", "name": "g", "description": "d", "content": "c"}),
            json!({"op": "skill_manage", "action": "delete", "scope": "user", "name": "g"}),
        ] {
            let denied_user = ask(&mut ctx, user_req).await;
            let err = denied_user["error"].as_str().unwrap_or("");
            assert!(err.contains("user") && err.contains("--auto"), "{denied_user}");
        }

        ctx.cwd = cwd.clone();
        ctx.standing = None;
        ctx.auto = false;
        let denied = ask(
            &mut ctx,
            json!({"op": "memory_manage", "action": "upsert", "key": "nope", "entry": "x"}),
        )
        .await;
        assert!(denied["error"].as_str().unwrap_or("").contains("--auto"), "{denied}");

        ctx.auto = true;
        let up = ask(
            &mut ctx,
            json!({"op": "memory_manage", "action": "upsert", "scope": "project", "key": "style", "entry": "be brief"}),
        )
        .await;
        assert_eq!(up["text"].as_str(), Some("remembered style"), "{up}");
        let got = ask(&mut ctx, json!({"op": "memory_manage", "action": "read", "key": "style"})).await;
        assert!(got["text"].as_str().unwrap_or("").contains("be brief"), "{got}");
        let keys = ask(&mut ctx, json!({"op": "memory_manage", "action": "list", "scope": "project"})).await;
        assert!(keys["text"].as_str().unwrap_or("").contains("style"), "{keys}");
        let user = ask(
            &mut ctx,
            json!({"op": "memory_manage", "action": "upsert", "scope": "user", "key": "tone", "entry": "calm"}),
        )
        .await;
        assert_eq!(user["text"].as_str(), Some("remembered tone"), "{user}");
        let tone = ask(&mut ctx, json!({"op": "memory_manage", "action": "read", "scope": "user", "key": "tone"})).await;
        assert!(tone["text"].as_str().unwrap_or("").contains("calm"), "{tone}");
        let gone = ask(&mut ctx, json!({"op": "memory_manage", "action": "remove", "key": "style"})).await;
        assert_eq!(gone["text"].as_str(), Some("removed style"), "{gone}");

        let created = ask(
            &mut ctx,
            json!({"op": "skill_manage", "action": "create", "scope": "project", "name": "review", "description": "Check diffs", "content": "Look at the diff."}),
        )
        .await;
        assert!(created["text"].as_str().unwrap_or("").contains("created skill review"), "{created}");
        let body = ask(&mut ctx, json!({"op": "skill_manage", "action": "read", "name": "review"})).await;
        assert!(body["text"].as_str().unwrap_or("").contains("Look at the diff."), "{body}");
        let patched = ask(
            &mut ctx,
            json!({"op": "skill_manage", "action": "patch", "name": "review", "old": "Look at the diff.", "new": "Read the diff."}),
        )
        .await;
        assert!(patched.get("error").is_none(), "{patched}");
        let body = ask(&mut ctx, json!({"op": "skill_manage", "action": "read", "name": "review"})).await;
        assert!(body["text"].as_str().unwrap_or("").contains("Read the diff."), "{body}");
        let index = ask(&mut ctx, json!({"op": "skill_manage", "action": "list", "scope": "project"})).await;
        assert!(index["text"].as_str().unwrap_or("").contains("review"), "{index}");
        let deleted = ask(&mut ctx, json!({"op": "skill_manage", "action": "delete", "name": "review"})).await;
        assert_eq!(deleted["text"].as_str(), Some("deleted skill review"), "{deleted}");
    }

    #[test]
    fn apply_outcome_merges_bundle_and_adopts() {
        let mut bundle = crate::store::HarnessBundle {
            instructions: "old".into(),
            tool_guidance: "old tools".into(),
            guardrails: "old guards".into(),
            subagent_policy: "old subs".into(),
            skills_index: "keep me".into(),
            meta_prompt: "old meta".into(),
            procedures: Vec::new(),
            lessons: vec![crate::store::LessonEntry {
                revision: 1,
                task: "prior".into(),
                verdict: "ADOPT".into(),
                lesson: "earlier".into(),
                score: None,
                at: 1,
            }],
        };
        let keep = crate::harness::Outcome {
            adopted: false,
            components: crate::harness::Components {
                instructions: "nope".into(),
                ..crate::harness::Components::default()
            },
            lesson: "keep it".into(),
            reflection: String::new(),
            verify_passed: None,
            verify_output: None,
            total_cost: 0.0,
        };
        let snapshot = bundle.clone();
        assert!(!apply_harness_outcome(&mut bundle, &keep, "task", 2, 10));
        assert_eq!(bundle, snapshot);

        let adopt = crate::harness::Outcome {
            adopted: true,
            components: crate::harness::Components {
                instructions: "new instr".into(),
                tool_guidance: "use rg".into(),
                guardrails: "no force".into(),
                subagent_policy: "one worker".into(),
                meta_prompt: "cite evidence".into(),
            },
            lesson: "tests must pass".into(),
            reflection: "ADOPT".into(),
            verify_passed: Some(true),
            verify_output: Some("ok".into()),
            total_cost: 0.2,
        };
        assert!(apply_harness_outcome(&mut bundle, &adopt, "fix the parser", 1, 99));
        assert_eq!(bundle.instructions, "new instr");
        assert_eq!(bundle.tool_guidance, "use rg");
        assert_eq!(bundle.guardrails, "no force");
        assert_eq!(bundle.subagent_policy, "one worker");
        assert_eq!(bundle.meta_prompt, "cite evidence");
        assert_eq!(bundle.skills_index, "keep me");
        assert_eq!(bundle.lessons.len(), 2);
        assert_eq!(bundle.lessons[0].lesson, "earlier");
        assert_eq!(bundle.lessons[1].revision, 1);
        assert_eq!(bundle.lessons[1].task, "fix the parser");
        assert_eq!(bundle.lessons[1].verdict, "ADOPT");
        assert_eq!(bundle.lessons[1].lesson, "tests must pass");
        assert_eq!(bundle.lessons[1].at, 99);
        assert_eq!(bundle.lessons[1].score, None);

        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("harness.db")).unwrap();
        let key = "claude:/tmp/proj";
        assert_eq!(
            store.adopt_harness(key, 0, &bundle, "tests must pass", "headless").unwrap(),
            Some(1)
        );
        assert_eq!(
            store.adopt_harness(key, 0, &bundle, "stale", "headless").unwrap(),
            None
        );
        let (loaded, rev) = store.load_harness(key).unwrap().unwrap();
        assert_eq!(rev, 1);
        assert_eq!(loaded, bundle);
        let history = store.harness_history(key, 10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].0, 1);
        assert_eq!(history[0].3, "headless");
        assert_eq!(history[0].2, "tests must pass");
    }
}
