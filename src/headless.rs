//! Headless CLI runner (`kiln run`) for one-shot prompts, goal loops, standing jobs, and CI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

static SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

pub const HELP: &str = "\
kiln run — run a coding agent headlessly for CI, goal loops, or standing jobs

USAGE:
  kiln run [OPTIONS] <prompt...>
  kiln run [OPTIONS] --goal <text> [--check <cmd>] [--budget <n>]
  kiln run [OPTIONS] --standing <room_id|all>

OPTIONS:
  -a, --agent <name>         Agent provider: claude (default), codex, agy, opencode,
                             a preset (cursor, copilot, grok, ...), or agents.json entry
  -m, --model <model>        Model id override
  -d, --dir <path>           Working directory (default: current directory)
      --auto                 Auto-allow risky tools (write, edit, bash, integrations)
      --ephemeral            Do not read/write kiln.db (invalid with --standing)
      --goal <text>          Run a goal loop until --check passes or agent says GOAL MET
      --check <cmd>          Shell command run after each goal turn (requires --goal)
      --budget <n>           Maximum turns for --goal (default: 8; requires --goal)
      --standing <id|all>    Run due standing job(s) from Store and record runs_today/note/cards
      --force                Run specified --standing job(s) even if next run is in the future
  -h, --help                 Show this help message

POLICY:
  Read-only tools (read, grep, glob, ls, github_issues, github_ci, linear_issues) are
  always allowed. Without --auto, mutating/shell tools are safely denied unless permitted
  by a standing room's autopilot rules.

EXIT STATUS:
  0  Turn/goal/standing run succeeded (or no standing jobs were due)
  1  Invalid arguments, provider error/exit, or goal budget exhausted";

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
            s if s.starts_with('-') => {
                return Err(format!("unknown option: {a} (see `kiln run --help`)"));
            }
            _ => prompt_parts.push(a.clone()),
        }
        i += 1;
    }

    let prompt = prompt_parts.join(" ");
    let has_prompt = !prompt.trim().is_empty();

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
        return Err("--check and --budget require --goal".into());
    }

    if !has_prompt {
        return Err("missing prompt, --goal, or --standing (see `kiln run --help`)".into());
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
    if crate::tools::read_only(name) || crate::integrations::read_only(name) {
        return ToolPolicy::Allow;
    }
    if let Some(st) = standing {
        let autopilot = st.autopilot && cwd.starts_with(worktrees_dir);
        let pilot_ok = autopilot
            && match name {
                "write" | "edit" => crate::tools::inside(cwd, args["path"].as_str().unwrap_or("/")),
                "bash" => crate::integrations::autopilot_bash(args["command"].as_str().unwrap_or("")),
                "github_issue_create" => !st.public,
                "github_pr" | "linear_create" | "slack_post" => true,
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
    }
}

fn resolve_dir(dir: Option<&Path>) -> anyhow::Result<PathBuf> {
    let p = match dir {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir()?,
    };
    Ok(p.canonicalize()?)
}

/// RAII guard for the temporary Unix socket.
struct SockGuard {
    path: PathBuf,
    accept_task: tokio::task::JoinHandle<()>,
}

impl Drop for SockGuard {
    fn drop(&mut self) {
        self.accept_task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

fn bind_socket(out: UnboundedSender<Msg>) -> Option<(PathBuf, SockGuard)> {
    let seq = SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("kiln-run-{}-{seq}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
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
        },
    ))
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
}

impl HeadlessContext {
    fn handle_delegate(&mut self, req: Value, reply: Reply) {
        let op = req["op"].as_str().unwrap_or("").to_string();
        let mut args = req.clone();
        if let Some(o) = args.as_object_mut() {
            o.remove("op");
            o.remove("room");
        }

        if crate::tools::NAMES.contains(&op.as_str()) || crate::integrations::NAMES.contains(&op.as_str()) {
            let worktrees = crate::store::data_dir().join("worktrees");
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
        link,
        full: auto,
        orchestrate,
        python,
        native,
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

async fn run_turn(
    cmd_tx: &UnboundedSender<Cmd>,
    msg_rx: &mut UnboundedReceiver<Msg>,
    ctx: &mut HeadlessContext,
    prompt: String,
) -> anyhow::Result<TurnResult> {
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
            _ = tokio::signal::ctrl_c() => {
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
    );
    let mut ctx = HeadlessContext {
        room_id,
        cwd,
        auto: opts.auto,
        standing: None,
        store,
        cards,
        posted_card: false,
        kernel: None,
    };
    let cmd_tx = provider::spawn(room_id, spec, msg_tx);
    let turn = run_turn(&cmd_tx, &mut msg_rx, &mut ctx, prompt).await?;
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
    );
    let mut ctx = HeadlessContext {
        room_id,
        cwd: cwd.clone(),
        auto: opts.auto,
        standing: None,
        store,
        cards,
        posted_card: false,
        kernel: None,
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

    let outcome = loop {
        let turn_num = match &goal {
            Drive::Goal { turns, .. } => *turns,
            _ => 0,
        };
        eprintln!("[goal {turn_num}/{budget}] starting turn");
        let turn = run_turn(&cmd_tx, &mut msg_rx, &mut ctx, prompt).await?;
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

    for mut meta in due_rooms.drain(..) {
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
        );
        let mut ctx = HeadlessContext {
            room_id: meta.id,
            cwd,
            auto,
            standing: Some(st_snapshot),
            store: Some(store),
            cards,
            posted_card: false,
            kernel: None,
        };

        eprintln!(
            "[standing #{} {}] running check (runs_today={}/{})",
            meta.id,
            meta.title,
            meta.standing.as_ref().map_or(0, |s| s.runs_today),
            meta.standing.as_ref().map_or(0, |s| s.budget),
        );
        let cmd_tx = provider::spawn(meta.id, spec, msg_tx);
        let turn_res = run_turn(&cmd_tx, &mut msg_rx, &mut ctx, prompt).await;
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
                if let Some(st) = &mut meta.standing {
                    st.note = "failed".into();
                }
                store.save(&meta, &blocks, Some(run_from.min(blocks.len())))?;
                failures.push(format!("room #{}: {e:#}", meta.id));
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
}
