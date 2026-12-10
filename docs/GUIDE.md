# The kiln guide

Every coding agent you are signed in to, in one terminal. Rust + ratatui.
Back to the [README](../README.md).

Kiln drives each provider's own CLI and reuses its login. Eligible Claude and
ChatGPT subscriptions work through Claude Code and Codex respectively.
Other agents use their own authentication and billing; installing a CLI does
not prove subscription access.

| agent    | how kiln talks to it                                     | login it uses           |
|----------|----------------------------------------------------------|-------------------------|
| claude   | `claude -p` stream-json, approvals over stdio            | Claude Pro/Max or API   |
| codex    | `codex app-server` JSON-RPC (same as the Codex app)      | ChatGPT plan or API     |
| agy      | `agy acp` — Antigravity (formerly Gemini CLI)            | Google login            |
| opencode | `opencode acp`                                           | whatever opencode has   |
| any ACP  | `~/.config/kiln/agents.json` → `{"name": ["cmd","arg"]}` | its own                 |
| cursor, copilot, grok, droid, goose, kiro, kimi, qwen, vibe, … | ACP, launch args from the public ACP registry; listed when the binary is on PATH | each agent's own login |

## The screen

**Welcome.** With no rooms, kiln opens on one list: who works with you, whether
their login is already connected, and **start**. Type to start the highlighted
agent with that message, or click a row. **+ new** (top left) and `/welcome`
bring the list back at any time. Existing CLI logins are detected and reused.

**A room** is one conversation, laid out as a centred reading column. The
margin on its left names each part of the turn: **you**, the agent's name,
the tool verb with its state (`read ✓`, `bash ◌`, `edit ✕`), **thinks**, and
**error**. Your prompts sit on a raised slab; each tool call is one line.

**The composer** is one block under the column: the coloured line on top
glows while the agent works and turns bright when it needs you. Inside the
block are the model picker (`claude ▾`), **Side chat**, **Fork**, **Changes**,
**Loop**, **Goal**, **Todo**, **Details**, **+ image** and **send** (which
becomes **■ stop** during a turn). What does not fit goes behind **⋯**.

**The side column** appears on wide screens only while something is going on
beside the conversation: running subagents, background processes, side chats,
a loop or goal, or an unfinished plan. Rows are clickable.

The left sidebar groups rooms by **Needs you**, **Working**, **Done** and
**Conversations**. Click a room to switch to it. Narrow terminals use a
one-row room switcher so the conversation keeps its width.

Light and dark are carried by brightness, not hue, so states stay readable
in 256-colour terminals (Terminal.app) as well as truecolor.

## Models and provider switching

Click **Models** in the bottom controls, or press Ctrl-P. The picker opens
with every model currently reported by the installed providers. It refreshes
their lists in the background, with at most two discovery sessions at once.
The left column filters by provider. Search matches model names across providers.
A provider that has not supplied a list shows its default. Within a provider,
an unmatched search offers the typed model ID for that provider to validate.

Hover over a model to inspect its supported reasoning levels. Click or drag
the reasoning slider, then click the model to apply it. Switching providers
keeps the room and its visible history. The next message starts a session with
the new provider and carries the earlier transcript as context. Long histories
use a saved transcript file plus recent messages. Provider switching pauses
the room's loop or goal. Stop an active turn before switching.

## Getting started

```
brew install ratnam1510/tap/kiln
cd your-project && kiln
```

Kiln checks existing Claude and Codex logins and OpenCode's saved connections
when it opens. Click **Start** beside an installed provider to use its existing
setup immediately. No connection page or repeated sign-in is required. Clicking
while detection is running waits for the result and then starts automatically;
backing out cancels that pending launch.

Setup appears only for a missing CLI or a confirmed signed-out provider. **Installation guide** opens the provider's setup docs.
After installation, restart Kiln if your shell PATH changed.

If the CLI reports that you are signed out, **Sign in** runs its own login flow. Claude runs
`claude auth login --claudeai`; Codex runs `codex login`. The terminal temporarily
shows that CLI while you complete its browser login, then returns to Kiln and
checks the connection again. Credentials stay with the provider. API-key
billing is separate from subscription access. An expired login or organization
restriction can still prevent a subsequent request.

