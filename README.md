# hosh

A courtyard for your coding agents, in the terminal. Rust + ratatui.

*Hosh* is the shared courtyard of an old Cairo housing block. You look down
from the roof at night: every thread is a room, and you can tell what each
agent is doing by how much light its window throws.

hosh drives the agent CLIs you are already signed in to, so it works with
your existing subscriptions — no API keys, no token resale:

| agent    | how hosh talks to it                                     | login it uses           |
|----------|----------------------------------------------------------|-------------------------|
| claude   | `claude -p` stream-json, approvals over stdio            | Claude Pro/Max or API   |
| codex    | `codex app-server` JSON-RPC (same as the Codex app)      | ChatGPT plan or API     |
| agy      | `agy acp` — Antigravity (formerly Gemini CLI)            | Google login            |
| opencode | `opencode acp`                                           | whatever opencode has   |
| any ACP  | `~/.config/hosh/agents.json` → `{"name": ["cmd","arg"]}` | its own                 |
| cursor, copilot, grok, droid, goose, kiro, kimi, qwen, vibe, … | ACP, launch args from the public ACP registry; listed when the binary is on PATH | each agent's own login |

## The screen

**The court** (left, at 120+ columns). The rooms sit low at the bottom, two
to a row. A window's light is its state:

| window              | means                                   |
|---------------------|-----------------------------------------|
| dark                | idle                                    |
| low glow            | finished a turn you haven't read        |
| steady tungsten     | working — brighter the busier it is     |
| hot white, blinking | needs you (an approval is waiting)      |
| ember               | failed                                  |

Above the rooms, the answer to the question you opened hosh for is set in
big stacked type: `CODEX NEEDS YOU`, `AGY IS DIGGING`, `3 ROOMS DIGGING`,
`CLAUDE IS DONE`, `ALL QUIET`. Narrower terminals fold the rooms into a
one-row strip of lit windows.

**The transcript** is dug in strata: every turn is a numbered layer
(`── 03 ──`). Code blocks and diffs are syntax-highlighted. A header band
shows agent, model, branch, context fill and usage.

Light and dark are carried by brightness, not hue, so states stay readable
in 256-colour terminals (Terminal.app) as well as truecolor.

## Keys

```
enter            send (queues if the agent is mid-turn)
alt-enter/ctrl-j newline
tab / shift-tab  next / previous room   (mouse: click a room)
y a n (or 1-9)   answer an approval;  esc defers it, ctrl-g brings it back
ctrl-c           stop the focused agent (queued messages return to the composer);
                 on an idle screen, quit
ctrl-\           split: two threads side by side;  ctrl-o switches pane
ctrl-d           diff of the thread's working tree
ctrl-y           copy the last reply (OSC 52, works over ssh/tmux)
pgup / pgdn      scroll;  esc jumps back to the bottom
```

Drag an image file onto the window (or `/image <path>`) to attach it; it is
sent with the next message to claude, codex or any ACP agent that accepts
images.

## Commands

```
/new [claude|codex|agy|opencode|<agent>] [wt] [bili] [model]
        wt   – give the thread its own git worktree on branch hosh/tN
        bili – route through billion-context compression
/model [name|n]        list models / switch mid-thread
/handoff <agent> [note] start a new thread on another agent with this transcript
/bili on|off           toggle compression (agent restarts, session resumes)
/split  /image <path>  /copy
/diff  /commit <msg>  /push  /pr     review and ship from the thread's tree
/rename <title>  /close  /day  /night  /quit
```

## billion-context

With `bili` installed (`npm install -g billion-context --prefix=~/.local`),
`/new claude bili` launches the agent as `bili claude -- …`, so long sessions
get compressed instead of hitting the context wall. Off by default. Claude's
Remote Control is unavailable while routed through bili.

## Build

```
cargo build --release
./target/release/hosh [dir] [--night|--day]
```

Threads persist in SQLite (`~/Library/Application Support/hosh` on macOS,
`$HOSH_DATA` to override; an old tama database is adopted on first run) and
resume their agent session on the next message. `HOSH_THEME=day` for the
noon palette, `HOSH_COLOR=256` to force 256-colour output.

## Why it stays smooth

- Agent I/O runs on separate tasks; input is never blocked by a chatty agent.
- Every frame is wrapped in synchronized output, so terminals show it whole —
  no tearing. Keys draw immediately; streamed tokens are coalesced, at most
  one frame per 8 ms.
- Two clocks: ambient light (blinks, spinners) at ~8 fps, motion (eased
  scrolling) at ~120 fps only while something glides. Nothing ticks while
  nothing moves: 0% CPU idle.
- Rendered markdown and highlighting are cached per message and width; only
  the message still streaming is re-laid out, and only visible lines are drawn.
  A 3,600-block thread scrolls and resizes in well under a millisecond a frame.
