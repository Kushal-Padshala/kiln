//! kiln: every coding agent you are signed in to, in one terminal.
//!
//! Event-driven: the screen redraws only when something changed, at most
//! once per frame (~120 fps cap), and ticks only while something animates.
//! Agent I/O runs on its own tasks, so a chatty agent never blocks input.

mod app;
mod attachment;
mod connect;
mod csv;
mod doc;
mod docpdf;
mod docfmt;
mod pdfium;
mod drive;
mod integrations;
mod entrance;
mod pic;
mod video;
mod chrome;
mod octopus;
mod pix;
mod scene;
mod event;
mod explorer;
mod file_transfer;
mod git;
mod harness;
mod headless;
mod hl;
mod import;
mod md;
mod memory;
mod menu;
mod perf;
mod prompts;
mod provider;
mod research;
mod standing;
mod store;
mod theme;
mod todo;
mod kernel;
mod kern;
mod tools;
mod ui;
mod update;
mod usage;
mod weather;

use std::io::stdout;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, EventStream,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use futures::StreamExt;
use tokio::sync::mpsc;

const FRAME: Duration = Duration::from_millis(8);
/// Ambient light (blinks, spinners, clocks): ~8 fps.
const TICK: Duration = Duration::from_millis(app::STEP_MS);
/// Motion (eased scrolling): ~120 fps, only while something glides.
const GLIDE: Duration = Duration::from_millis(8);
/// Art (the kiln entrance, the welcome's fire, the drifting landscape): 60 fps,
/// only while it moves.
const ART: Duration = Duration::from_micros(16_667);

/// Buffered stdout that counts bytes and only reaches the terminal on `push`,
/// so a whole synchronized frame leaves in one write.
struct Out {
    buf: Vec<u8>,
    pub sent: u64,
}

impl std::io::Write for Out {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Out {
    fn push(&mut self) -> std::io::Result<usize> {
        use std::io::Write;
        let n = self.buf.len();
        let mut o = stdout().lock();
        o.write_all(&self.buf)?;
        o.flush()?;
        self.buf.clear();
        self.sent += n as u64;
        Ok(n)
    }
}

fn main() -> anyhow::Result<()> {
    perf::init();
    // Two workers: one for the UI loop, one for agent I/O. More threads only cost memory.
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let r = rt.block_on(run());
    perf::flush();
    let _ = std::fs::remove_file(std::env::temp_dir().join(format!("kiln-{}.sock", std::process::id())));
    r
}

/// `kiln run` is the headless CLI unless the only argument is an existing directory.
fn headless_args(args: &[String]) -> Option<&[String]> {
    headless_args_if(args, |name| std::path::Path::new(name).is_dir())
}

fn headless_args_if<'a>(args: &'a [String], is_dir: impl Fn(&str) -> bool) -> Option<&'a [String]> {
    let (first, rest) = args.split_first()?;
    if first != "run" {
        return None;
    }
    // Bare `kiln run` opens a folder named `run`. Flags or a prompt stay headless,
    // including `kiln run --help`, even when that folder exists.
    if rest.is_empty() && is_dir(first) {
        return None;
    }
    Some(rest)
}

/// `gate` / `mcp` / `usage` / `cost` are subcommands unless that name is an existing
/// directory and the argv has none of the subcommand's own flags.
fn is_named_subcommand(name: &str, args: &[String], flag: Option<&str>, is_dir: impl Fn(&str) -> bool) -> bool {
    if flag.is_some_and(|f| args.iter().any(|a| a == f)) {
        return true;
    }
    !is_dir(name)
}

async fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(rest) = headless_args(&args) {
        return headless::cli(rest).await;
    }
    if args.first().map(String::as_str) == Some("update")
        && (args.iter().any(|a| matches!(a.as_str(), "--check" | "--demo" | "-h" | "--help")) || !std::path::Path::new("update").is_dir())
    {
        return update::cli(&args[1..]).await;
    }
    let mut night = !std::env::var("KILN_THEME").is_ok_and(|v| v == "day");
    let mut cwd = std::env::current_dir()?;
    let mut ephemeral = false;
    let is_dir = |name: &str| std::path::Path::new(name).is_dir();
    for a in &args {
        match a.as_str() {
            "--night" => night = true,
            "--day" => night = false,
            "--ephemeral" => ephemeral = true,
            "-h" | "--help" => {
                println!("kiln [dir] [--night|--day] [--ephemeral]\nkiln update [--check|--demo]\nkiln run --help\nkiln run --evolve [--k n] [--mode sequential|parallel] [--check cmd] <task>\n\nEvery coding-agent CLI you are signed in to, in one terminal: claude, codex, agy\n(Antigravity), opencode, cursor, copilot, grok and any ACP agent listed in\n~/.config/kiln/agents.json. Each conversation is a room.");
                return Ok(());
            }
            "gate" if is_named_subcommand("gate", &args, None, is_dir) => return gate(),
            "mcp" if args.as_slice().get(1).is_some_and(|a| a == "--research") => {
                return research::serve();
            }
            "mcp" if is_named_subcommand("mcp", &args, Some("--project"), is_dir) => {
                let a: Vec<String> = std::env::args().collect();
                let project = a.iter().position(|x| x == "--project").and_then(|i| a.get(i + 1)).cloned();
                return todo::serve(project);
            }
            "usage" | "cost" if is_named_subcommand(a, &args, Some("--all"), is_dir) => {
                let t = std::time::Instant::now();
                let (rows, off) = usage::scan(&store::data_dir());
                let here = git::root(&cwd).map(|r| r.to_string_lossy().into_owned());
                let all = std::env::args().any(|a| a == "--all");
                let p = if all { None } else { here.as_deref() };
                if let Some(p) = p {
                    println!("{}  (pass --all for every project)\n", usage::short(p));
                }
                print!("{}", usage::report(&rows, off, p));
                eprintln!("indexed in {:.2}s", t.elapsed().as_secs_f64());
                return Ok(());
            }
            "--all" => {}
            "-V" | "--version" => {
                println!("kiln {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            p => cwd = PathBuf::from(p).canonicalize()?,
        }
    }
    let pal = if night { theme::Pal::night() } else { theme::Pal::day() };
    let store = if ephemeral { None } else { store::Store::open().ok() };
    perf::mark("init.store", 0);

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = app::App::new(pal, cwd, tx, store);
    perf::mark("init.app", 0);

    drop(ratatui::init());
    let mut terminal = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(Out { buf: Vec::with_capacity(64 * 1024), sent: 0 }))?;
    perf::mark("init.term", 0);
    let exit_after_first = std::env::var_os("KILN_EXIT_AFTER_FIRST_FRAME").is_some();
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
    perf::mark("init.kbd", 0);
    let _ = execute!(stdout(), EnableBracketedPaste, EnableMouseCapture);
    if enhanced {
        let _ = execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
    }

    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut glide = tokio::time::interval(GLIDE);
    glide.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut art = tokio::time::interval(ART);
    art.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_draw = Instant::now() - FRAME;
    // Closing the terminal tab (SIGHUP) or a kill (SIGTERM) still saves threads.
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    let result: anyhow::Result<()> = async {
        loop {
            if app.dirty && last_draw.elapsed() >= FRAME {
                // Synchronized output: the terminal shows the whole frame at once (no tearing).
                let t0 = Instant::now();
                let _ = crossterm::queue!(terminal.backend_mut(), crossterm::terminal::BeginSynchronizedUpdate);
                terminal.draw(|f| ui::draw(f, &mut app))?;
                // Pictures the frame shows go to the terminal ahead of it.
                let pics = pic::take_pending();
                if !pics.is_empty() {
                    terminal.backend_mut().writer_mut().buf.splice(0..0, pics);
                }
                let _ = crossterm::queue!(terminal.backend_mut(), crossterm::terminal::EndSynchronizedUpdate);
                let t1 = Instant::now();
                let n = terminal.backend_mut().writer_mut().push()?;
                perf::mark("push_us", t1.elapsed().as_micros() as u64);
                app.dirty = false;
                last_draw = Instant::now();
                if perf::on() {
                    perf::mark("draw_us", (last_draw - t0).as_micros() as u64);
                    perf::mark("frame", n as u64);
                }
                if exit_after_first {
                    app.quit = true;
                }
            }
            if app.quit {
                break;
            }
            if let Some(request) = app.login_request.take() {
                let (name, account, login) = match &request {
                    app::LoginRequest::Provider(name) => (name.as_str(), false, app.login_cmd(name)),
                    app::LoginRequest::AgyAccount => ("agy", true, Some(("agy".into(), &[][..]))),
                };
                if let Some((program, args)) = login {
                    // The provider owns browser auth and credentials. Give its login
                    // process the real terminal, then rebuild our input stream.
                    app.save_sessions();
                    drop(events);
                    if enhanced { let _ = execute!(stdout(), PopKeyboardEnhancementFlags); }
                    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
                    ratatui::restore();
                    if account {
                        println!("Antigravity account · use /logout if signed in, then sign in with the account you want.");
                        println!("Use /exit to return to Kiln. If /logout exits Antigravity, run /account agy again to sign in.\n");
                    } else {
                        println!("Connecting {name}. Complete the provider's sign-in to return to Kiln.\n");
                    }
                    let child = tokio::process::Command::new(&program).args(args)
                        .stdin(std::process::Stdio::inherit()).stdout(std::process::Stdio::inherit())
                        .stderr(std::process::Stdio::inherit()).kill_on_drop(true).spawn();
                    let status = match child {
                        Err(error) => Err(error),
                        Ok(mut child) => loop {
                            tokio::select! {
                                result = child.wait() => break result,
                                Some(msg) = rx.recv() => app.on_msg(msg),
                                _ = hup.recv() => { app.quit = true; let _ = child.kill().await; break child.wait().await; },
                                _ = term.recv() => { app.quit = true; let _ = child.kill().await; break child.wait().await; },
                            }
                        },
                    };
                    crossterm::terminal::enable_raw_mode()?;
                    execute!(stdout(), crossterm::terminal::EnterAlternateScreen)?;
                    let _ = execute!(stdout(), EnableMouseCapture, EnableBracketedPaste);
                    if enhanced { let _ = execute!(stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)); }
                    let (width, height) = crossterm::terminal::size()?;
                    terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
                    events = EventStream::new();
                    app.flash = None;
                    let ok = status.as_ref().is_ok_and(|s| s.success());
                    if !ok {
                        app.flash = Some(("Sign-in did not complete. Retry or check the provider CLI.".into(), Instant::now()));
                    }
                    app.refresh_connections();
                    app.refresh_linked();
                    if account && ok && !app.quit {
                        app.reload_agy_account();
                    } else if name == "github" && ok {
                        app.flash = Some(("GitHub connected · agents can now file issues and open PRs".into(), Instant::now()));
                    }
                    last_draw = Instant::now() - FRAME;
                    continue;
                }
            }
            let frame_due = tokio::time::sleep(FRAME.saturating_sub(last_draw.elapsed()));
            app.heal_socket();
            let reap_in = app.reap();
            let reap_due = tokio::time::sleep(reap_in.unwrap_or(Duration::from_secs(3600)) + Duration::from_millis(50));
            // One timer for the earliest reminder; nothing ticks while none is due.
            let remind_at = [app.next_reminder(), app.next_loop(), app.next_standing(), app.next_kernel()].into_iter().flatten().min();
            let remind_due = tokio::time::sleep(Duration::from_secs(remind_at.map(|t| (t - todo::now()).clamp(0, 86400) as u64).unwrap_or(3600)) + Duration::from_millis(200));
            let weather_in = app.weather_refresh_in();
            let weather_due = tokio::time::sleep(weather_in.unwrap_or_default());
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(ev)) => {
                    let is_key = matches!(ev, crossterm::event::Event::Key(_));
                    if is_key {
                        perf::mark("key", 0);
                    }
                    app.on_event(ev);
                    // Keys feel instant: draw right away instead of waiting out the frame gate.
                    // (Never poll the EventStream with a no-op waker: it loses its wakeup.)
                    if is_key && app.dirty {
                        last_draw = Instant::now() - FRAME;
                    }
                }
                    Some(Err(e)) => return Err(e.into()),
                    None => break,
                },
                Some(msg) = rx.recv() => {
                    perf::mark("msg", 0);
                    app.on_msg(msg);
                    // Coalesce bursts of streamed deltas into one frame.
                    while let Ok(m) = rx.try_recv() {
                        app.on_msg(m);
                    }
                }
                _ = glide.tick(), if app.motion() => app.on_tick(),
                _ = art.tick(), if app.art_moving() && !app.motion() => app.dirty = true,
                _ = tick.tick(), if app.animating() && !app.motion() => app.on_tick(),
                _ = frame_due, if app.dirty => {}
                _ = reap_due, if reap_in.is_some() => {}
                _ = weather_due, if weather_in.is_some() => {
                    app.refresh_weather(false);
                    app.dirty = true;
                }
                _ = remind_due, if remind_at.is_some() => {
                    app.fire_reminders();
                    app.fire_loops();
                    app.fire_standing();
                    app.fire_kernel();
                    ring(&mut app.notify);
                }
                _ = hup.recv() => app.quit = true,
                _ = term.recv() => app.quit = true,
            }
        }
        Ok(())
    }
    .await;

    if !exit_after_first {
        app.save_all();
    }
    if enhanced {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
    {
        use std::io::Write;
        let freed = pic::forget_all();
        if !freed.is_empty() {
            let _ = stdout().write_all(&freed);
        }
    }
    ratatui::restore();
    if result.is_ok() && app.update_restart {
        if let Ok(current) = std::env::current_exe() {
            use std::os::unix::process::CommandExt;
            let exe = crate::update::launch_exe(&current);
            let orig_args: Vec<String> = std::env::args().skip(1).collect();
            let err = std::process::Command::new(exe).args(orig_args).exec();
            return Err(err.into());
        }
    }
    result
}