**New conversation** reopens the provider roster, including for people who
already have rooms. **Check connection again** refreshes installed/login state.
OpenCode's saved credential/environment counts indicate an existing setup,
not that every credential is still valid. Other ACP agents launch using their
normal CLI configuration; Kiln does not mislabel their authentication as verified.
Browser-only sessions are not imported as CLI credentials.

Once a conversation is open, type and send. Click **Models** to search all
reported models and change provider within the same room. **Side chat**,
**Changes**, **Todos**, and **Details** are clickable. Slash commands and the
Ctrl-K command palette remain available as optional shortcuts.

## Keys

```
enter            send (queues if the agent is mid-turn)
ctrl-k           command palette     ctrl-p  model picker     /  commands
alt-enter/ctrl-j newline
tab / shift-tab  next / previous room   (mouse: click a room)
y a n f (or 1-9) answer an approval (f = full access in this room);  esc defers it, ctrl-g brings it back
ctrl-c           stop the focused agent (queued messages return to the composer);
                 on an idle screen, quit
ctrl-\           open beside: side chat (s), fork (k), changes (c), usage (u),
                 import (h), another room (r);  again closes;  ctrl-o other side
ctrl-d           live diff: this turn → everything uncommitted → back to chat
ctrl-l           next lane (subagents, side chats, forks);  esc back to the room
ctrl-y           copy the last reply (OSC 52, works over ssh/tmux)
pgup / pgdn      scroll;  esc jumps back to the bottom
```

Everything on screen answers the mouse: hint-bar keys, the model and cost
chips in the header, approval buttons, the first-run agent buttons, a click in
the composer to place the cursor, and a click on any code block to copy it.

Drag files onto the window to attach them to the next message; several at
once work too, from anywhere on disk. Images go to the agent as images
(`/image <path>` also works). Documents (PDF, epub, docx, pptx, xlsx…) open in
the Docs reader beside the chat, and the agent is told to read them with
`doc_read`. Any other file goes along as its path. A dropped folder goes into
the message as its path. Each attachment shows as a chip: × or backspace on
an empty line removes it.

## Full access

By default agents ask before they run commands or edit files. To stop the
questions in one room, press `f` ("allow everything in this room") on any
approval, or click `asks first` in the room's header. The room then shows `⚡ full access`, and
kiln answers each permission itself with "allow once". Every action it lets
through is written in the room as an `auto-allowed · …` line.

- It applies per room, including that room's side chats, forks and helpers. It
  is off for new rooms, and it survives a restart.
- Questions still come to you, such as claude's AskUserQuestion or a plan to
  approve.
- Codex in a full-access room runs with `approvalPolicy: never` and no sandbox,
  so it can reach the network and write outside the project. If you turn full
  access on mid-turn, codex restarts with the new sandbox after that turn.
- To turn it off, click `⚡ full access` (or `/auto`). Agents ask again from the
  next request, because kiln never sends a provider's "always" answer for you.

With full access on, an agent can delete files, push code, and spend your
other providers' quota through hand-offs without asking. Use it in projects you
can afford to lose, or where everything is committed.

## Lanes and live diffs

A room can grow lanes, shown as tabs under its header (`◆ main  ⡿ Explore…
✓ Fix tests  ◇ side 2`) and as `⑃ 1/3` on the room in the sidebar.

On a window 110 columns or wider a lane opens in a panel beside its room, the
way Zeron does it: the room stays on the left, the panel has its own tabs, a
`+` for another side chat, a `×` to close, and its own composer. Each side
keeps its own draft; click a composer (or ctrl-o) to type there, esc in the
panel goes back to the room. An approval shows in the pane that asked and its
buttons can be clicked without moving your cursor. With no lane open, ctrl-\
shows the Open list. Narrower windows show the lane full screen with the same
tabs.

