# Changelog

## 0.1.4

- Ctrl-enter, and the steer button, deliver what you typed into the turn that is already running. This works for Claude, Codex, and every ACP agent (agy, opencode, and the rest). Enter still queues. Alt-enter and shift-enter still insert a newline.
- Claude takes the steer as a user message in the same turn. Codex uses `turn/steer`. An ACP agent takes another `session/prompt`; if it says a prompt is already running, kiln holds the text and sends it when that prompt returns.
- While a room is busy, the composer says the agent is working, enter queues, and ctrl-enter steers.
- The room learns from work it already did, with no extra model call after the turn. A shell command that fails and later passes in the same turn is kept, and the next turn is told that procedure. A command is kept only after it has failed and then passed.
- Two later failures of that command retire it. A later fail-then-pass brings it back. A `/goal` check that passes is kept the same way. A failing check only scores a procedure that already exists.
- Side-chat commands count for the parent room. Helpers, delegated rooms, and bili do not. The next prompt shows at most eight live procedures. Entering or leaving that prompt prints `harness vN` and restarts an idle agent. A score-only save stays quiet.
- The placeholder instruction "Complete the supplied task accurately." is cleared when the first procedure is saved.
- `/compare`, the composer Compare button, and the palette item Compare draft are gone. `/evolve` is still history and rollback. `/evolve now <task>` and `kiln run --evolve` still run the one-shot six-stage rewrite.
- Switching landscapes dissolves from the sky actually on screen. A second switch starts from that sky, so a change mid-fade does not jump. True colour paints the computed colour, so a dark sky stays even. A 256-colour terminal still dithers so its few levels do not band.
- `/video` plays at 30 frames a second, on a clock, and updates the picture in place.
- A Homebrew upgrade refreshes the taps first (`brew update --quiet`), then upgrades with auto-update off for that step. It counts as installed when the linked `bin/kiln` reports the release. Restart launches that link, so the new binary is the one that comes back.
- Spend for Antigravity reads `file://` links in the transcript. A comment or a bare `//` is not a path. A missing working directory is left unknown. A subagent transcript can inherit its parent worktree. The usage index rebuilds (version 3) so those projects are counted again.
- Permission lines that only repeat a tool call fold into that tool's row. A refusal still shows. `/auto` stays quiet: an auto-allowed tool does not print its own notice. Kiln's own tools use short names (Read, Bash, and the rest) in place of the raw MCP name.
- The wide layout has workspace tabs: Chat, Git Graph, Changes, and Files. Room actions live in that strip.
- Git Graph draws branch lines, filters branches, and keeps each room's parked graph. A refresh keeps the filtered row. Right-click a branch to rename it, push it, archive it, select or unselect it, or copy its name. Commit subjects and descriptions wrap.
- The composer tray lists running processes and edited files. The reading column is wider. The `/` menu is full width. Each turn's footer reads what it did, how long it took, and how many tokens it used.
- The Changes tab wraps long lines. An image in the transcript opens in a preview when you click it.
- Each room, including a split pane, has its own landscape. `/scene weather <city>` follows that place and refreshes about every ten minutes. New landscapes: beach, jungle, and city, with peaks, dunes, and sea.
- `/account agy` reloads the Antigravity account. An ACP agent waits for `session/resume` before it sends a prompt that was queued.
- A folder menu opens next to the sidebar button you clicked.
- `/research` opens a room that can only read the public web. It does not get kiln's tools, and it does not learn procedures or run a comparison.
- Chat renders Markdown tables.
- The README logo animates, in light and dark.
- Cityscape buildings and windows stay aligned as the view moves.