/// Bell plus a desktop notification (OSC 9 — iTerm2, kitty, WezTerm, Ghostty).
/// Inside tmux the OSC is wrapped for passthrough.
fn ring(notify: &mut Vec<String>) {
    use std::io::Write;
    if notify.is_empty() {
        return;
    }
    let mut out = String::from("\x07");
    let tmux = std::env::var_os("TMUX").is_some();
    for text in notify.drain(..) {
        let text: String = text.chars().filter(|c| !c.is_control()).take(200).collect();
        let osc = format!("\x1b]9;kiln ⏰ {text}\x07");
        if tmux {
            out.push_str(&format!("\x1bPtmux;{}\x1b\\", osc.replace('\x1b', "\x1b\x1b")));
        } else {
            out.push_str(&osc);
        }
    }
    let mut so = std::io::stdout();
    let _ = so.write_all(out.as_bytes());
    let _ = so.flush();
}

/// Claude PreToolUse hook for orchestrator rooms: the main agent may plan, ask and
/// delegate; any other tool it calls itself is refused with a pointer to the Agent tool.
/// Subagents' calls carry an `agent_id` and always pass.
fn gate() -> anyhow::Result<()> {
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
    let v: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    if let Some(reason) = gate_verdict(&v) {
        println!("{}", serde_json::json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}));
    }
    Ok(())
}