- **Subagents.** When claude calls its Agent tool, the subagent's own messages
  and tool calls go to a read-only lane instead of filling the main
  transcript. The tab spins while it works and turns ✓/✗ when the task ends;
  its final line is the bill (tools, tokens, time). Background subagents keep
  their room awake: idle reaping skips a room with a lane still running
  (untested live with a backgrounded subagent).
  Codex child threads are routed the same way (their `turn/completed` no longer
  ends the parent's turn); codex spawning is behind an unstable feature flag,
  so that path is untested live.
- **Side chats and forks, by asking.** Tell the agent "open an agy side chat",
  "spin up a codex chat for me" or "fork this conversation over to codex". It
  opens beside the room, on any signed-in agent. A fork carries the
  conversation so far (claude `--fork-session`, codex `thread/fork`, otherwise
  as a hand-over file, which also covers a fork asked for mid-turn). The room
  above is left untouched, and your keyboard stays where it was unless your
  composer was empty. Opening one costs nothing, so it is not gated.
- **Asking another agent for help.** Say "ask codex to review main.rs", "have
  agy write the tests" or "get a second opinion from claude". The agent hands
  the task over through kiln's `agent_start`/`agent_wait` tools. kiln asks you
  first ("claude wants codex to help": **y** yes, **a** always in this room,
  **n** no). The helper runs as a side chat you can watch and stop, and its
  final reply goes back to the asking agent. The asking agent does not have to
  wait: when a helper finishes, kiln wakes the asking room and sends it every
  reply that came in, batched into one message ("codex replied · sent to
  claude"). `agent_wait` is still there for agents that want to block. If a
  helper stops to ask you something, the question stays with you; the asking
  agent only hears that its helper is waiting on you. It works between claude,
  codex and agy in any direction (tested live). A helper cannot hand off again,
  a room has at most three at once, and each one uses the other provider's quota.
- **Subagents and background commands.** Claude subagents get their own lane as
  soon as claude calls them. Each running one has a **■** in the side column to
  stop just that subagent. Background commands show their latest output line
  under the row (read once a second, only while the column is on screen) and
  a **■** to stop them. Codex subagents also have a **■** to interrupt that
  child thread's active turn.
- Buttons and keys do the same: **◇ Side chat** / **⑂ Fork** in the toolbar,
  "◇ New with <agent>" in Details, or `/side [agent]`, `/fork [agent]`.

Side chats and forks share the room's folder, and say so. Start the room with
`wt` if lanes should not touch each other's files.

The `Δ 2 files +14 −3` chip on the lane row is the live diff of the current
turn. At each send kiln snapshots the working tree into a tree object through a
temporary index (your staging is untouched), then diffs against it after every
file-touching tool call, so your own uncommitted edits never show as the
agent's. It runs only on events, one git run at a time, never on a timer.
`ctrl-d` (or a click on the chip) opens it; again shows all uncommitted work.

## Todo and reminders

Every agent kiln starts gets kiln's own tools (`todo_add`, `todo_list`,
`todo_done`, `remind`) through a tiny built-in MCP server (`kiln mcp`), so you
can say "add 'check flaky test' to my todo" or "remind me in 20 minutes to
deploy" to claude, codex or agy and it lands in one list, scoped to the git
project. They run without an approval prompt; your other MCP servers are
untouched.

The `☐ 3` chip in a room's header opens the list (also `/todo`, ctrl-\ then
`t`). Click ☐ to tick, × to delete; type in the composer to add, with an
optional `@10m`, `@3pm` or `@tomorrow 9:00`. A reminder rings once at its
time: terminal bell, a desktop notification (OSC 9: iTerm2, kitty, WezTerm,
Ghostty; inside tmux it needs `set -g allow-passthrough on`), and the chip lights. One timer is armed for the
earliest reminder, so nothing ticks while you wait. kiln can't ring while it
isn't running; reminders that came due while it was closed are flagged on the
next launch.

## Docs and papers

