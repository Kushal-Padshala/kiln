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
- Permission lines that only repeat a tool call fold into that tool's row. An auto-allowed tool stays on the tool row; a handoff still gets its own line. A refusal still shows. Kiln's own tools use short names (Read, Bash, and the rest) in place of the raw MCP name.
