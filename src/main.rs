//! hosh — a courtyard for your coding agents, in the terminal.
//!
//! Event-driven: the screen redraws only when something changed, at most
//! once per frame (~120 fps cap), and ticks only while something animates.
//! Agent I/O runs on its own tasks, so a chatty agent never blocks input.

mod app;
mod event;
mod git;
mod hl;
mod md;
mod provider;
mod store;
mod theme;
mod ui;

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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut night = !std::env::var("HOSH_THEME").is_ok_and(|v| v == "day");
    let mut cwd = std::env::current_dir()?;
    let mut ephemeral = false;
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--night" => night = true,
            "--day" => night = false,
            "--ephemeral" => ephemeral = true,
            "-h" | "--help" => {
                println!("hosh [dir] [--night|--day] [--ephemeral]\n\nA courtyard for the coding-agent CLIs you are signed in to: claude, codex, agy\n(Antigravity), opencode, cursor, copilot, grok and any ACP agent listed in\n~/.config/hosh/agents.json. Every thread is a room; its window shows its state.");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("hosh {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            p => cwd = PathBuf::from(p).canonicalize()?,
        }
    }
    let pal = if night { theme::Pal::night() } else { theme::Pal::day() };
    let store = if ephemeral { None } else { store::Store::open().ok() };

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = app::App::new(pal, cwd, tx, store);

    let mut terminal = ratatui::init();
    let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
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
    let mut last_draw = Instant::now() - FRAME;
    // Closing the terminal tab (SIGHUP) or a kill (SIGTERM) still saves threads.
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    let result: anyhow::Result<()> = async {
        loop {
            if app.dirty && last_draw.elapsed() >= FRAME {
                // Synchronized output: the terminal shows the whole frame at once (no tearing).
                let _ = execute!(stdout(), crossterm::terminal::BeginSynchronizedUpdate);
                terminal.draw(|f| ui::draw(f, &mut app))?;
                let _ = execute!(stdout(), crossterm::terminal::EndSynchronizedUpdate);
                app.dirty = false;
                last_draw = Instant::now();
            }
            if app.quit {
                break;
            }
            let frame_due = tokio::time::sleep(FRAME.saturating_sub(last_draw.elapsed()));
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(ev)) => {
                    app.on_event(ev);
                    // Keys feel instant: draw right away instead of waiting out the frame gate.
                    // (Never poll the EventStream with a no-op waker: it loses its wakeup.)
                    if app.dirty {
                        last_draw = Instant::now() - FRAME;
                    }
                }
                    Some(Err(e)) => return Err(e.into()),
                    None => break,
                },
                Some(msg) = rx.recv() => {
                    app.on_msg(msg);
                    // Coalesce bursts of streamed deltas into one frame.
                    while let Ok(m) = rx.try_recv() {
                        app.on_msg(m);
                    }
                }
                _ = glide.tick(), if app.motion() => app.on_tick(),
                _ = tick.tick(), if app.animating() && !app.motion() => app.on_tick(),
                _ = frame_due, if app.dirty => {}
                _ = hup.recv() => app.quit = true,
                _ = term.recv() => app.quit = true,
            }
        }
        Ok(())
    }
    .await;

    app.save_all();
    if enhanced {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result
}