The side panel's **Docs & papers** (⌘\ then `d`) lists every PDF, paper,
epub, docx, pptx, xlsx, html, Markdown and text file in the project (git's
view of the tree, ignores honoured). Enter or a click reads one in the panel
as Markdown: headings, lists, tables and code come through, and so do the
pictures. PDF figures, diagrams and logos are cut from the rendered page, and
images embedded in epub, docx, pptx, HTML and Markdown are decoded (PNG, JPEG,
GIF, WebP, BMP). In kitty and Ghostty they are real pixels, sharp enough to
read a diagram's labels (kitty graphics protocol with Unicode placeholders, so
they scroll and clip like text). Everywhere else, tmux and ssh included, they
are half-block pixel art. `KILN_GRAPHICS=kitty` or `KILN_GRAPHICS=blocks`
overrides the choice. Agents get a `[figure p3-2]` marker in their place.

The panel works with the mouse too. Drag a document out of the list onto the
message box to attach it (a click still opens it). Drag the reader's scroll
thumb, or click the track, to jump through a long paper. Click the title (↗)
to open the file in its own app.

↑↓ and the wheel scroll, ←/→ jump a page, esc goes back to the list.
The room stays beside it, so you can ask about what you're reading.

Agents read the same documents through kiln's MCP server, no slash command
needed:

- `docs_list`: find documents in the project
- `doc_read`: a document or a page range as Markdown; without a path, the one
  open in the panel ("summarize this paper")
