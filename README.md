# tama

A terminal control room for coding agents. Rust + ratatui.

tama drives the agent CLIs you are already signed in to, so it works with
your existing subscriptions — no API keys, no token resale:

| agent    | how tama talks to it                                   | login it uses           |
|----------|--------------------------------------------------------|-------------------------|
| claude   | `claude -p` stream-json, approvals over stdio          | Claude Pro/Max or API   |
| codex    | `codex app-server` JSON-RPC (same as the Codex app)    | ChatGPT plan or API     |
| gemini   | `gemini --acp` (Agent Client Protocol)                 | Google login            |
| opencode | `opencode acp`                                         | whatever opencode has   |
| any ACP  | `~/.config/tama/agents.json` → `{"name": ["cmd","arg"]}` | its own                 |
| cursor, copilot, grok, droid, goose, kiro, kimi, qwen, … | ACP, launch args from the public ACP registry; listed when the binary is on PATH | each agent's own login |

## The screen

The top of the screen is the **street**: one lane per agent. Each lane draws
its recent activity as a light trail — bright where it worked just now,
fading where it worked earlier. When an agent needs you, its lamp beats a
rhythm instead of just changing colour: a double beat for an approval, one
slow beat for a finished turn you haven't read, a long pulse for a failure.
The terminal bell rings when a lane you're not looking at asks for approval.

Below the street is the focused thread up close, then the composer.

## Keys

```
enter            send (queues if the agent is mid-turn)
alt-enter/ctrl-j newline
tab / shift-tab  next / previous lane
y a n (or 1-9)   answer an approval;  esc defers it, ctrl-g brings it back
ctrl-c           interrupt the focused agent; on an idle screen, quit
ctrl-d           diff of the thread's working tree
pgup / pgdn      scroll;  esc jumps back to the bottom
```

## Commands

```
/new [claude|codex|gemini|opencode|<agent>] [wt] [bili] [model]
        wt   – give the thread its own git worktree on branch tama/tN
        bili – route through billion-context compression
/model <name>          switch model mid-thread
/handoff <agent> [note] start a new thread on another agent with this transcript
/bili on|off           toggle compression (agent restarts, session resumes)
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
./target/release/tama [dir] [--night]
```

Threads persist in SQLite (`~/Library/Application Support/tama` on macOS,
`$TAMA_DATA` to override) and resume their agent session on the next message.

## Why it stays smooth

- Agent I/O runs on separate tasks; input is never blocked by a chatty agent.
- Redraws happen only when state changed, capped to one per 8 ms; bursts of
  streamed tokens are coalesced into a single frame.
- Nothing ticks while nothing moves: 0% CPU idle.
- Rendered markdown is cached per message and width; only the message that is
  still streaming is re-laid out, and only visible lines are drawn.