const ORCHESTRATOR_TOOLS: &[&str] = &[
    "Agent", "Task", "TodoWrite", "ToolSearch", "AskUserQuestion", "ExitPlanMode", "EnterPlanMode",
    "SendMessage", "TaskOutput", "TaskStop", "KillShell", "Skill",
];

fn gate_verdict(v: &serde_json::Value) -> Option<String> {
    if v["agent_id"].as_str().is_some_and(|s| !s.is_empty()) {
        return None;
    }
    let tool = v["tool_name"].as_str().unwrap_or("");
    // The orchestrator plans; even kiln's Python kernel belongs to its workers.
    if ORCHESTRATOR_TOOLS.contains(&tool) || (tool.starts_with("mcp__kiln__") && tool != "mcp__kiln__python" && !crate::tools::NAMES.iter().any(|n| tool == format!("mcp__kiln__{n}"))) {
        return None;
    }
    Some(format!(
        "This room is in orchestrator mode: you plan and delegate, subagents do the work. \
         Don't call {tool} yourself; give the step to a subagent with the Agent tool \
         (a self-contained brief, run_in_background for parallel work) or to another agent with agent_start."
    ))
}

#[cfg(test)]
mod gate_tests {
    use super::gate_verdict;
    use serde_json::json;

    #[test]
    fn orchestrator_may_only_delegate() {
        assert!(gate_verdict(&json!({"tool_name":"Bash"})).is_some());
        assert!(gate_verdict(&json!({"tool_name":"Edit","agent_id":""})).is_some());
        assert!(gate_verdict(&json!({"tool_name":"Agent"})).is_none());
        assert!(gate_verdict(&json!({"tool_name":"mcp__kiln__agent_start"})).is_none());
        assert!(gate_verdict(&json!({"tool_name":"mcp__other__write"})).is_some());
        assert!(gate_verdict(&json!({"tool_name":"Bash","agent_id":"a1"})).is_none());
        assert!(gate_verdict(&json!({"tool_name":"mcp__kiln__python"})).is_some());
        assert!(gate_verdict(&json!({"tool_name":"mcp__kiln__bash"})).is_some());
        assert!(gate_verdict(&json!({"tool_name":"mcp__kiln__read"})).is_some());
        assert!(gate_verdict(&json!({"tool_name":"mcp__kiln__python","agent_id":"a1"})).is_none());
    }

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn run_directory_is_not_headless_unless_flags_or_prompt() {
        use super::{headless_args_if, is_named_subcommand};
        let bare = sv(&["run"]);
        assert!(headless_args_if(&bare, |_| false).is_some());
        assert!(headless_args_if(&bare, |_| true).is_none());
        let help_args = sv(&["run", "--help"]);
        let help = headless_args_if(&help_args, |_| true).unwrap();
        assert_eq!(help, &["--help".to_string()]);
        let prompt_args = sv(&["run", "fix", "tests"]);
        let prompt = headless_args_if(&prompt_args, |_| true).unwrap();
        assert_eq!(prompt, &["fix".to_string(), "tests".to_string()]);
        let day = sv(&["--day", "run"]);
        assert!(headless_args_if(&day, |_| true).is_none());
        let gate = sv(&["gate"]);
        assert!(headless_args_if(&gate, |_| false).is_none());

        let dir = |name: &str| matches!(name, "gate" | "mcp" | "usage" | "cost" | "run");
        assert!(!is_named_subcommand("gate", &gate, None, dir));
        assert!(is_named_subcommand("gate", &gate, None, |_| false));
        let mcp = sv(&["mcp"]);
        let mcp_flag = sv(&["mcp", "--project", "p"]);
        assert!(!is_named_subcommand("mcp", &mcp, Some("--project"), dir));
        assert!(is_named_subcommand("mcp", &mcp_flag, Some("--project"), dir));
        let usage = sv(&["usage"]);
        let usage_all = sv(&["usage", "--all"]);
        let cost_all = sv(&["cost", "--all"]);
        assert!(!is_named_subcommand("usage", &usage, Some("--all"), dir));
        assert!(is_named_subcommand("usage", &usage_all, Some("--all"), dir));
        assert!(is_named_subcommand("cost", &cost_all, Some("--all"), dir));
        assert!(is_named_subcommand("usage", &usage, Some("--all"), |_| false));
    }
}
