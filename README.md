<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/kiln-dark.png">
    <img src="assets/kiln-light.png" alt="kiln" width="300">
  </picture>
</p>

<h1 align="center">kiln</h1>

<p align="center">
  <b>Every coding agent you're signed in to, in one terminal.</b><br>
  Claude Code · Codex · Antigravity · OpenCode · any ACP agent
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-c2410f" alt="MIT"></a>
  <img src="https://img.shields.io/badge/rust-2024-b06a4c" alt="Rust 2024">
</p>

<p align="center">
  <img src="assets/screenshot.png" alt="A kiln room reading a paper in the side panel" width="860">
</p>

## Why kiln

- **Your logins, not ours.** kiln drives each agent's own CLI and reuses its sign-in and plan. No API keys, no proxy.
- **Rooms, side by side.** One conversation per room. Fork it, open a side chat on another agent, or hand off work (*"have codex review this on gpt-5.5"*).
- **A side panel that does things.** Live diffs, todos and reminders, usage across every agent, and **docs and papers**: PDFs, epub, docx, pptx, xlsx and Markdown, figures and logos included, read right beside the chat. Drop any file on the window to attach it.
- **Agents get kiln's tools.** Todos, reminders, hand-offs and document reading (`doc_read`) arrive over a built-in MCP server. Just ask. No slash commands needed.
- **Loops, goals, standing jobs.** `/goal all tests pass check: cargo test` keeps going until it's true.
- **Smooth and alive.** Pixel-art skies, a kiln that lights when you arrive, and a renderer that only redraws when something changes. Sub-millisecond keypresses, even with agents streaming.

## Install

```sh
brew install ratnam1510/tap/kiln      # Homebrew (macOS, Linux)
npm i -g kiln-ade                     # npm: installs the `kiln` command
curl -fsSL https://github.com/ratnam1510/kiln/releases/latest/download/kiln-installer.sh | sh
```

Then `cd your-project && kiln`. Prebuilt for macOS (Apple Silicon, Intel) and Linux (x64, arm64). From source: `cargo install --git https://github.com/ratnam1510/kiln`.

Needs at least one agent CLI (`claude`, `codex`, `agy`, `opencode`, …). kiln detects your existing logins on launch.

## Fast

| | |
|---|---|
| cold start → first frame | **3.8 ms** |
| keypress → frame, idle · 3 agents streaming | **0.19 ms** · **0.23 ms** p50 |
| kiln CPU with 3 agents streaming 300 tok/s | **9.6 %** |
| CPU at rest, 40 rooms loaded | **0 %** |
| memory, empty · 40 rooms | **9 MB** · **22 MB** |

Apple M6, measured by [`bench/run.py`](bench/run.py) against a fake agent ([full results](bench/results-now.md)).

## Keys

| | |
|---|---|
| `enter` · `alt-enter` | send · newline |
| `⌘N` · `⌘W` · `⌘1–9` | new room · archive · jump |
| `⌘\` · `⌘B` · `⌘D` | side panel · sidebar · changes |
| `ctrl-k` · `ctrl-p` | command palette · models |
| `ctrl-c` | stop the agent (idle: quit) |

Everything is clickable too. Right-click a room to fork, archive or delete it.

## More

The [guide](docs/GUIDE.md) covers every feature: providers, lanes and diffs, full access, Python mode, orchestrator mode, standing agents, loops, compare, commands, and how the renderer stays smooth.

<sub>[MIT](LICENSE). PDFs are read with [PDFium](https://pdfium.googlesource.com/pdfium/) (BSD/Apache, fetched once on first use) and page-layout code adapted from [leaf](https://github.com/DeepanshuMishraa/leaf) (MIT, © Deepanshu Mishra).</sub>