- `doc_open`: show a document in the panel at a page ("open the attention
  paper at section 3")

PDFs are read with [PDFium](https://pdfium.googlesource.com/pdfium/), Google's
PDF engine. kiln doesn't ship it: the first PDF you open asks before fetching
one pinned build (about 4 MB) from
[pdfium-binaries](https://github.com/bblanchon/pdfium-binaries), checks its
SHA-256 and keeps it in kiln's data folder. An agent asks you the same way
before it calls `doc_read` with `setup: true`. `KILN_PDFIUM=/path/to/libpdfium`
uses one you already have. The page layout analysis (body and heading sizes,
running headers, lists, tables, code) is adapted from
[leaf](https://github.com/DeepanshuMishraa/leaf) (MIT). EPUB, Word, PowerPoint,
spreadsheets and HTML are read in pure Rust.

## kiln is the harness

The CLIs only carry the model calls. kiln supplies the system prompt and the tools:
read, write, edit, bash, grep, glob, ls. They run inside kiln, so every agent behaves the
same way, approvals look the same, and output is cut the same way (long output keeps its
head and tail). Reading never asks. Writing, editing and commands ask first unless the room
has full access, or you pressed `a` (always) for that tool in that room.

- **claude**: `--system-prompt` replaces Claude Code's prompt, and `--tools ""` removes its built-in tools. Enforced.
- **codex**: `baseInstructions` replaces codex's prompt, and `features.shell_tool` / `unified_exec` are off. Enforced for the shell; codex still has its own patch tool.
- **agy / ACP**: ACP can't replace the prompt or remove tools. kiln's prompt goes in front of the first message and tells the agent to use kiln's tools. Not enforced, but followed in testing.

`/native` (or the ⚒ row in Details) switches a room back to the CLI's own tools and prompt.

## Python mode (one tool)

`/python`, or the λ row in Details, gives a room a single tool: `python`. It runs code in a persistent Python kernel that kiln keeps for that room, much like a Jupyter cell. This idea comes from [Unharnessed](https://unharnessed.dev).

- **Variables stick.** Imports, helpers and big results stay in memory across calls, and also across the agent sleeping, resuming or switching model. Output over 20,000 characters is cut, so large results stay in variables instead of filling the context.
- **Built-ins:**
  - `bash(cmd)` starts a shell command in the background and returns a handle at once (`await h`, `h.tail()`, `h.kill()`).
  - `sh(cmd)` runs a command to the end.
  - `read(path, start, end)`, `write(path, text)` and `edit(path, old, new)` work with files.
- **Approval.** Each cell shows its code and asks first, unless the room has full access.
- **Enforcement per agent:**
  - Claude: enforced. Its built-in tools are switched off (`--tools ""`).
  - codex and agy: they keep their own shell, and the instructions ask them to use the kernel.
- **With orchestrator mode on,** the main agent still only delegates, and the workers get the kernel.
- **When the kernel ends.** It stops when you close the room or quit kiln, and ■ / ctrl-c interrupts a running cell.

## Orchestrator mode

New rooms start as a plain single session. Turn a room into an orchestrator
with `/orchestrate` (or the row in Details): the main agent plans, briefs
workers, reviews what comes back and reports; workers do every read, edit and
command. The header then shows **◈ orchestrator**; click it to switch back. Changing it restarts
the agent between turns, resuming its session.

- **claude** is held to it: kiln installs a `PreToolUse` hook (`kiln gate`) that
  refuses any tool call from the main agent except delegation and planning
  tools (Agent, TodoWrite, kiln's tools, questions). Subagents run with their
  normal tools and show up as lanes.
- **codex** runs read-only (`read-only` sandbox) and is told to hand each step to
  a codex worker through kiln's `agent_start`; anything it still asks to run is
  refused.
- **ACP agents (agy and others)** are told the same and any permission they ask
  for is refused; a tool their agent runs without asking cannot be stopped.

Workers follow the room's permission mode (asks first or full access), never
more. Up to six run at once per room, and kiln wakes the orchestrator with each
result, so it never polls. Briefing and reviewing every step costs more tokens
than doing the work directly; turn it off for quick edits.

## Standing agents and cards

Some agents should keep watching instead of doing one job and stopping. A standing agent is a room that wakes on a schedule, does its job, and either says nothing or brings you one decision as a card.

    /agent every 30m check CI on main and tell me when it breaks
    /agent every 2h codex review new commits for risky changes
    /agent run | pause | resume | stop      (on the focused standing room)

You can also use **+ new → ⟳ a standing agent** in the sidebar.

- **Cards** sit at the top of the sidebar under *For you*, or above the room when the window is narrow. Each card shows a one-line question, up to four facts, and the agent's recommendation. Answer with **yes →**, **← no**, **↑ reply** (type your own answer, then press enter), or **↓ later** (hides the card for 3 hours without waking the agent). The answer goes back to the agent as a message, and it acts on it.
- **Quiet runs leave no trace.** If a run finds nothing, the agent replies `NOTHING`, and kiln removes that run from the room. The room isn't marked unread, and only its "next" time moves.
- **Cheap between runs.** The room's process is put to sleep like any idle room, so a standing agent waiting for its next run uses no memory or CPU. Each agent has a budget of 12 runs a day. When the budget runs out, it pauses and tells you.
- **Safe by default.** A card is only a question. It never approves a command, and the agent's edits and commands still ask first unless you give the room full access. Helpers and subagents can't post cards. Each agent has at most one open card, and a newer card replaces the older one.
- **Only while kiln is open.** When you relaunch, an agent that is overdue runs once. It doesn't run once for every slot it missed.

Any agent can post a card, not only standing ones, through kiln's `card` tool.

## Fixer agents and connections

`/agent fixer` starts a standing agent in its own git worktree that runs every 2 hours. On each run it:

1. runs the tests and lint and checks GitHub CI
2. picks one problem it can prove, such as a failing test, a lint error or a red CI run
3. searches open issues, then files one with a fingerprint so the same problem is never filed twice
4. fixes it on a `kiln/fix-*` branch
5. opens a pull request
6. brings you a card asking you to review it

If nothing is wrong, it replies NOTHING and leaves no trace.

By default it asks before every change. `/agent autopilot`, which only you can turn on, lets it do these without asking:

- edit files inside its worktree
- run a fixed list of checks (`cargo test`, `npm test`, `pytest`, `git commit`, `git switch -c kiln/...`)
- file issues, at most 2 a day per repo
- open pull requests from `kiln/*` branches, at most 2 open at a time

These always ask: merging (kiln never merges), pushing any other branch, force-pushing, deleting, writing outside the worktree, and any other command. The agent's own bash can't run `git push` or `gh`; publishing goes only through kiln's tools. On a public repo, filing an issue is shown to you first.

`/connect`, or `⚭ connect` in the sidebar footer and on the welcome screen, shows and sets connections:

- **GitHub** uses your signed-in `gh`. If several accounts are signed in, kiln picks the one that owns the repo for each call, and never switches your active account.
- **Linear** takes a personal API key from Linear settings › API: `/connect linear <key>`, then `/connect linear team <KEY>`.
- **Slack** takes an incoming-webhook URL or an `xoxb-` bot token: `/connect slack <url or token>`, plus `/connect slack channel #name` for a bot token.
- **MCP servers** from `~/.claude.json` can be switched on for agent rooms with `/connect mcp <name>`.

Keys live in the macOS keychain. Agents never see them: an agent asks kiln, kiln makes the call, and anything that looks like a token is removed from text before it is posted. Linear and Slack take keys rather than OAuth because a signed-in CLI running in the background can't complete a browser sign-in.

## Loops and goals

Two ways to keep an agent working without you typing. Both are buttons
(**↻ Loop**, **◎ Goal**) in the room's toolbar and in Details.

- **Loop** — send the same prompt again: `/loop 10m x6 check CI and fix what broke`
  runs every 10 minutes, six times. With no interval it runs again as soon as
  each turn ends. A loop never fires while the room is busy, starting or
  waiting on an approval; it pauses on an error and when you type into the
  room. One timer is armed for the next run, so a waiting loop costs no CPU.
- **Goal** — work until something is true: `/goal x8 all tests pass check: cargo test`.
  After every turn kiln runs the check command itself in the room's folder.
  If it fails, the agent gets the goal again with the tail of the output; when
  it passes, the goal is met. Without `check:` kiln falls back to the agent
  ending its reply with `GOAL MET`, and says that it was self-reported. It
  stops at the turn budget (default 8), on ■, or when you type.

The room's sidebar row shows `↻ 2/6` or `◎ 3/8`; Details shows the next run,
the last check, and Pause / Resume / Stop. Loops and goals are saved with the
room. A running one keeps its room awake; a paused one lets it sleep. A loop
or goal pauses when the agent's turn fails or its process exits, and never
fires while the room is busy or waiting on an approval. Loops default to 10 runs.

**Big tasks go to subagents.** On by default (toggle in Details or
`/delegate`). kiln asks the agent to split multi-step or multi-file work into
parallel subagents and summarize; each one appears as a lane. The agent still
decides what counts as big, so small jobs it does itself. Claude gets it as
a system-prompt addition, codex as developer instructions; agy and opencode get it before the first message.
Codex only spawns subagents when its `multi_agent` feature is enabled, which
it isn't by default. Subagents use more of your plan's usage.

## Compare a task

In a direct Claude or Codex room, write a task in the composer and click
**Compare · 6 calls**. Enter still sends an ordinary message. For Codex, try
“Trace how this repository handles a cancelled turn and cite the relevant
functions.” For Claude, include the text you want it to work on in the draft.

Kiln first records a baseline, asks for revised instructions, and runs the
original task again with those instructions. A composer compares the outputs,
writes a combined instruction set, and a fresh session replays it. A final
model call compares the replay with the baseline. Every stage's answer is
saved in the transcript. **Stop comparison** cancels the current stage.

A Codex comparison uses a temporary checkout of the room's committed HEAD
with the CLI's read-only sandbox. A Claude comparison starts in an empty
directory with tools disabled. Each stage uses the room's configured model
and effort, or its provider default. The experiment runs up to six sequential
CLI sessions, with a three-minute timeout per session. Model usage depends
on the work each session performs.

When the reflector selects the replay, Kiln saves the composed instructions
and reflection for the next comparison in the same project and provider.
The verdict is model judgment. Concurrent comparisons can only update the
recipe version they started from. An interrupted comparison keeps completed
observations. Wide terminals show each stage in the **Run sheet**, alongside
the room's subagents, processes, and review controls.

This workflow implements prompt refinement inspired by the sequential recursion
in [Harness²](https://github.com/google-research/harness2/tree/6868817518876de8fd170c6a8354daca273b6191/harness2/core).
Kiln's ordinary coding turns, goal checks, and provider tool permissions are
separate from its comparison recipes.

## Clicking

Nearly everything you can do with a key you can do with the mouse: rooms, lane tabs,
`+`/`×`, header chips (model, cost, Δ changes, ■ stop, ☐ todo), approval
buttons, code blocks (copy), the go-to-bottom pill and the scrollbar (click or
drag), hint-bar keys, slash and palette rows, model-picker tabs and reasoning
levels, usage ranges and scope, the diff mode, launcher rows, todo checkboxes,
and × on attachments and queued messages (a queued message comes back to the
composer for editing). Still keyboard-only: composer editing keys and history
(↑), and the todo view's space/del (the row's ☐ and × do the same).

## Research

Type `/research <question>` to open a separate, read-only public-web research chat.
It searches several angles, reads sources, and reports findings with inline
citations and any gaps in the evidence. Follow up in the same chat, or use the
normal Stop control to interrupt a run. The chat uses Codex or Claude Code from
your existing login; choose one with `/research --agent claude|codex <question>`.

Research does not attach project files or grant the agent coding tools or your
other MCP integrations. Search terms go to the search provider. By default Kiln
offers DuckDuckGo search and direct page reading alongside the agent's built-in
search. To opt into Firecrawl, launch Kiln with `FIRECRAWL_API_KEY` in its
environment. Firecrawl handles Kiln's batched searches and can render public
pages that need JavaScript; those queries and URLs are sent to Firecrawl and may
use Firecrawl credits. Without a key, the built-in research tools still work.

## Commands

```
/new [claude|codex|agy|opencode|<agent>] [wt] [bili] [model]
        wt   – give the thread its own git worktree on branch kiln/tN
        bili – route through billion-context compression
/model [name] [effort] pick a model (opens the picker with no name)
/handoff <agent> [note] start a new thread on another agent; the full transcript
                       is written to a file it reads, only the tail is pasted
/cost                  spend today / 7d / 30d / all, by project, agent, model
                       (tab: this project ↔ all;  also `kiln usage [--all]`)
/import                resume a claude or codex session from this project as a room
/export [json]         save the room as Markdown (or JSON) under exports/
/bili on|off           toggle compression (agent restarts, session resumes)
/research <question>   public-web research with citations
/side [agent]          a side chat (or just ask: "open a codex side chat")
/fork [agent]          a copy of this conversation (or: "fork this to agy")
/todo [add text @10m]  your todo list for this project (tab: all projects)
/remind 10m|15:30 text ring a reminder: bell + desktop notification
/loop [10m] [x6] <prompt>        send a prompt again on a timer or after each turn
/goal [x8] <goal> [check: <cmd>] work until the check passes (or GOAL MET)
/loop pause|resume|stop  ·  /delegate   big tasks to subagents on/off
/orchestrate   main agent only plans and delegates (on for new rooms)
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
./target/release/kiln [dir] [--night|--day]
```

Threads persist in SQLite (`~/Library/Application Support/kiln` on macOS,
`$KILN_DATA` to override; an old tama database is adopted on first run) and
resume their agent session on the next message. `KILN_THEME=day` for the
noon palette, `KILN_COLOR=256` to force 256-colour output.

## Why it stays smooth

- Agent I/O runs on separate tasks; input is never blocked by a chatty agent.
- Every frame is wrapped in synchronized output, so terminals show it whole —
  no tearing. Keys draw immediately; streamed tokens are coalesced, at most
  one frame per 8 ms.
- Two clocks: ambient light (blinks, spinners) at ~8 fps, motion (eased
  scrolling) at ~120 fps only while something glides. Nothing ticks while
  nothing moves: 0% CPU idle.
- Rendered markdown and highlighting are cached per message and width. A
  streaming reply re-renders only its tail after the last closed paragraph: a
  50 KB markdown reply streamed over 346 frames draws in 1.28 ms at the start
  and 1.36 ms at the end.
- The transcript is measured from the bottom up, only as far as the view
  reaches, and line caches far off screen are dropped: a 3,600-block thread
  draws like a short one and stays ~15 MB.
- Threads load their transcript on first view; relaunch reads metadata only.
- Saves are incremental (changed blocks only, WAL, `synchronous=NORMAL`).
- Agent processes that sit idle (default 10 min, `KILN_IDLE_MIN`, `0` = never)
  are stopped when their session can resume — claude, codex, and ACP agents
  that advertise resume/load. The next message wakes them with full context.
  This is where the memory is: each signed-in agent CLI is 200–550 MB with its
  MCP servers; kiln itself is ~5 MB.

## Performance

`python3 bench/run.py <label>` drives the release binary in tmux against a
fake ACP agent (`bench/fakeagent.py`) and writes `bench/results-<label>.md`
(full table: [`bench/results-now.md`](../bench/results-now.md)); `--real` adds
one turn each on claude, codex and agy. Apple M6, 120×40:

| | |
|---|---|
| cold start → first frame | 3.8 ms |
| relaunch, 40 threads / 7.5k blocks → first frame | 4.5 ms |
| key → frame p50 / p99, idle | 0.19 / 0.55 ms |
| key → frame p50 / p99, 3 agents streaming 300 tok/s | 0.23 / 4.5 ms |
| render per frame p50 / p99, under that load | 0.26 / 4.7 ms |
| kiln CPU, under that load | 9.6 % |
| ingest, flat-out stream | 500k chunks/s (2.5 MB/s) |
| first token → on screen (kiln's part) | ~13 ms (one frame of coalescing) |
| enter → prompt on the agent's stdin | 0.06 ms |
| long thread (3,600 blocks), scroll render p50 | 1.3 ms |
| idle CPU, 40 threads loaded / 8 idle agents | 0 % / 0 % |
| RSS: empty / 40 threads / 3 agents streaming | 9.3 / 22 / 23 MB |
| binary | 9.8 MB |

How it stays there:

- **Draw only on change.** Frames are coalesced (cap 120 fps) and nothing ticks at rest.
- **The sky is cached.** It re-renders only when the camera moves. Drift steps four times a second, panning snaps to whole lines (a line moves the near layer ~0.2 px), and a pixel keeps its old colour unless it moved by more than a grain step, so a drifting sky sends only what visibly changed to the terminal.
- **Noise only where clouds can be.** Clear sky skips the cloud noise entirely.
- **Lazy everything.** Threads load on open, layout is bottom-up, saves are incremental, idle agents are reaped.

Note on the harness: tmux 3.8 holds a pane's output for ~270 ms when `send-keys`
arrives during heavy output (a plain Python writer shows the same), so typing
latency is measured on the typed keys, not on the keystrokes that set rooms up.
`push_us` marks split the terminal write from kiln's own render time.


Onboarding can be checked without provider accounts with
`python3 bench/onboarding.py`, which covers connection
reuse, native login handoff, and cancellation. It uses isolated data and fake
providers. Set `KILN_QA_PREVIEW_DIR` to export terminal captures.

## The landscape

Each chat gets a stable backdrop: snowy peaks, a beach, jungle, a city skyline, dunes, or the open sea. The welcome screen previews the next room's landscape. Nearby scenery pans faster than distant scenery as you scroll; the reading column stays subdued so text remains crisp.

- **Live sky:** local day and night, clouds, fog, rain, snow, and thunderstorms are shared across chats. Location is estimated from your public IP; use `/scene weather <city>` (or set `KILN_WEATHER_LOC` to a city or coordinates) if the estimate is wrong. Weather refreshes about every ten minutes, even while idle. If the service is unavailable, Kiln uses the last known conditions or the scene's default sky.
- **Scene controls:** `/scene off` hides the backdrop, `/scene on` shows it, `/scene beach` pins one landscape with live weather, and `/scene mix` restores variety. Sky presets like `/scene aurora` remain manual overrides. Use `KILN_SCENE=off` or `KILN_SCENE=<name>` at launch.
