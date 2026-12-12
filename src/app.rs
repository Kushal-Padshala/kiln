//! App state: threads ("rooms" around the courtyard), the composer, and how
//! input and agent events change them. Rendering lives in `ui.rs`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::Line;
use tokio::sync::mpsc::UnboundedSender;

use crate::event::{AgentEvent, ApprovalReq, Choice, Cmd, ModelInfo, Msg, ThreadId};
use crate::menu::{self, Act, Data as MenuData, Folders, Item, Kind as MenuKind, Menu};
use crate::git;
use crate::provider::{self, Kind, Spec};
use crate::store::{Folder, Store};
use crate::theme::Pal;

pub const BUCKET_MS: u64 = 500;
const TRAIL_LEN: usize = 16;
pub const STEP_MS: u64 = 125;
/// Seconds the composer takes to glide from the centre down to its place.
pub const GLIDE_S: f32 = 0.62;
/// Seconds of the restart animation.
pub const REKINDLE_S: f32 = 1.9;
/// How fast a landscape blend settles. Same curve as the transcript glide:
/// exponential, then a snap, so the 60 fps clock stops once the sky is still.
const SCENE_TAU: f32 = 0.12;
const WEATHER_REFRESH: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
struct SceneFade {
    from_scenery: bool,
    from_pin: Option<u8>,
    from_look: crate::scene::Look,
    /// 0 is the sky on screen when the blend started, 1 is the live look.
    mix: f32,
}

/// The landscape for this frame. Two skies dissolve in `from` → `look`; a reveal
/// (scenery on or off) has no `from` and uses `strength` against the ground.
#[derive(Clone, Copy)]
pub struct ScenePaint {
    pub look: crate::scene::Look,
    pub strength: f32,
    pub from: Option<crate::scene::Look>,
    pub mix: f32,
}

/// What a click on part of the screen does.
#[derive(Clone, Debug)]
pub enum Hit {
    /// A document in the Docs list, by index.
    Doc(usize),
    FileEntry(PathBuf),
    FileRefresh,
    FileClosePreview,
    FileCopyContents(PathBuf),
    FileOptions(PathBuf),
    FilePdfPage(isize),
    FilePdfZoom(i8),
    FilePdfInstall,
    FileVideoToggle,
    FileVideoLoop,
    FileVideoSeek { x: u16, w: u16, duration: f64 },
    ChatLink { room: usize, block: usize, line: usize, width: u16, col: u16 },
    ChatFile { room: usize, text: String },
    FileSideOpen(PathBuf),
    FileSideOpenFull(PathBuf),
    FileSideToggleRaw,
    FileSideToggleWrap,
    FileSideToggleFull,
    FileSideClose,
    FileSideEdit,
    FileSideSave,
    FileSideCancelEdit,
    FileSideAddRow,
    FileSideDelRow,
    FileSideExternal,
    FileSideCsvCell { row: usize, col: usize },
    FileSideTextClick { row: usize, offset: usize, col: u16 },
    FileSideFocus,
    FileAct(usize),
    RefreshChanges,
    DiffFile(usize),
    DiffClosePreview,
    DiffIndex { tid: ThreadId, mode: DiffMode, path: String },
    /// The reader's scroll track: (top, height, max scroll).
    DocBar { y: u16, h: u16, max: usize },
    /// The reader's title: open the file in its own app.
    DocExternal,
    ConnectPage(usize),
    Connect(usize),
    ConnectCard(usize),
    ConnectBack,
    ConnectRefresh,
    ConnectLogin,
    ConnectStart,
    ConnectDocs,
    /// A row under "Your tools": connect GitHub, Linear or Slack.
    Link(&'static str),
    /// An item of the room menu, by index into ROOM_ACTIONS.
    RoomAct(usize),
    /// Toggle the rooms sidebar.
    Sidebar,
    RunSheet,
    /// The side panel's + (its Open list) and × (close it).
    DockNew,
    DockClose,
    /// One of the open tabs in the side panel, by index into `dock_tabs`.
    DockTab(usize),
    WorkspaceTab(WorkspaceTab),
    GraphSelect(usize),
    GraphRef(crate::git::GraphRef),
    GraphToggleDetail,
    GraphToggleBranches,
    GraphBranchesMenu,
    GraphBranchFilterAll,
    GraphBranchFilterCurrent,
    GraphBranchFilterToggle(String),
    GraphBranchAct(usize),
    GraphBranchModalOpt(usize),
    GraphBranchModalConfirm,
    GraphBranchModalCancel,
    GraphBranchModalCard,
    GraphRefresh,
    GraphSearch,
    GraphFile(usize),
    GraphJumpHash(String),
    GraphCopyHash,
    /// Fold or unfold a tool run or a thought in a room.
    Fold { room: usize, block: usize },
    ResizePane { x: u16, width: u16 },
    CancelCompare,
    /// Act as if this key was pressed.
    Key(KeyEvent),
    /// Put this text in the composer (a command that needs an argument).
    Type(String),
    /// Run a slash command, without the slash.
    Run(String),
    /// Focus this room.
    Focus(usize),
    ChatFocus(usize),
    /// Copy the `nth` code block of block `block` in room `room`.
    /// A code line in a reply: its index among the rendered lines, at this width.
    Code { room: usize, block: usize, line: usize, width: u16 },
    /// A room's composer; the click focuses it and places the cursor. Origin of its text.
    Composer { room: Option<usize>, x: u16, y: u16 },
    /// Answer room's pending approval with this key (works without focusing it first).
    Answer(usize, char),
    /// Ease room's transcript back to the newest line.
    Bottom(usize),
    /// A transcript's scrollbar track: rows `y..y+h`, `max` lines of scroll. Click or drag.
    Bar { room: usize, y: u16, h: u16, max: usize },
    /// Tick or untick a todo.
    TodoToggle(i64),
    /// Delete a todo.
    TodoDel(i64),
    /// The todo view's own text box.
    TodoBox,
    /// Load this todo into the text box.
    TodoEdit(i64),
    /// Load the selected todo into the text box.
    TodoEditSel,
    /// Select a file or hunk target in View::Diff.
    DiffSel(usize),
    /// Switch View::Diff to a specific diff mode.
    DiffMode(DiffMode),
    /// Cycle View::Diff between diff modes.
    DiffCycleMode,
    /// Toggle keyboard diff-navigation mode in View::Diff.
    DiffNav,
    /// Stage the selected file or hunk in View::Diff.
    DiffStage,
    /// Unstage the selected file in View::Diff.
    DiffUnstage,
    /// Discard the selected file or hunk in View::Diff (confirms once first).
    DiffDiscard,
    /// Cancel a pending discard confirmation in View::Diff.
    DiffCancel,
    /// Quote the selected file or hunk into the composer and return to View::Chat.
    DiffQuote,
    /// Stop room's turn (the header's ■ stop).
    Stop(usize),
    /// Usage view time range.
    Range(usize),
    /// Remove the composer's nth attachment.
    Unattach(usize),
    PreviewImage(String),
    CloseImagePopup,
    CloseVideo,
    PopupVideoToggle,
    PopupVideoLoop,
    PopupVideoSeek { x: u16, w: u16, duration: f64 },
    /// Take room's last queued message back into the composer.
    Unqueue(usize),
    /// The sidebar's + New: open or close the agent buttons.
    NewMenu,
    Folders(Folders),
    FolderToggle(i64),
    SidebarScroll(isize),
    /// Send room's composer (the rule's send button). While the room is busy this queues.
    Send(usize),
    /// Deliver the composer into the running turn. Enter still queues.
    Steer(usize),
    /// Stop a background command: room, its key.
    StopProc(usize, String),
    /// Stop a running subagent lane: parent room, lane key.
    StopLane(usize, String),
    /// Answer a card: "yes", "no", "later", "reply" (type the answer), "open" (its room).
    Card(i64, &'static str),
    /// Worktree manager: select row.
    WorktreeSel(usize),
    /// Worktree manager: focus row's room.
    WorktreeFocus(usize),
    /// Worktree manager: merge row's branch into main (`confirmed` = merge confirmed).
    WorktreeMerge(usize, bool),
    /// Worktree manager: remove/prune row (`confirmed` = force confirmed).
    WorktreeRemove(usize, bool),
    /// Worktree manager: cancel pending merge or force-remove confirmation.
    WorktreeCancelConfirm,
    /// Worktree manager: prune all clean, merged orphaned worktrees.
    WorktreePruneOrphaned,
    /// Worktree manager: refresh list.
    WorktreeRefresh,
    /// Check / apply an in-app kiln update.
    Update,
}


pub struct ThreadMeta {
    pub id: ThreadId,
    pub title: String,
    pub kind: Kind,
    pub model: Option<String>,
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub session: Option<String>,
    pub bili: bool,
    /// Reasoning effort chosen in the picker (`None`: the model's default).
    pub effort: Option<String>,
    /// API-equivalent dollars and tokens this room has used.
    pub spend: f64,
    pub tokens: u64,
    /// Part of `spend` paid to agents this room used before its last provider switch.
    pub prior: f64,
    /// Lanes hang off a room: a side chat (`lane: None`) or a subagent the
    /// agent spawned (`lane: Some(key)`, read-only, never has a process).
    pub parent: Option<ThreadId>,
    pub lane: Option<String>,
    /// Subagent outcome: `None` while running.
    pub done: Option<bool>,
    /// The person stopped this subagent (saved as done = 2).
    pub stopped: bool,
    /// Ask the agent to hand big tasks to subagents.
    pub delegate: bool,
    /// Full access: kiln allows this room's permission requests itself (lanes and helpers follow the room).
    pub auto: bool,
    /// Orchestrator: the agent only plans and delegates; workers do every tool call.
    pub orchestrate: bool,
    /// One-tool mode: the agent works through a persistent Python kernel kiln keeps for the room.
    pub python: bool,
    /// Use the CLI's own built-in tools and prompt instead of kiln's (kiln is the harness by default).
    pub native: bool,
    /// A public-web-only research room. The provider never gets normal kiln tools.
    pub research: bool,
    /// A loop or goal keeping this room going.
    pub drive: Option<crate::drive::Drive>,
    /// A standing job: the room wakes on a schedule and brings cards.
    pub standing: Option<crate::standing::Standing>,
    /// Started by another agent's hand-off (shows as a helper after relaunch).
    pub helper: bool,
    pub folder: Option<i64>,
    /// Opt-in octopus mode: a board of goals, triggers, workers and notes the next turn sees.
    pub octopus: crate::octopus::State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Ok,
    Failed,
}

#[derive(Clone, Debug)]
pub enum Block {
    User(String),
    /// A local image sent with the next user message.
    Image(String),
    Assistant(String),
    Thinking(String),
    Tool { id: String, title: String, detail: String, state: ToolState, output: String },
    Notice(String),
    Error(String),
}

/// Activity over time, one bucket per BUCKET_MS. Drawn as a light trail.
pub struct Trail {
    buckets: VecDeque<f32>,
    last: u64,
}

impl Trail {
    fn new() -> Trail {
        Trail { buckets: VecDeque::from(vec![0.0; TRAIL_LEN]), last: 0 }
    }
    fn advance(&mut self, bucket: u64) {
        let steps = bucket.saturating_sub(self.last).min(TRAIL_LEN as u64);
        for _ in 0..steps {
            self.buckets.pop_front();
            self.buckets.push_back(0.0);
        }
        self.last = self.last.max(bucket);
    }
    pub fn add(&mut self, bucket: u64, amount: f32) {
        self.advance(bucket);
        if let Some(b) = self.buckets.back_mut() {
            *b += amount;
        }
    }
    /// Energy `age` buckets ago, as seen at `bucket`.
    pub fn at(&self, bucket: u64, age: usize) -> f32 {
        let shift = bucket.saturating_sub(self.last) as usize;
        let idx = age.checked_sub(shift);
        match idx {
            Some(i) if i < TRAIL_LEN => self.buckets[TRAIL_LEN - 1 - i],
            _ => 0.0,
        }
    }
    pub fn lit(&self, bucket: u64, window: usize) -> bool {
        (0..window).any(|a| self.at(bucket, a) > 0.0)
    }
}

pub struct Thread {
    /// Finished tool runs and thinking fold to one line; these blocks are unfolded.
    pub open: std::collections::HashSet<usize>,
    /// ctrl-t: every fold in the room open.
    pub open_all: bool,
    /// How each block was last folded, so a change re-renders just that block.
    fold_sig: Vec<u64>,
    /// Fresh room: the composer sits centred until the first message.
    pub hero: bool,
    /// When the composer started gliding down from the centre.
    pub glide_at: Option<Instant>,
    generation: u64,
    handoff: Option<String>,
    pub meta: ThreadMeta,
    pub blocks: Vec<Block>,
    pub turns: usize,
    /// Blocks are read from the store the first time the thread is shown.
    pub loaded: bool,
    /// Lowest block index changed since the last save (`usize::MAX`: clean).
    dirty_from: usize,
    vers: Vec<u64>,
    /// Rendered lines per block, kept only near what was last on screen.
    cache: Vec<Option<(u64, u16, Vec<Line<'static>>)>>,
    /// Rendered height per block (version, width, rows); survives cache eviction.
    heights: Vec<(u64, u16, u32)>,
    cached: usize,
    /// Incremental render of the reply still streaming: (block, width, bytes rendered,
    /// lines from those bytes, scan position, inside a fence, last safe cut).
    stream: Option<StreamCache>,
    pub tx: Option<UnboundedSender<Cmd>>,
    pub busy: bool,
    pub starting: bool,
    pub approvals: VecDeque<ApprovalReq>,
    pub unread: bool,
    pub failed: bool,
    pub trail: Trail,
    pub quota: Option<String>,
    pub usage: Option<String>,
    /// Last turn's speed: "first word 1.2s · ~48 tok/s".
    pub pace: Option<String>,
    /// The agent can pick this session up again after its process is stopped.
    resumable: bool,
    /// The process was started with full access (codex takes its sandbox at start).
    full_proc: bool,
    /// Orchestrator mode the running process was started with.
    orch_proc: bool,
    py_proc: bool,
    /// Octopus mode, and the board generation, the running process was started with.
    oct_proc: bool,
    oct_gen_proc: u64,
    /// Bumped when the board changes, so the next message restarts onto the saved board.
    octopus_gen: u64,
    /// kiln tools the person allowed for the rest of this room's life (y/a/n "a").
    allow_tools: std::collections::HashSet<String>,
    /// Process stopped after sitting idle; the next message wakes it with resume.
    pub asleep: bool,
    sent_at: Option<Instant>,
    first_at: Option<Instant>,
    out_bytes: usize,
    turn_tokens: u64,
    turn_from: usize,
    /// Target scroll (lines up from the bottom) and the eased position drawn.
    pub scroll: usize,
    pub shown: f32,
    /// Block index to scroll to on the next transcript render (from search).
    pub jump_block: Option<usize>,
    /// Last block count, its bottom height and width: lets the view hold still
    /// while scrolled up and the reply keeps growing.
    pub tail: (usize, usize, u16),
    /// Lines that arrived below the view while scrolled up.
    pub newer: usize,
    pub queue: Vec<(String, Vec<String>)>,
    /// Models the agent offered, for `/model`.
    pub models: Vec<crate::event::ModelInfo>,
    /// Context window fill (used, size) when the agent reports it.
    pub ctx: Option<(u64, u64)>,
    /// Last time any token or tool event arrived.
    pub heard: Instant,
    pub since: Instant,
    pub updated: u64,
    /// The user named this room; automatic titles leave it alone.
    pub renamed: bool,
    /// An interrupt was sent; the error that ends this turn is expected.
    interrupting: bool,
    /// A subagent lane the person stopped (shown as stopped, not failed).
    pub stopped: bool,
    /// The tree at the start of the current turn: the baseline its diff is taken from.
    pub base: Option<String>,
    /// This turn's changes so far: files, lines added, lines removed.
    pub live: Option<(usize, usize, usize)>,
    /// Files changed in this room, per file: path, lines added, lines removed.
    pub files: Vec<(String, usize, usize)>,
    /// Edits kiln saw land, room-wide: the tool's path text, who made it, and how
    /// (0 the room itself, 1 a subagent, 2 a side chat or helper). Only what kiln saw.
    pub touched: Vec<(String, Kind, u8)>,
    /// The rail asked git for this room's files once.
    pub rail_seen: bool,
    diffing: bool,
    diff_again: bool,
    /// A file the first message should point at (an ACP fork's earlier conversation).
    pub pending_note: Option<String>,
    /// Started by another agent through agent_start: the request number.
    pub delegated: Option<u64>,
    /// A scheduled standing run began at this block (dropped if it finds nothing).
    pub run_from: Option<usize>,
    /// What was typed here while another pane had the keyboard.
    pub draft: String,
    pub draft_cur: usize,
    pub draft_attach: Vec<String>,
    /// File tab and dock membership while this chat is in the background.
    parked_file: Option<(Box<SideFile>, bool)>,
    /// The agent's own checklist, latest version.
    pub plan: Vec<(String, u8)>,
    /// Commands the agent left running: (key to stop it, command, since).
    pub procs: Vec<(String, String, Instant)>,
    /// Last line each background command printed, and where its output file lives.
    pub proc_tail: HashMap<String, (Option<PathBuf>, String)>,
    /// Monotonic counter bumped whenever blocks change, used to invalidate search cache.
    search_rev: u64,
}

#[derive(Clone, Copy)]
struct StreamCache {
    block: usize,
    width: u16,
    upto: usize,
    prefix_lines: usize,
    scanned: usize,
    in_fence: bool,
    safe: usize,
}

/// Where a streaming reply can be cut so the part before renders on its own:
/// after a blank line, outside a code fence, before an unindented line.
/// Scans only complete lines past `c.scanned`.
fn advance_cut(text: &str, c: &mut StreamCache) {
    let bytes = text.as_bytes();
    while let Some(nl) = text[c.scanned..].find('\n') {
        let start = c.scanned;
        let end = start + nl;
        let line = &text[start..end];
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            c.in_fence = !c.in_fence;
        }
        let next = end + 1;
        if !c.in_fence && line.trim().is_empty() && start > 0 && next < bytes.len() && !matches!(bytes[next], b' ' | b'\t' | b'\n') {
            c.safe = next;
        }
        c.scanned = next;
    }
}

impl Thread {
    pub(crate) fn new(meta: ThreadMeta, blocks: Vec<Block>, loaded: bool) -> Thread {
        let n = blocks.len();
        Thread {
            hero: false, glide_at: None,
            open: Default::default(), open_all: false, fold_sig: Vec::new(),
            generation: 0, handoff: None, parked_file: None,
            meta,
            turns: blocks.iter().filter(|b| matches!(b, Block::User(_))).count(),
            blocks,
            loaded,
            dirty_from: usize::MAX,
            vers: vec![0; n],
            cache: vec![None; n],
            heights: vec![(u64::MAX, 0, 0); n],
            cached: 0,
            stream: None,
            tx: None,
            busy: false,
            starting: false,
            approvals: VecDeque::new(),
            unread: false,
            failed: false,
            trail: Trail::new(),
            quota: None,
            usage: None,
            pace: None,
            resumable: false,
            full_proc: false,
            orch_proc: false,
            py_proc: false,
            oct_proc: false,
            oct_gen_proc: 0,
            octopus_gen: 0,
            allow_tools: Default::default(),
            asleep: false,
            sent_at: None,
            first_at: None,
            out_bytes: 0,
            turn_tokens: 0,
            turn_from: 0,
            scroll: 0,
            shown: 0.0,
            jump_block: None,
            tail: (0, 0, 0),
            newer: 0,
            queue: Vec::new(),
            models: Vec::new(),
            ctx: None,
            heard: Instant::now(),
            since: Instant::now(),
            updated: unix_now(),
            renamed: false,
            interrupting: false,
            stopped: false,
            proc_tail: HashMap::new(),
            base: None,
            live: None,
            files: Vec::new(),
            touched: Vec::new(),
            rail_seen: false,
            diffing: false,
            diff_again: false,
            pending_note: None,
            delegated: None,
            run_from: None,
            draft: String::new(),
            draft_cur: 0,
            draft_attach: Vec::new(),
            plan: Vec::new(),
            procs: Vec::new(),
            search_rev: 0,
        }
    }

    /// Install blocks read from the store.
    pub fn set_blocks(&mut self, blocks: Vec<Block>) {
        let n = blocks.len();
        self.turns = blocks.iter().filter(|b| matches!(b, Block::User(_))).count();
        self.blocks = blocks;
        self.vers = vec![0; n];
        self.cache = vec![None; n];
        self.heights = vec![(u64::MAX, 0, 0); n];
        self.cached = 0;
        self.loaded = true;
        self.search_rev = self.search_rev.wrapping_add(1);
    }

    fn push(&mut self, b: Block) {
        // The streamed reply is complete: render it once in full.
        if let Some(c) = self.stream.take() {
            if c.block < self.vers.len() {
                self.vers[c.block] += 1;
            }
        }
        self.dirty_from = self.dirty_from.min(self.blocks.len());
        self.turns += usize::from(matches!(b, Block::User(_)));
        self.blocks.push(b);
        self.vers.push(0);
        self.cache.push(None);
        self.heights.push((u64::MAX, 0, 0));
        self.search_rev = self.search_rev.wrapping_add(1);
    }

    /// Drop blocks from `n` on (a standing run that found nothing).
    fn truncate(&mut self, n: usize) {
        if n >= self.blocks.len() {
            return;
        }
        self.stream = None;
        self.turns -= self.blocks[n..].iter().filter(|b| matches!(b, Block::User(_))).count();
        self.blocks.truncate(n);
        self.vers.truncate(n);
        self.cache.truncate(n);
        self.heights.truncate(n);
        self.dirty_from = self.dirty_from.min(n);
        self.search_rev = self.search_rev.wrapping_add(1);
    }

    /// Block `i` now folds as `sig`: re-render it if that changed (not a content change: nothing to save).
    pub fn refold(&mut self, i: usize, sig: u64) {
        if self.fold_sig.len() < self.blocks.len() {
            self.fold_sig.resize(self.blocks.len(), 0);
        }
        if i < self.fold_sig.len() && self.fold_sig[i] != sig {
            self.fold_sig[i] = sig;
            self.vers[i] += 1;
        }
    }

    fn touch(&mut self, i: usize) {
        self.vers[i] += 1;
        self.dirty_from = self.dirty_from.min(i);
        self.search_rev = self.search_rev.wrapping_add(1);
    }

    fn append_text(&mut self, t: &str) {
        if let Some(Block::Assistant(s)) = self.blocks.last_mut() {
            s.push_str(t);
            let i = self.blocks.len() - 1;
            self.touch(i);
        } else {
            self.push(Block::Assistant(t.to_string()));
        }
    }

    /// Separate a new assistant message from the one before it in the same block.
    fn break_text(&mut self) {
        if let Some(Block::Assistant(s)) = self.blocks.last_mut() {
            if !s.trim_end().is_empty() && !s.ends_with("\n\n") {
                let trimmed = s.trim_end_matches([' ', '\n']).len();
                s.truncate(trimmed);
                s.push_str("\n\n");
                let i = self.blocks.len() - 1;
                self.touch(i);
            }
        }
    }

    fn append_thinking(&mut self, t: &str) {
        if let Some(Block::Thinking(s)) = self.blocks.last_mut() {
            s.push_str(t);
            let i = self.blocks.len() - 1;
            self.touch(i);
        } else {
            self.push(Block::Thinking(t.to_string()));
        }
    }

    /// Rendered rows of block `i` at `width` (renders once, then remembered).
    pub fn height(&mut self, i: usize, width: u16, streaming: bool, render: impl FnOnce(&Block) -> Vec<Line<'static>>, md: impl Fn(&str) -> Vec<Line<'static>>) -> usize {
        let (v, w, h) = self.heights[i];
        if v == self.vers[i] && w == width {
            return h as usize;
        }
        self.lines(i, width, streaming, render, md).len()
    }

    /// Whole-thread height for the scrollbar without rendering anything:
    /// exact where measured at this width, scaled from another width, else a guess.
    pub fn rough_total(&self, width: u16) -> usize {
        self.heights
            .iter()
            .zip(&self.vers)
            .map(|(&(v, w, h), &cv)| match (w, h) {
                _ if w == width && v == cv => h as usize,
                (0, _) | (_, 0) => 3,
                _ => (h as usize * w as usize / width.max(1) as usize).max(1),
            })
            .sum()
    }

    /// Cached rendered lines for block `i` at `width`. A reply still streaming
    /// re-renders only its tail past the last safe cut, so long replies stay linear.
    pub fn lines(&mut self, i: usize, width: u16, streaming: bool, render: impl FnOnce(&Block) -> Vec<Line<'static>>, md: impl Fn(&str) -> Vec<Line<'static>>) -> &[Line<'static>] {
        let v = self.vers[i];
        let fresh = matches!(&self.cache[i], Some((cv, cw, _)) if *cv == v && *cw == width);
        if !fresh {
            if self.cache[i].is_none() {
                self.cached += 1;
            }
            let lines = match (&self.blocks[i], streaming) {
                (Block::Assistant(text), true) => {
                    let mut c = match self.stream {
                        Some(c) if c.block == i && c.width == width => c,
                        _ => StreamCache { block: i, width, upto: 0, prefix_lines: 0, scanned: 0, in_fence: false, safe: 0 },
                    };
                    let mut out = match self.cache[i].take() {
                        Some((_, cw, l)) if cw == width && c.upto > 0 => l,
                        _ => {
                            c.upto = 0;
                            c.prefix_lines = 0;
                            Vec::new()
                        }
                    };
                    out.truncate(c.prefix_lines);
                    advance_cut(text, &mut c);
                    if c.safe > c.upto {
                        let more = md(&text[c.upto..c.safe]);
                        if !out.is_empty() && !more.is_empty() {
                            out.push(Line::default());
                        }
                        out.extend(more);
                        c.upto = c.safe;
                        c.prefix_lines = out.len();
                    }
                    let tail = md(&text[c.upto..]);
                    if !out.is_empty() && !tail.is_empty() {
                        out.push(Line::default());
                    }
                    out.extend(tail);
                    self.stream = Some(c);
                    out
                }
                (b, _) => {
                    if self.stream.is_some_and(|c| c.block == i) {
                        self.stream = None;
                    }
                    render(b)
                }
            };
            self.heights[i] = (v, width, lines.len() as u32);
            self.cache[i] = Some((v, width, lines));
        }
        &self.cache[i].as_ref().unwrap().2
    }

    /// Forget rendered lines for blocks outside `keep` once many are cached;
    /// heights stay, so scrolling math never re-renders them.
    pub fn evict(&mut self, keep: std::ops::Range<usize>) {
        if self.cached <= 256 {
            return;
        }
        for k in 0..self.cache.len() {
            if !keep.contains(&k) && self.cache[k].take().is_some() {
                self.cached -= 1;
            }
        }
    }

    /// Drop every cached render (palette switch).
    pub fn invalidate(&mut self) {
        for v in self.vers.iter_mut() {
            *v += 1;
        }
        self.stream = None;
    }

    pub fn needs_you(&self) -> bool {
        !self.approvals.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeOwner {
    Active { id: ThreadId, title: String, agent: String, busy: bool },
    Archived { id: ThreadId, title: String, agent: String },
    Orphaned,
}

#[derive(Clone, Debug)]
pub struct WorktreeItem {
    pub wt: git::Worktree,
    pub owner: WorktreeOwner,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffMode {
    Turn,
    Unstaged,
    Staged,
    All,
}

impl DiffMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Turn => "this turn",
            Self::Unstaged => "unstaged",
            Self::Staged => "staged",
            Self::All => "all uncommitted",
        }
    }

    pub fn cycle(self, has_turn: bool) -> Self {
        match self {
            Self::Turn => Self::Unstaged,
            Self::Unstaged => Self::Staged,
            Self::Staged => Self::All,
            Self::All => if has_turn { Self::Turn } else { Self::Unstaged },
        }
    }
}

pub enum View {
    Chat,
    Files,
    /// Changes in a room, live. `mode`: turn / unstaged / staged / all uncommitted.
    Diff {
        tid: ThreadId,
        text: String,
        scroll: usize,
        cache: Option<(u16, Vec<(usize, Line<'static>)>)>,
        mode: DiffMode,
        sel: usize,
        preview: bool,
        confirm: bool,
        nav: bool,
    },
    /// Spend from every agent's own logs. `range`: 0 today, 1 week, 2 month, 3 all.
    Usage { rows: Option<(Vec<crate::usage::Row>, i64)>, range: usize, all: bool, scroll: usize },
    /// Todos and reminders. `all`: every project, else this one. `sel`: selected row.
    Todo { all: bool, sel: usize, scroll: usize },
    /// The project's documents (`sel`, `scroll`: the list); an open one reads in `App::docs`.
    Docs { sel: usize, scroll: usize },
    /// Worktree manager: inspect, merge, and prune leftover room worktrees.
    Worktrees {
        repo: Option<PathBuf>,
        items: Option<Vec<WorktreeItem>>,
        sel: usize,
        scroll: usize,
        main_dirty: bool,
        confirm_merge: Option<PathBuf>,
        confirm_remove: Option<PathBuf>,
        busy: bool,
        error: Option<String>,
    },
    GitGraph(Box<GitGraphState>),
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphFocus {
    Commits,
    Files,
    Diff,
}

pub struct GitGraphState {
    pub repo: Option<PathBuf>,
    pub all_branches: bool,
    pub hidden_branches: std::collections::BTreeSet<String>,
    pub available_refs: Vec<crate::git::GraphRef>,
    pub commits: Vec<crate::git::GraphCommit>,
    pub rows: Vec<crate::git::GraphRow>,
    pub sel: usize,
    pub list_scroll: usize,
    pub query: String,
    pub searching: bool,
    pub detail_open: bool,
    pub detail: Option<crate::git::CommitDetail>,
    pub detail_loading: Option<String>,
    pub file_sel: usize,
    pub file_scroll: usize,
    pub diff_scroll: usize,
    pub diff_cache: Option<(u16, String, usize, Vec<Line<'static>>)>,
    pub focus: GraphFocus,
    pub graph_area: Option<Rect>,
    pub files_area: Option<Rect>,
    pub diff_area: Option<Rect>,
    pub snap_sel: bool,
    pub busy: bool,
    pub error: Option<String>,
}

impl GitGraphState {
    pub fn new(repo: Option<PathBuf>) -> Self {
        let has_repo = repo.is_some();
        Self {
            repo,
            all_branches: true,
            hidden_branches: std::collections::BTreeSet::new(),
            available_refs: Vec::new(),
            commits: Vec::new(),
            rows: Vec::new(),
            sel: 0,
            list_scroll: 0,
            query: String::new(),
            searching: false,
            detail_open: true,
            detail: None,
            detail_loading: None,
            file_sel: 0,
            file_scroll: 0,
            diff_scroll: 0,
            diff_cache: None,
            focus: GraphFocus::Commits,
            graph_area: None,
            files_area: None,
            diff_area: None,
            snap_sel: true,
            busy: has_repo,
            error: (!has_repo).then(|| "Not in a git repository".to_string()),
        }
    }

    pub fn filtered_commits(&self) -> Vec<usize> {
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.commits.len()).collect();
        }
        self.commits
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.subject.to_ascii_lowercase().contains(&q)
                    || c.author.to_ascii_lowercase().contains(&q)
                    || c.email.to_ascii_lowercase().contains(&q)
                    || c.short.to_ascii_lowercase().contains(&q)
                    || c.hash.to_ascii_lowercase().contains(&q)
                    || c.refs.iter().any(|r| r.name.to_ascii_lowercase().contains(&q))
            })
            .map(|(i, _)| i)
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceTab {
    Chat,
    GitGraph,
    Changes,
    Files,
    File,
}

impl WorkspaceTab {
    pub const ALL: [Self; 4] = [Self::Chat, Self::GitGraph, Self::Changes, Self::Files];
}

/// One tab in the right-hand pane. Several can stay open; the live one is what's on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockTab {
    Lane(ThreadId),
    Todo,
    Docs,
    File,
    Usage,
    Worktrees,
}

/// A right-click menu on a room row.
pub struct RoomMenu {
    pub room: ThreadId,
    pub x: u16,
    pub y: u16,
    pub sel: usize,
    /// Delete asks twice: the second press removes it for good.
    pub confirm: bool,
}

pub struct FileMenu {
    room: Option<ThreadId>,
    pub path: PathBuf,
    pub line: Option<usize>,
    pub paste_dir: Option<PathBuf>,
    pub x: u16,
    pub y: u16,
    pub sel: usize,
}

pub fn file_menu_actions(is_dir: bool, can_paste: bool) -> &'static [(&'static str, char, &'static str)] {
    const REVEAL_LABEL: &str = if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(target_os = "windows") {
        "Reveal in Explorer"
    } else {
        "Show in folder"
    };
    const FILE_ACTS: [(&str, char, &str); 8] = [
        (REVEAL_LABEL, 'r', "reveal"),
        ("Open in side panel", 's', "side"),
        ("Open full screen", 'f', "full"),
        ("Open externally", 'o', "open"),
        ("Copy file", 'c', "file"),
        ("Copy contents", 'y', "contents"),
        ("Copy path", 'p', "copy"),
        ("Paste into folder", 'v', "paste"),
    ];
    const DIR_ACTS: [(&str, char, &str); 4] = [
        (REVEAL_LABEL, 'r', "reveal"),
        ("Open folder", 'o', "open"),
        ("Copy path", 'p', "copy"),
        ("Paste into folder", 'v', "paste"),
    ];
    let acts: &[_] = if is_dir { &DIR_ACTS } else { &FILE_ACTS };
    &acts[..acts.len() - usize::from(!can_paste)]
}

pub fn reveal_command(path: &Path) -> (&'static str, Vec<std::ffi::OsString>) {
    if cfg!(target_os = "macos") {
        ("open", vec!["-R".into(), path.as_os_str().to_owned()])
    } else if cfg!(target_os = "windows") {
        ("explorer", vec![format!("/select,{}", path.display()).into()])
    } else {
        let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
        ("xdg-open", vec![dir.as_os_str().to_owned()])
    }
}

/// What the room menu offers: label, key, action.
pub const ROOM_ACTIONS: [(&str, char, &str); 7] = [
    ("Open beside", 'b', "beside"),
    ("Rename", 'r', "rename"),
    ("Fork into a new chat", 'f', "fork"),
    ("Copy last reply", 'c', "copy"),
    ("Move to folder…", 'm', "folder"),
    ("Archive", 'a', "archive"),
    ("Delete", 'd', "delete"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchAction {
    Rename,
    Push,
    Archive,
    ToggleFilter,
    CopyName,
}

#[derive(Clone, Debug)]
pub enum BranchMenuMode {
    Menu,
    Rename {
        input: String,
        cursor: usize,
    },
    Push {
        remotes: Vec<String>,
        remote_idx: usize,
        force: bool,
        sel: usize,
    },
    Archive {
        input: String,
        cursor: usize,
        format_idx: usize,
        sel: usize,
    },
}

pub struct BranchMenu {
    pub repo: PathBuf,
    pub target: crate::git::GraphRef,
    pub x: u16,
    pub y: u16,
    pub sel: usize,
    pub mode: BranchMenuMode,
}

pub struct ImagePopup {
    pub name: String,
    pub area: Option<Rect>,
    pub res: Result<crate::explorer::Picture, String>,
}

pub struct BranchesDropdown {
    pub x: u16,
    pub y: u16,
    pub sel: usize,
    pub scroll: usize,
    pub snap: bool,
    pub area: Option<Rect>,
}

pub fn branch_menu_actions(target: &crate::git::GraphRef) -> &'static [BranchAction] {
    use crate::git::RefKind;
    match target.kind {
        RefKind::Head if target.name == "HEAD" => &[BranchAction::Archive, BranchAction::CopyName],
        RefKind::Head | RefKind::Branch => &[
            BranchAction::Rename,
            BranchAction::Push,
            BranchAction::Archive,
            BranchAction::ToggleFilter,
            BranchAction::CopyName,
        ],
        RefKind::Remote | RefKind::Tag => &[
            BranchAction::Archive,
            BranchAction::ToggleFilter,
            BranchAction::CopyName,
        ],
    }
}

/// Every item the side panel's Open list offers: icon, label, key, what it opens.
pub const DOCK_ITEMS: [(&str, &str, char); 11] = [
    ("▤", "Files", 'f'),
    ("Δ", "Changes", 'c'),
    ("⎇", "Git Graph", 'g'),
    ("◇", "Side chat", 's'),
    ("⑂", "Fork chat", 'k'),
    ("▤", "Another room", 'r'),
    ("☐", "Todos", 't'),
    ("$", "Usage", 'u'),
    ("≡", "Details", 'i'),
    ("↧", "Import a session", 'h'),
    ("▤", "Docs & papers", 'd'),
];

/// The Docs panel: the project's documents and the one being read.
#[derive(Default)]
pub struct Docs {
    pub root: PathBuf,
    pub entries: Option<Vec<crate::doc::Entry>>,
    pub open: Option<OpenDoc>,
    pub serial: u64,
    live: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// A document being dragged out of the Docs list.
pub struct DocDrag {
    pub path: PathBuf,
    pub from: (u16, u16),
    pub at: (u16, u16),
    /// Moved far enough to be a drag, not a click.
    pub moved: bool,
}

pub struct OpenDoc {
    pub path: PathBuf,
    pub rel: String,
    pub title: String,
    /// Pages in the document, once it opens.
    pub total: Option<usize>,
    /// Markdown of the pages read so far, in order.
    pub pages: Vec<String>,
    pub err: Option<String>,
    /// Top line shown.
    pub scroll: usize,
    /// Page (0-based) to jump to once it has loaded.
    pub at_page: Option<usize>,
    /// Laid-out lines for (width, pages laid out): the lines and where each page starts.
    pub cache: Option<(u16, usize, Vec<Line<'static>>, Vec<usize>)>,
    /// Pictures the pages show, by figure id or image source.
    pub figs: std::collections::HashMap<String, crate::pic::Pic>,
    /// A PDF, and PDFium isn't installed: the panel asks before fetching it.
    pub needs_engine: bool,
    pub installing: bool,
}

impl Drop for OpenDoc {
    /// Closing a document lets the terminal free the pictures it was holding.
    fn drop(&mut self) {
        crate::pic::forget(self.figs.values().map(|p| p.id));
    }
}

pub struct SideFile {
    from_files: bool,
    owner: Option<ThreadId>,
    pub path: PathBuf,
    pub rel: String,
    pub preview: Option<Result<crate::explorer::Preview, String>>,
    pub layout: Option<crate::explorer::PreviewLayout>,
    pub scroll: usize,
    pub shown_scroll: f32,
    pub pan_x: usize,
    pub shown_pan_x: f32,
    pub pdf_zoom: f32,
    pub pdf_max_pan: (usize, usize),
    pub area: Option<Rect>,
    pub caret: Option<(u16, u16)>,
    pub target_line: Option<usize>,
    pub csv: Option<CsvView>,
    pub csv_wrap: bool,
    pub raw_mode: bool,
    pub full: bool,
    pub edit: Option<TextEdit>,
    pub dirty: bool,
    pub discard_armed: bool,
    pub focus: bool,
    pub serial: u64,
}

impl SideFile {
    pub fn video_playing(&self) -> bool {
        matches!(&self.preview, Some(Ok(crate::explorer::Preview::Video(play))) if play.is_active())
    }

    pub fn video_mut(&mut self) -> Option<&mut crate::video::Play> {
        match &mut self.preview {
            Some(Ok(crate::explorer::Preview::Video(play))) => Some(play),
            _ => None,
        }
    }

    pub fn is_editing(&self) -> bool {
        self.edit.is_some() || self.csv.as_ref().is_some_and(|c| c.editing.is_some())
    }

    pub fn preview_is_pdf(&self) -> bool {
        matches!(&self.preview, Some(Ok(crate::explorer::Preview::Pdf { .. } | crate::explorer::Preview::PdfDoc(_))))
    }
}

pub struct CsvView {
    pub sheet: crate::csv::Sheet,
    pub sel_row: usize,
    pub sel_col: usize,
    pub col_offset: usize,
    pub col_widths: Vec<usize>,
    pub editing: Option<CellEdit>,
    pub confirm_del: Option<usize>,
}

pub struct CellEdit {
    pub row: usize,
    pub col: usize,
    pub text: String,
    pub cursor: usize,
}

pub struct TextEdit {
    pub lines: Vec<String>,
    pub row: usize,
    pub col: usize,
    pub scroll: usize,
    pub crlf: bool,
    pub trailing_nl: bool,
}

pub struct Comparison {
    pub stage: usize,
    serial: u64,
    worker: tokio::task::AbortHandle,
    project: String,
    revision: i64,
    task: String,
    source: &'static str,
}

struct EvolveProposal {
    room: ThreadId,
    project: String,
    expected_rev: i64,
    bundle: crate::store::HarnessBundle,
    lesson: String,
}

#[derive(Default)]
struct SearchCache {
    query: String,
    epoch: u64,
    in_memory: Vec<crate::store::SearchHit>,
    db_hits: Vec<crate::store::SearchHit>,
    merged: Vec<crate::store::SearchHit>,
    in_flight_id: u64,
    #[cfg(test)]
    in_memory_scans: usize,
    #[cfg(test)]
    db_queries: usize,
}

pub enum LoginRequest {
    Provider(String),
    AgyAccount,
}

pub struct App {
    pub comparisons: HashMap<ThreadId, Comparison>,
    comparison_serial: u64,
    pub evolve_mode: crate::harness::Mode,
    pub evolve_k: usize,
    evolve_jobs: HashMap<ThreadId, (u64, tokio::task::AbortHandle)>,
    evolve_proposals: HashMap<i64, EvolveProposal>,
    idle_after: Option<Duration>,
    pub pal: Pal,
    pub threads: Vec<Thread>,
    pub focus: usize,
    pub input: String,
    pub cursor: usize,
    pub out: UnboundedSender<Msg>,
    /// Room socket for `kiln mcp` (agent_start / agent_wait), bound on first use.
    sock: Option<PathBuf>,
    sock_checked: Instant,
    delegs: HashMap<u64, Deleg>,
    next_deleg: u64,
    /// Each room's Python kernel (python mode), kept while the agent sleeps.
    kernels: HashMap<ThreadId, crate::kernel::Kernel>,
    /// Python cells waiting for the person's yes.
    py_wait: HashMap<u64, (ThreadId, String, crate::kernel::Reply)>,
    next_py: u64,
    /// kiln's own tool calls waiting on the person: (room, tool, args, reply).
    tool_wait: HashMap<u64, (ThreadId, String, serde_json::Value, crate::kernel::Reply)>,
    /// Running `kiln` bash tool calls: key -> (room, root_id, cancellable handle).
    bash_procs: HashMap<String, (ThreadId, ThreadId, std::sync::Arc<crate::tools::BashCancel>)>,
    /// Active bash tool call key -> bound (room, block index, tool_id) so concurrent calls stay separated.
    bash_routes: HashMap<String, (ThreadId, usize, String)>,
    next_proc: u64,
    /// (room, agent) pairs the user said may always help without asking. Not saved.
    trusted: std::collections::HashSet<(ThreadId, String)>,
    store: Option<Store>,
    /// Questions agents put to the person, still open or awaiting delivery.
    pub cards: Vec<crate::standing::Card>,
    /// The composer is answering this card in the person's own words.
    pub replying: Option<i64>,
    /// GitHub / Linear / Slack / MCP, as last checked (None until the first check lands).
    pub linked: Option<crate::integrations::Linked>,
    /// A hidden field is open for this service's key ("linear" or "slack"). What's
    /// typed goes to `secret_buf`, never the composer, history, drafts or an agent.
    pub secret_for: Option<&'static str>,
    pub secret_buf: String,
    /// The kiln entrance started here (launch, on the welcome screen). None:
    /// motion is off, or it was skipped, and the welcome shows settled.
    pub entrance_at: Option<Instant>,
    pub rekindle_at: Option<Instant>,
    /// The rooms sidebar, hidden with ⌘B / ctrl-b.
    pub side_hidden: bool,
    pub sheet_hidden: bool,
    /// Right-click menu on a room.
    pub room_menu: Option<RoomMenu>,
    pub file_menu: Option<FileMenu>,
    pub branch_menu: Option<BranchMenu>,
    pub branches_dropdown: Option<BranchesDropdown>,
    pub image_popup: Option<ImagePopup>,
    pub pdf_drag: Option<(u16, u16, usize, usize)>,
    /// The Open list in the side panel has the keyboard (letters pick, ↑↓ enter).
    pub dock_keys: bool,
    pub dock_sel: usize,
    /// The side panel shows the room's details instead of the Open list.
    pub dock_details: bool,
    /// Rooms in the order the sidebar shows them (for ⌘1–9).
    pub side_order: Vec<usize>,
    pub side_list: Option<Rect>,
    pub side_first: usize,
    pub side_max: usize,
    pub side_scroll: Option<usize>,
    /// Tabs left open in the right-hand pane, and which one was last chosen.
    pub dock_tabs: Vec<DockTab>,
    pub dock_at: usize,
    /// The todo view's own box, separate from the room composer.
    pub todo_input: String,
    pub todo_cur: usize,
    pub todo_edit: Option<i64>,
    pub todo_box: bool,
    /// Caret for the todo box, set while drawing.
    pub todo_caret: Option<(u16, u16)>,
    /// Drag-to-copy: the two ends of the selection, whether the pointer moved, and the last frame's text.
    pub sel_anchor: Option<(u16, u16)>,
    pub sel_at: Option<(u16, u16)>,
    pub sel_bounds: Option<Rect>,
    pub sel_regions: Vec<Rect>,
    pub sel_moved: bool,
    pub pending_click: Option<(Hit, u16, u16)>,
    pub screen: Vec<String>,
    pub folders: Vec<Folder>,
    /// Archived rooms, read when the Archived list opens.
    pub archived: Vec<(u64, String, String, u64)>,
    /// Last key, click or scroll: the welcome's fire breathes for a while after it.
    pub last_input: Instant,
    /// Where the welcome screen keeps the kiln emblem (set while drawing it).
    pub emblem: Option<Rect>,
    /// Rects the welcome wants frosted over the sky, set while drawing.
    pub glass: Vec<Rect>,
    pub hero_card: Option<Rect>,
    /// KILN_MOTION=off: no entrance, no ambient motion.
    pub motion_ok: bool,
    pub cwd: PathBuf,
    start: Instant,
    pub dirty: bool,
    pub quit: bool,
    quit_armed: Option<Instant>,
    pub view: View,
    /// One parked Changes view per room.
    parked_diff: Vec<View>,
    /// One parked Git Graph per repository.
    parked_graph: Vec<Box<GitGraphState>>,
    pub deferred: bool,
    pub flash: Option<(String, Instant)>,
    /// Todos and reminders for every project (small; reloaded after agents touch them).
    pub todos: Vec<crate::todo::Todo>,
    pub docs: Docs,
    pub explorer: crate::explorer::Explorer,
    file_transfers: Option<UnboundedSender<crate::file_transfer::Request>>,
    pub side_file: Option<SideFile>,
    side_file_serial: u64,
    todo_db: Option<rusqlite::Connection>,
    /// Folder → project (git root), so frames never walk the disk twice.
    proj: HashMap<PathBuf, String>,
    /// Reminders that rang and haven't been looked at.
    pub ringing: Vec<i64>,
    /// Desktop notifications for the main loop to write to the terminal.
    pub notify: Vec<String>,
    /// Goal checks in flight, so stop or pause can kill them.
    checks: std::collections::HashMap<ThreadId, (u64, tokio::task::AbortHandle)>,
    check_serial: u64,
    next_id: ThreadId,
    agents: HashMap<String, Vec<String>>,
    history: Vec<String>,
    hist: Option<usize>,
    last_step: u64,
    pub body_h: u16,
    pub installed: Vec<(String, bool)>,
    pub welcome: bool,
    /// The run sheet is on screen with a running-process clock: tick once a second.
    pub sheet_clock: bool,
    /// The changes rail shows everything uncommitted rather than this turn.
    pub rail_all: bool,
    /// The diff view should scroll to this file once its text is in.
    pub diff_jump: Option<String>,
    pub diff_list: Option<(Rect, usize)>,
    pub diff_list_top: Option<usize>,
    diff_write: std::sync::Arc<tokio::sync::Mutex<()>>,
    pub connection: Option<usize>,
    pub connection_cursor: usize,
    pub connection_action: usize,
    pub auth: HashMap<String, crate::connect::Status>,
    pub login_request: Option<LoginRequest>,
    pending_connection: Option<String>,
    auth_serial: u64,
    pub welcome_at: Instant,
    /// Files waiting to go with the next message.
    pub attach: Vec<String>,
    attachment_room: Option<Option<ThreadId>>,
    clipboard_images: Vec<tempfile::TempDir>,
    /// The side panel's thread (a lane, or another room), shown right of `left`.
    /// Sides stay put; focus only decides which composer is live.
    pub split: Option<ThreadId>,
    /// The room on the left while a side panel is open.
    pub left: Option<ThreadId>,
    /// The side panel shows the Open launcher instead of a thread.
    pub launcher: bool,
    /// The sidebar shows a button per agent to start a room with.
    pub new_open: bool,
    /// Screen areas from the last frame, for the mouse: transcript panes and rooms.
    pub panes: Vec<(Rect, usize)>,
    pub rooms: Vec<(Rect, usize)>,
    /// Model picker or command palette, when open.
    pub menu: Option<Menu>,
    /// Native sessions found by /import.
    pub imports: Vec<crate::import::Found>,
    /// Slash-command popup state (shown while the composer starts with `/`).
    pub slash: Menu,
    slash_off: bool,
    /// Discovered user and project slash prompts.
    pub prompts: Vec<crate::prompts::Prompt>,
    /// Menu rows from the last frame, for the mouse.
    pub menu_rows: Vec<(Rect, usize)>,
    /// Everything else clickable in the last frame. Later entries sit on top.
    pub hits: Vec<(Rect, Hit)>,
    pub pointer: Option<(u16, u16)>,
    /// The backdrop landscape: on unless turned off with `/scene` or KILN_SCENE=off.
    pub scenery: bool,
    /// A landscape the user pinned with `/scene <name>`; None = one per room.
    pub scene_pin: Option<u8>,
    pub weather: Option<crate::weather::LiveWeather>,
    pub weather_loc: Option<String>,
    weather_at: Option<Instant>,
    weather_in_flight: bool,
    weather_announce: bool,
    pub look: crate::scene::Look,
    look_at: Instant,
    scene_fade: Option<SceneFade>,
    /// A video playing over the room. Esc stops it.
    pub video: Option<crate::video::Play>,
    pub video_area: Option<Rect>,
    video_cache: std::cell::RefCell<Option<(PathBuf, Instant, Vec<(String, u64)>)>>,
    pub split_percent: u16,
    resizing: Option<(u16, u16)>,
    /// A scrollbar being dragged: (room, track top, track height, max scroll).
    drag: Option<(usize, u16, u16, usize)>,
    /// A document picked up from the Docs list (dropped on the composer, it attaches).
    pub doc_drag: Option<DocDrag>,
    /// The reader's scroll thumb being dragged: (track top, height, max scroll).
    doc_bar: Option<(u16, u16, usize)>,
    /// Last glide step, so easing runs on real time, not tick count.
    glide_at: Option<Instant>,
    /// Last model list each agent reported, kept on disk so the picker opens instantly.
    discovering: std::collections::HashSet<String>,
    pub hover_since: Instant,
    pub catalog: HashMap<String, Vec<ModelInfo>>,
    /// Last plan-usage windows per agent, kept on disk so the rings show at launch.
    pub limits: HashMap<String, Vec<crate::event::Window>>,
    /// Starred models, as "agent/model".
    stars: Vec<String>,
    /// Cached transcript search results keyed by `(query, epoch)`.
    search_cache: SearchCache,
    /// Bumped when persisted search state (saves, archive/restore, deletes) changes.
    search_store_epoch: u64,
    /// Newer release found in the background at launch.
    pub update_available: Option<crate::update::ReleaseInfo>,
    /// Live or preview update stage for the kiln forging overlay.
    pub update_stage: Option<crate::update::Stage>,
    pub update_at: Option<Instant>,
    pub update_preview: bool,
    pub update_dismissed: bool,
    pub update_restart: bool,
}

impl App {
    pub fn new(pal: Pal, cwd: PathBuf, out: UnboundedSender<Msg>, store: Option<Store>) -> App {
        let mut threads = Vec::new();
        let folders = store.as_ref().map_or_else(|| Ok(Vec::new()), Store::folders);
        if let Some(s) = &store {
            if let Ok(saved) = s.load() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                for (mut m, updated) in saved {
                    if m.lane.is_some() && m.done.is_none() {
                        m.done = Some(false); // was running when kiln last quit
                    }
                    let stopped = m.stopped;
                    let mut t = Thread::new(m, Vec::new(), false);
                    t.stopped = stopped;
                    t.updated = updated;
                    // Room clocks continue from when the thread last changed, not from launch.
                    let ago = Duration::from_secs(now.saturating_sub(updated));
                    t.since = Instant::now().checked_sub(ago).unwrap_or(t.since);
                    threads.push(t);
                }
            }
        }
        let next_id = threads.iter().map(|t| t.meta.id).max().unwrap_or(0).max(store.as_ref().map_or(0, |s| s.max_id())) + 1;
        let focus = threads.iter().rposition(|t| t.meta.parent.is_none()).unwrap_or(0);
        let no_rooms = !threads.iter().any(|t| t.meta.parent.is_none());
        let mut installed: Vec<(String, bool)> =
            Kind::all().iter().map(|k| (k.name().to_string(), provider::which(k.name()))).collect();
        installed.extend(provider::installed_presets().into_iter().map(|n| (n.to_string(), true)));
        let agents = load_agents();
        let mut custom: Vec<_> = agents.iter()
            .filter(|(name, _)| !installed.iter().any(|(n, _)| n == *name))
            .map(|(name, cmd)| (name.clone(), cmd.first().is_some_and(|bin| provider::which(bin))))
            .collect();
        custom.sort_by(|a, b| a.0.cmp(&b.0));
        installed.extend(custom);
        let idle_after = match std::env::var("KILN_IDLE_MIN").ok().and_then(|v| v.parse::<f64>().ok()) {
            Some(m) if m <= 0.0 => None,
            Some(m) => Some(Duration::from_secs_f64(m * 60.0)),
            None => Some(Duration::from_secs(600)),
        };
        let mut app = App {
            comparisons: HashMap::new(), comparison_serial: 0,
            evolve_mode: crate::harness::Mode::Sequential,
            evolve_k: 1,
            evolve_jobs: HashMap::new(),
            evolve_proposals: HashMap::new(),
            idle_after,
            pal,
            threads,
            focus,
            input: String::new(),
            cursor: 0,
            out,
            sock: None,
            sock_checked: Instant::now(),
            delegs: HashMap::new(),
            next_deleg: 1,
            kernels: HashMap::new(),
            py_wait: HashMap::new(),
            next_py: 1,
            tool_wait: HashMap::new(),
            bash_procs: HashMap::new(),
            bash_routes: HashMap::new(),
            next_proc: 0,
            trusted: Default::default(),
            store,
            cwd,
            start: Instant::now(),
            dirty: true,
            quit: false,
            quit_armed: None,
            view: View::Chat,
            parked_diff: Vec::new(),
            parked_graph: Vec::new(),
            deferred: false,
            flash: folders.as_ref().err().map(|e| (format!("couldn't load folders: {e}"), Instant::now())),
            next_id,
            agents,
            history: Vec::new(),
            hist: None,
            last_step: 0,
            body_h: 20,
            installed,
            welcome: no_rooms, sheet_clock: false, rail_all: false, diff_jump: None, diff_list: None, diff_list_top: None, diff_write: Default::default(), connection: None, connection_cursor: 0, connection_action: 0,
            auth: HashMap::new(), login_request: None, pending_connection: None, auth_serial: 0, welcome_at: Instant::now(),
            attach: Vec::new(),
            attachment_room: None,
            clipboard_images: Vec::new(),
            split: None,
            left: None,
            launcher: false,
            panes: Vec::new(),
            rooms: Vec::new(),
            menu: None,
            imports: Vec::new(),
            slash: Menu::new(MenuKind::Slash),
            slash_off: false,
            prompts: Vec::new(),
            menu_rows: Vec::new(),
            new_open: false,
            hits: Vec::new(),
            pointer: None,
            scene_pin: std::env::var("KILN_SCENE").ok().and_then(|v| crate::scene::by_name(&v)),
            scenery: std::env::var("KILN_SCENE").map_or(true, |v| v != "off" && v != "0"),
            weather: None,
            weather_loc: std::env::var("KILN_WEATHER_LOC").ok().filter(|s| !s.trim().is_empty()),
            weather_at: None,
            weather_in_flight: false,
            weather_announce: false,
            look: crate::scene::Look::default(),
            look_at: Instant::now(),
            scene_fade: None,
            video: None,
            split_percent: 50, resizing: None,
            drag: None,
            doc_drag: None,
            doc_bar: None,
            glide_at: None,
            discovering: Default::default(),
            hover_since: Instant::now(),
            catalog: read_json("models.json").unwrap_or_default(),
            limits: read_json("limits.json").unwrap_or_default(),
            stars: read_json("favorites.json").unwrap_or_default(),
            todos: Vec::new(),
            docs: Docs::default(),
            explorer: Default::default(),
            file_transfers: None,
            side_file: None,
            side_file_serial: 0,
            todo_db: crate::todo::open(&crate::store::data_dir()).ok(),
            proj: HashMap::new(),
            ringing: Vec::new(),
            notify: Vec::new(),
            checks: std::collections::HashMap::new(),
            check_serial: 0,
            cards: Vec::new(),
            replying: None,
            linked: None,
            secret_for: None,
            secret_buf: String::new(),
            entrance_at: None,
            rekindle_at: None,
            side_hidden: false,
            sheet_hidden: true,
            room_menu: None,
            file_menu: None,
            branch_menu: None,
            branches_dropdown: None,
            image_popup: None,
            pdf_drag: None,
            video_area: None,
            video_cache: std::cell::RefCell::new(None),
            dock_keys: false,
            dock_sel: 0,
            dock_details: false,
            side_order: Vec::new(),
            side_list: None,
            side_first: 0,
            side_max: 0,
            side_scroll: None,
            dock_tabs: Vec::new(),
            dock_at: 0,
            todo_input: String::new(),
            todo_cur: 0,
            todo_edit: None,
            todo_box: false,
            todo_caret: None,
            sel_anchor: None,
            sel_at: None,
            sel_bounds: None,
            sel_regions: Vec::new(),
            sel_moved: false,
            pending_click: None,
            screen: Vec::new(),
            folders: folders.unwrap_or_default(),
            archived: Vec::new(),
            last_input: Instant::now(),
            emblem: None,
            glass: Vec::new(),
            hero_card: None,
            motion_ok: std::env::var("KILN_MOTION").map_or(true, |v| v != "off" && v != "0"),
            search_cache: SearchCache::default(),
            search_store_epoch: 0,
            update_available: None,
            update_stage: None,
            update_at: None,
            update_preview: false,
            update_dismissed: false,
            update_restart: false,
        };
        if app.motion_ok && app.welcome {
            app.entrance_at = Some(Instant::now());
        } else if app.motion_ok {
            app.rekindle_at = Some(Instant::now());
        }
        app.cards = app.store.as_ref().and_then(|s| s.cards().ok()).unwrap_or_default();
        app.refresh_connections();
        app.refresh_linked();
        app.check_updates_background(false);
        app.refresh_weather(false);
        app.ensure_loaded(app.focus);
        app.refresh_prompts();
        app.reload_todos();
        // Reminders that came due while kiln was closed: say so once, keep them lit.
        let now = crate::todo::now();
        let missed: Vec<i64> = app.todos.iter().filter(|t| !t.done && !t.fired && t.due.is_some_and(|d| d <= now)).map(|t| t.id).collect();
        if !missed.is_empty() {
            if let Some(db) = &app.todo_db {
                let _ = crate::todo::mark_fired(db, &missed);
            }
            app.say(format!("⏰ {} reminder{} came due while kiln was closed · /todo", missed.len(), if missed.len() == 1 { "" } else { "s" }));
            app.ringing = missed;
            app.reload_todos();
        }
        app
    }

    pub fn refresh_connections(&mut self) {
        self.auth_serial += 1;
        let serial = self.auth_serial;
        for (name, installed) in &mut self.installed {
            let custom = self.agents.get(name).and_then(|c| c.first()).cloned();
            if let Some(cmd) = &custom {
                *installed = provider::which(cmd);
            } else if let Some((_, bin, _)) = provider::PRESETS.iter().find(|(n,_,_)| n == name) {
                *installed = provider::which(bin);
            } else { *installed = provider::which(name); }
            self.auth.insert(name.clone(), crate::connect::Status::Checking);
            let (name, ready, out) = (name.clone(), *installed, self.out.clone());
            tokio::spawn(async move {
                let status = crate::connect::probe_bin(&name, custom.as_deref(), ready).await;
                let _ = out.send(Msg::Connection(serial, name, status));
            });
        }
        self.dirty = true;
    }

    /// Re-check GitHub / Linear / Slack / MCP in the background.
    pub fn refresh_linked(&self) {
        let (out, cwd) = (self.out.clone(), self.cwd.clone());
        tokio::task::spawn_blocking(move || {
            let _ = out.send(Msg::Linked(crate::integrations::linked(&cwd)));
        });
    }

    /// Start connecting a service the way it connects: GitHub through gh's own
    /// browser sign-in, Linear and Slack through a hidden key field.
    pub fn start_link(&mut self, service: &str) -> Result<String, String> {
        let l = self.linked.clone().unwrap_or_default();
        match service {
            "github" => {
                if !l.github.is_empty() {
                    return Ok(format!("GitHub is already connected as {}", l.github.join(", ")));
                }
                if !crate::provider::which("gh") {
                    return Err("GitHub connects through the GitHub CLI, which isn't installed: brew install gh".into());
                }
                self.login_request = Some(LoginRequest::Provider("github".into()));
                Ok("GitHub sign-in opened in the terminal; the person finishes it in their browser".into())
            }
            "linear" | "slack" => {
                let svc: &'static str = if service == "linear" { "linear" } else { "slack" };
                self.secret_for = Some(svc);
                self.secret_buf.clear();
                self.dirty = true;
                let (what, _) = crate::integrations::key_prompt(svc);
                Ok(format!("kiln opened a hidden field for the person's {what}; you never see the key"))
            }
            other => Err(format!("kiln connects github, linear, slack and MCP servers, not {other:?}")),
        }
    }

    /// The hidden key field owns the keyboard while it's open.
    fn secret_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => {
                self.secret_for = None;
                self.secret_buf.clear();
                self.say("Not connected · nothing was saved");
            }
            KeyCode::Char('c') if ctrl => {
                self.secret_for = None;
                self.secret_buf.clear();
            }
            KeyCode::Char('u') if ctrl => self.secret_buf.clear(),
            KeyCode::Backspace => { self.secret_buf.pop(); }
            KeyCode::Enter => {
                let key = std::mem::take(&mut self.secret_buf);
                let key = key.trim();
                if let (Some(svc), false) = (self.secret_for.take(), key.is_empty()) {
                    self.connect_cmd(&[svc, key]);
                } else {
                    self.say("Not connected · nothing was saved");
                }
            }
            KeyCode::Char(c) if !ctrl && !c.is_whitespace() => self.secret_buf.push(c),
            _ => {}
        }
        self.dirty = true;
    }

    pub fn connection_status(&self, name: &str) -> crate::connect::Status {
        self.auth.get(name).cloned().unwrap_or(crate::connect::Status::Checking)
    }

    /// Resolve the binary and args for a provider login, honoring custom agent binaries in `agents.json`.
    pub fn login_cmd(&self, name: &str) -> Option<(String, &'static [&'static str])> {
        resolve_login_cmd(&self.agents, name)
    }

    fn agy_account_busy(&self) -> bool {
        self.threads.iter().any(|t| {
            t.meta.kind == Kind::Agy
                && (t.busy || t.starting || !t.approvals.is_empty() || !t.queue.is_empty() || !t.procs.is_empty())
        })
    }

    fn account_cmd(&mut self, args: &[&str]) {
        match args {
            [] | ["agy"] => {
                if !provider::which("agy") {
                    return self.say("Antigravity CLI (agy) is not on PATH");
                }
                if self.agy_account_busy() {
                    return self.say("Finish or stop running Antigravity work before switching accounts");
                }
                self.login_request = Some(LoginRequest::AgyAccount);
            }
            ["agy", "reload"] => self.reload_agy_account(),
            _ => self.say("use /account agy to switch accounts, or /account agy reload after signing in elsewhere"),
        }
    }

    pub fn reload_agy_account(&mut self) {
        if self.agy_account_busy() {
            return self.say("Antigravity is still working · run /account agy reload once it is idle");
        }
        for t in &mut self.threads {
            if t.meta.kind == Kind::Agy && t.tx.take().is_some() {
                t.generation += 1; // Ignore events from the process using the old login.
                t.asleep = t.resumable;
            }
        }
        self.say("Antigravity connection reloaded · send your next message in the same room");
    }

    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    pub fn bucket(&self) -> u64 {
        self.now_ms() / BUCKET_MS
    }
    pub fn step(&self) -> u64 {
        self.now_ms() / STEP_MS
    }

    pub fn focused(&self) -> Option<&Thread> {
        self.threads.get(self.focus)
    }

    fn idx(&self, id: ThreadId) -> Option<usize> {
        self.threads.iter().position(|t| t.meta.id == id)
    }


    /// Anything changing on screen with time? Only then does the main loop tick.
    /// Move the backdrop's camera: it pans with the transcript and drifts only
    /// while an agent works, so a still screen stays still.
    pub fn tick_look(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.look_at).as_secs_f32().min(0.25);
        self.look_at = now;
        let working = self.threads.iter().any(|t| t.busy);
        let live_scene = self.scenery && self.motion_ok && (working || self.last_input.elapsed() < Duration::from_secs(45));
        self.look.weather = self.weather.as_ref()
            .filter(|_| self.weather_sync())
            .map(|w| w.to_scene_weather(unix_now()));
        if live_scene {
            let wind_step = self.look.weather.map_or(1.0, |w| {
                let dir = if w.wind_vx < -0.05 { -1.0 } else { 1.0 };
                dir * (0.4 + w.wind_kmh / 18.0).clamp(0.35, 2.6)
            });
            self.look.drift += dt * wind_step * if working { 1.0 } else { 0.35 };
            self.look.twinkle += dt;
        }
        let target = if self.focused().is_some_and(|t| t.busy) { 1.0 } else { 0.0 };
        // Warmth eases in on the frames that are drawn anyway.
        self.look.warm += (target - self.look.warm) * (1.0 - (-dt / 0.6).exp());
        if !working && (self.look.warm - target).abs() < 0.02 {
            self.look.warm = target;
        }
        self.look = self.look_for(self.look, self.scene_pin, (!self.welcome).then_some(self.focus));
        if let Some(mut f) = self.scene_fade {
            let k = 1.0 - (-dt / SCENE_TAU).exp();
            f.mix += (1.0 - f.mix) * k;
            self.scene_fade = (1.0 - f.mix >= 0.02).then_some(f);
        }
    }

    fn look_for(&self, mut look: crate::scene::Look, pin: Option<u8>, room: Option<usize>) -> crate::scene::Look {
        let thread = room.and_then(|i| self.threads.get(i));
        // The welcome previews the landscape that the next room will get.
        let (variant, seed) = crate::scene::for_room(thread.map_or(self.next_id, |t| t.meta.id));
        look.variant = pin.unwrap_or(variant);
        look.seed = seed;
        look.pan = thread.map_or(0.0, |t| t.shown);
        look
    }

    /// The pin on screen. A second change during a blend starts here, so it does not
    /// jump to a sky the fade had not reached yet.
    fn shown_pin(&self) -> Option<u8> {
        match self.scene_fade {
            Some(f) if f.mix < 0.5 => f.from_pin,
            _ => self.scene_pin,
        }
    }

    fn shown_scene(&self) -> (bool, crate::scene::Look) {
        let room = (!self.welcome).then_some(self.focus);
        let Some(f) = self.scene_fade else {
            return (self.scenery, self.look);
        };
        if f.mix < 0.5 {
            return (f.from_scenery, self.look_for(f.from_look, f.from_pin, room));
        }
        (self.scenery, self.look)
    }

    fn begin_fade(&mut self, from_scenery: bool, from_pin: Option<u8>, from_look: crate::scene::Look) {
        if !self.motion_ok {
            self.scene_fade = None;
            return;
        }
        let carry = self
            .scene_fade
            .and_then(|f| {
                (f.mix < 0.5 && f.from_scenery == from_scenery && f.from_pin == from_pin && f.from_look.weather == from_look.weather)
                    .then_some(f.mix)
            })
            .unwrap_or(0.0);
        self.scene_fade = Some(SceneFade { from_scenery, from_pin, from_look, mix: carry });
    }

    /// This pane's landscape. Two skies dissolve; a reveal uses strength against the ground.
    pub fn scene_paint(&self, room: Option<usize>) -> Option<ScenePaint> {
        let look = self.look_for(self.look, self.scene_pin, room);
        if let Some(f) = self.scene_fade {
            let mix = f.mix.clamp(0.0, 1.0);
            let from_look = self.look_for(f.from_look, f.from_pin, room);
            return match (f.from_scenery, self.scenery) {
                (false, true) => Some(ScenePaint { look, strength: mix, from: None, mix }),
                (true, false) => Some(ScenePaint { look: from_look, strength: 1.0 - mix, from: None, mix }),
                (true, true) => Some(ScenePaint { look, strength: 1.0, from: Some(from_look), mix }),
                (false, false) => None,
            };
        }
        self.scenery.then_some(ScenePaint { look, strength: 1.0, from: None, mix: 1.0 })
    }

    fn set_scene(&mut self, scenery: bool, pin: Option<u8>) {
        self.tick_look();
        let from_scenery = match self.scene_fade {
            Some(f) if f.mix < 0.5 => f.from_scenery,
            _ => self.scenery,
        };
        let from_pin = self.shown_pin();
        let from_look = match self.scene_fade {
            Some(f) if f.mix < 0.5 => f.from_look,
            _ => self.look,
        };
        let was_on = self.scenery;
        let before = (self.scenery, self.scene_pin);
        self.scenery = scenery;
        self.scene_pin = pin;
        self.tick_look();
        if (self.scenery, self.scene_pin) == before {
            return;
        }
        // A sky that is still arriving is only partly there. Turning it off continues
        // from that strength; starting the exit at full strength would flash it.
        let arriving = self.scene_fade.filter(|f| !f.from_scenery).map(|f| f.mix);
        if was_on && !self.scenery && let Some(visible) = arriving {
            if self.motion_ok {
                self.scene_fade = Some(SceneFade {
                    from_scenery: true,
                    from_pin: self.scene_pin,
                    from_look: self.look,
                    mix: (1.0 - visible).clamp(0.0, 1.0),
                });
            } else {
                self.scene_fade = None;
            }
            return;
        }
        // Ground to ground paints nothing, so do not keep a clock running for it.
        if !from_scenery && !self.scenery {
            self.scene_fade = None;
            return;
        }
        self.begin_fade(from_scenery, from_pin, from_look);
    }

    fn weather_sync(&self) -> bool {
        self.scene_pin.is_none_or(crate::scene::is_landscape)
    }

    pub fn weather_refresh_in(&self) -> Option<Duration> {
        (self.scenery && self.weather_sync() && !self.weather_in_flight).then(|| {
            self.weather_at.map_or(Duration::ZERO, |t| WEATHER_REFRESH.saturating_sub(t.elapsed()))
        })
    }

    pub fn refresh_weather(&mut self, announce: bool) {
        if cfg!(test) || !self.scenery || !self.weather_sync() {
            return;
        }
        self.weather_announce |= announce;
        if self.weather_in_flight {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.weather_in_flight = true;
        self.weather_at = Some(Instant::now());
        let out = self.out.clone();
        let query = self.weather_loc.clone();
        let cached = self.weather.as_ref().map(|w| (w.lat, w.lon, w.city.clone(), w.region.clone()));
        handle.spawn(async move {
            let result = crate::weather::fetch(query.as_deref(), cached).await;
            let _ = out.send(Msg::Weather { query, result });
        });
    }

    pub fn animating(&self) -> bool {
        let b = self.bucket();
        self.flash.is_some()
            || self.motion()
            || self.threads.iter().any(|t| t.busy || t.starting || t.needs_you() || t.trail.lit(b, 4))
            // Running-process clocks tick only while the focused room shows them.
            || self.sheet_clock
            || (self.scenery && self.motion_ok && !self.welcome && self.last_input.elapsed() < Duration::from_secs(45))
    }

    pub fn check_updates_background(&self, force: bool) {
        if cfg!(test) && !force {
            return;
        }
        let out = self.out.clone();
        let data_dir = crate::store::data_dir();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Some(rel) = crate::update::check_for_update(&data_dir, force).await {
                    let _ = out.send(Msg::UpdateAvailable(rel));
                }
            });
        }
    }

    pub fn start_update(&mut self, preview: bool) {
        self.update_preview = preview;
        self.update_at = Some(Instant::now());
        self.update_stage = Some(crate::update::Stage::Checking);
        self.dirty = true;
        if preview {
            return;
        }
        let out = self.out.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                crate::update::perform_upgrade(|s| {
                    let _ = out.send(Msg::UpdateStage(s));
                })
                .await;
            });
        }
    }

    pub fn close_update(&mut self) {
        self.update_stage = None;
        self.update_preview = false;
        self.update_at = None;
        self.update_dismissed = true;
        self.dirty = true;
    }

    /// `(clock, progress, title, detail, hint)` for the kiln update overlay.
    pub fn update_display(&self) -> Option<(f32, f32, &'static str, String, &'static str)> {
        let stage = self.update_stage.as_ref()?;
        let t = self.update_at.map_or(0.0, |a| a.elapsed().as_secs_f32());
        if self.update_preview {
            let (p, title, detail, hint) = if t < 0.7 {
                ((t / 0.7) * 0.16, "forging kiln update", "checking GitHub releases (preview)…".into(), "Esc close")
            } else if t < 2.1 {
                let k = (t - 0.7) / 1.4;
                (0.16 + k * 0.44, "forging kiln update", "downloading release archive v0.2.0".into(), "Esc close")
            } else if t < 3.4 {
                let k = (t - 2.1) / 1.3;
                (0.60 + k * 0.38, "forging kiln update", "tempering & replacing binary".into(), "Esc close")
            } else {
                (1.0, "kiln reforged (preview)", "ready on v0.2.0".into(), "↵ replay · Esc close")
            };
            return Some((t, p, title, detail, hint));
        }
        let (title, detail) = stage.copy();
        let hint = match stage {
            crate::update::Stage::Done { already_latest: false, .. } => "↵ restart · Esc close",
            s if s.is_finished() => "Esc close",
            _ => "Esc close",
        };
        Some((t, stage.progress(), title, detail, hint))
    }

    /// Something is gliding (eased scroll): tick at frame rate, not step rate.
    /// Firing time of the entrance, held at its end once settled (or skipped).
    pub fn entrance_t(&self) -> f32 {
        self.entrance_at.map_or(crate::entrance::DURATION, |a| a.elapsed().as_secs_f32().min(crate::entrance::DURATION))
    }

    /// The entrance is still playing.
    pub fn entering(&self) -> bool {
        self.welcome && self.entrance_t() < crate::entrance::DURATION
    }

    /// The welcome's kiln is alive: flames and embers move. It rests 45 s after
    /// the last input so an unattended welcome costs nothing.
    pub fn ambient(&self) -> bool {
        self.welcome && self.motion_ok && (self.entering() || self.last_input.elapsed() < Duration::from_secs(45))
    }

    /// Art that needs frames at 60 fps: the welcome's kiln, the rekindle, a room
    /// gliding in. The landscape drifting while an agent works does not: it moves
    /// in steps of a quarter second (scene.rs), which the 8 fps tick already draws.
    pub fn art_moving(&self) -> bool {
        self.ambient()
            || self.rekindling()
            || (self.motion_ok && self.update_stage.is_some())
            || (self.motion_ok && self.scene_fade.is_some())
            || (self.motion_ok && self.threads.iter().any(|t| t.glide_at.is_some_and(|g| g.elapsed().as_secs_f32() < GLIDE_S)))
            || self.video.as_ref().is_some_and(|v| v.is_active())
            || (matches!(self.view, View::Files) && self.explorer.video_playing())
            || (matches!(self.view, View::File) && self.side_file.as_ref().is_some_and(SideFile::video_playing))
    }

    /// Restarting into your rooms: the fire is rekindled while the room comes up.
    pub fn rekindle_t(&self) -> f32 {
        self.rekindle_at.map_or(REKINDLE_S, |a| a.elapsed().as_secs_f32().min(REKINDLE_S))
    }

    pub fn rekindling(&self) -> bool {
        !self.welcome && self.rekindle_t() < REKINDLE_S
    }

    /// Free-running seconds for flames and embers; stops when ambient rests,
    /// so the resting frame is the last one seen.
    pub fn kiln_clock(&self) -> f32 {
        let live = self.start.elapsed();
        let rest = self.last_input.duration_since(self.start) + Duration::from_secs(45);
        live.min(rest.max(Duration::from_secs_f32(crate::entrance::DURATION))).as_secs_f32()
    }

    fn side_file_gliding(&self) -> bool {
        self.side_file.as_ref().is_some_and(|sf| {
            sf.preview_is_pdf()
                && ((sf.shown_scroll - sf.scroll as f32).abs() > 0.01
                    || (sf.shown_pan_x - sf.pan_x as f32).abs() > 0.01)
        })
    }

    pub fn motion(&self) -> bool {
        (self.hovered_control().is_some() && self.hover_since.elapsed() < Duration::from_millis(180))
            || self.threads.iter().any(|t| (t.shown - t.scroll as f32).abs() > 0.01)
            || self.side_file_gliding()
    }

    /// Once a second while the run sheet shows them: the newest line each of the focused
    /// room's background commands printed. Claude writes their output to
    /// `<tmp>/claude-<uid>/<project>/<session>/tasks/<task>.output`; only the last 4 KB is read.
    fn tail_procs(&mut self) {
        use std::io::{Read, Seek, SeekFrom};
        let root = self.root_of(self.focus);
        let Some(t) = self.threads.get_mut(root) else { return };
        if !matches!(t.meta.kind, Kind::Claude) || t.procs.is_empty() {
            return;
        }
        let Some(session) = t.meta.session.clone() else { return };
        let keys: Vec<String> = t.procs.iter().map(|p| p.0.clone()).collect();
        t.proc_tail.retain(|k, _| keys.contains(k));
        for key in keys {
            let e = t.proc_tail.entry(key.clone()).or_insert((None, String::new()));
            if e.0.is_none() {
                e.0 = claude_task_file(&session, &key);
            }
            let Some(path) = &e.0 else { continue };
            let Ok(mut f) = std::fs::File::open(path) else { continue };
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = f.seek(SeekFrom::Start(len.saturating_sub(4096)));
            let mut buf = Vec::new();
            let _ = f.read_to_end(&mut buf);
            let text = String::from_utf8_lossy(&buf);
            let last = text.lines().rev().map(|l| strip_ansi(l)).find(|l| !l.trim().is_empty()).unwrap_or_default();
            if last != e.1 {
                e.1 = last;
                self.dirty = true;
            }
        }
    }

    pub fn on_tick(&mut self) {
        self.dirty |= self.hovered_control().is_some() && self.hover_since.elapsed() < Duration::from_millis(200);
        // Exponential glide on wall time (τ ≈ 55 ms): the same feel at 120 fps or
        // when a frame comes late under load. Snaps when under a line away.
        let now = Instant::now();
        let dt = self.glide_at.map_or(0.008, |a| (now - a).as_secs_f32()).min(0.05);
        let k = 1.0 - (-dt / 0.055).exp();
        let mut moving = false;
        for t in &mut self.threads {
            let target = t.scroll as f32;
            let d = target - t.shown;
            if d.abs() > 0.01 {
                t.shown = if d.abs() < 0.5 { target } else { t.shown + d * k };
                self.dirty = true;
                moving = true;
            }
            if t.scroll == 0 {
                t.newer = 0;
            }
        }
        if let Some(sf) = self.side_file.as_mut().filter(|sf| sf.preview_is_pdf()) {
            let kf = 1.0 - (-dt / 0.042).exp();
            let dy = sf.scroll as f32 - sf.shown_scroll;
            if dy.abs() > 0.01 {
                sf.shown_scroll = if dy.abs() < 0.25 { sf.scroll as f32 } else { sf.shown_scroll + dy * kf };
                self.dirty = true;
                moving = true;
            }
            let dx = sf.pan_x as f32 - sf.shown_pan_x;
            if dx.abs() > 0.01 {
                sf.shown_pan_x = if dx.abs() < 0.25 { sf.pan_x as f32 } else { sf.shown_pan_x + dx * kf };
                self.dirty = true;
                moving = true;
            }
        }
        self.glide_at = moving.then_some(now);
        let s = self.step();
        if s != self.last_step {
            self.last_step = s;
            // A process clock alone only needs a frame when its seconds change.
            let only_clock = self.sheet_clock && {
                let b = self.bucket();
                self.flash.is_none() && !self.threads.iter().any(|t| t.busy || t.starting || t.needs_you() || t.trail.lit(b, 4))
            };
            if self.sheet_clock && s % (1000 / STEP_MS) == 0 {
                self.tail_procs();
            }
            if !only_clock || s % (1000 / STEP_MS) == 0 {
                self.dirty = true;
            }
        }
        if let Some((_, at)) = &self.flash {
            if at.elapsed() > Duration::from_secs(4) {
                self.flash = None;
                self.dirty = true;
            }
        }
    }

    pub fn reload_todos(&mut self) {
        if let Some(db) = &self.todo_db {
            if let Ok(v) = crate::todo::all(db) {
                if v != self.todos {
                    self.todos = v;
                    self.dirty = true;
                }
            }
        }
    }

    /// The project (git root) a folder belongs to, cached.
    pub fn project_for(&mut self, dir: &Path) -> String {
        if let Some(p) = self.proj.get(dir) {
            return p.clone();
        }
        let p = crate::todo::project_of(dir);
        self.proj.insert(dir.to_path_buf(), p.clone());
        p
    }

    pub fn harness_revision_for(&self, i: usize) -> Option<i64> {
        let t = self.threads.get(i)?;
        let store = self.store.as_ref()?;
        let proj = self
            .proj
            .get(&t.meta.cwd)
            .cloned()
            .unwrap_or_else(|| crate::todo::project_of(&t.meta.cwd));
        let key = format!("{}:{proj}", t.meta.kind.name());
        store
            .load_harness(&key)
            .ok()
            .flatten()
            .or_else(|| store.load_harness(&proj).ok().flatten())
            .map(|(_, rev)| rev)
    }

    fn harness_key(&mut self, kind: &Kind, dir: &Path) -> String {
        format!("{}:{}", kind.name(), self.project_for(dir))
    }

    fn load_harness_for(&mut self, kind: &Kind, dir: &Path) -> anyhow::Result<(String, crate::store::HarnessBundle, i64)> {
        let key = self.harness_key(kind, dir);
        let proj = self.project_for(dir);
        let Some(store) = self.store.as_ref() else {
            return Ok((key, default_harness_bundle(), 0));
        };
        if let Some((bundle, rev)) = store.load_harness(&key)? {
            return Ok((key, bundle, rev));
        }
        if let Some((bundle, rev)) = store.load_harness(&proj)? {
            return Ok((key, bundle, rev));
        }
        Ok((key, default_harness_bundle(), 0))
    }

    fn project_scope(&mut self, cwd: &Path) -> crate::memory::Scope {
        let id = self.project_for(cwd);
        let root = crate::git::root(cwd).unwrap_or_else(|| cwd.to_path_buf());
        crate::memory::Scope::Project { id, root }
    }

    fn start_comparison(&mut self, i: usize, cfg_args: CompareArgs, source: &'static str) {
        let Some(t) = self.threads.get(i) else { return };
        if t.meta.research { return self.say("Comparison isn't available in a research room"); }
        if t.meta.lane.is_some() || t.meta.bili {
            return self.say("This run needs a direct room");
        }
        if t.busy || t.meta.drive.is_some() || self.comparisons.contains_key(&t.meta.id) {
            return self.say("Finish the active run first");
        }
        let (id, dir, model, effort) = (t.meta.id, t.meta.cwd.clone(), t.meta.model.clone(), t.meta.effort.clone());
        let kind = t.meta.kind.clone();
        let (project, bundle, revision) = match self.load_harness_for(&kind, &dir) {
            Ok(v) => v,
            Err(e) => return self.say(format!("Cannot read project harness: {e}")),
        };
        let baseline = bundle_to_components(&bundle);
        let recipe = baseline.to_json();
        let lesson = bundle.lessons.last().map(|l| l.lesson.clone()).unwrap_or_default();
        self.comparison_serial += 1;
        let serial = self.comparison_serial;
        let objective = cfg_args.task;
        self.ensure_loaded(i);
        let mode_label = match cfg_args.mode {
            crate::harness::Mode::Sequential => "sequential",
            crate::harness::Mode::Parallel => "parallel",
        };
        let check_note = cfg_args
            .verify_cmd
            .as_deref()
            .map(|c| format!(" · check: {c}"))
            .unwrap_or_default();
        self.threads[i].push(Block::User(objective.clone()));
        self.threads[i].push(Block::Notice(format!(
            "Harness² ({source}) · {} · {} · {mode_label} k={}{check_note} · v{revision}",
            kind.name(),
            model.as_deref().unwrap_or("provider default"),
            cfg_args.k,
        )));
        let baseline_preview = baseline.render();
        self.threads[i].push(Block::Assistant(format!(
            "**Baseline harness v{revision}**\n\n{}",
            if baseline_preview.is_empty() { "(empty)" } else { &baseline_preview }
        )));
        self.save(i);
        let run = crate::harness::Run {
            id,
            serial,
            dir,
            kind,
            lesson,
            model,
            effort,
            objective: objective.clone(),
            recipe,
            out: self.out.clone(),
        };
        let cfg = crate::harness::Config {
            mode: cfg_args.mode,
            k: cfg_args.k,
            verify_cmd: cfg_args.verify_cmd,
            ..Default::default()
        };
        let worker = if cfg == crate::harness::Config::default() {
            tokio::spawn(run.execute()).abort_handle()
        } else {
            tokio::spawn(run.execute_with(cfg)).abort_handle()
        };
        self.comparisons.insert(
            id,
            Comparison {
                stage: 0,
                serial,
                worker,
                project,
                revision,
                task: objective,
                source,
            },
        );
    }

    fn cancel_comparison(&mut self, i: usize) {
        if let Some(run) = self.comparisons.remove(&self.threads[i].meta.id) {
            run.worker.abort();
            self.threads[i].push(Block::Notice("Comparison stopped · completed observations kept".into()));
            self.save(i);
        }
    }

    fn experiment_update(&mut self, id: ThreadId, serial: u64, event: crate::harness::Update) {
        use crate::harness::{Components, STAGES, Update};
        let Some(i) = self.idx(id) else { return };
        let Some(run) = self.comparisons.get_mut(&id).filter(|r| r.serial == serial) else { return };
        match event {
            Update::Source(label) => self.threads[i].push(Block::Notice(label)),
            Update::Started(stage) => run.stage = stage,
            Update::Evidence { stage, answer, cost } => {
                self.threads[i].meta.spend += cost;
                self.threads[i].push(Block::Assistant(format!("**{}**\n\n{answer}", STAGES[stage])));
            }
            Update::Finished(result) => {
                let run = self.comparisons.remove(&id).unwrap();
                let mut reset_idle = false;
                let note = match result {
                    Ok(Some((next, lesson))) => {
                        let components = Components::from_legacy_or_json(&next);
                        if let Some(store) = self.store.as_ref() {
                            let mut bundle = store
                                .load_harness(&run.project)
                                .ok()
                                .flatten()
                                .map(|(b, _)| b)
                                .unwrap_or_default();
                            apply_components_to_bundle(&mut bundle, components);
                            bundle.lessons.push(crate::store::LessonEntry {
                                revision: run.revision + 1,
                                task: run.task.clone(),
                                verdict: "ADOPT".into(),
                                lesson: lesson.clone(),
                                score: None,
                                at: crate::todo::now(),
                            });
                            match store.adopt_harness(&run.project, run.revision, &bundle, &lesson, run.source) {
                                Ok(Some(rev)) => {
                                    reset_idle = true;
                                    format!("Replay selected · harness v{rev} saved for this project")
                                }
                                Ok(None) => "Another run updated the project harness · kept the newer version".into(),
                                Err(e) => format!("Could not save project harness: {e}"),
                            }
                        } else {
                            "Replay selected · ephemeral room".into()
                        }
                    }
                    Ok(None) => "Kept baseline harness after reflection".into(),
                    Err(e) => format!("Comparison incomplete · {e}"),
                };
                if reset_idle {
                    let t = &mut self.threads[i];
                    if t.resumable && t.tx.is_some() && !t.busy {
                        t.tx = None;
                        t.starting = false;
                        t.asleep = true;
                    }
                }
                self.threads[i].push(Block::Notice(note));
            }
        }
        self.save(i);
    }

    fn evolve_cmd(&mut self, rest: &str) {
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.is_empty() {
            let rev = self.harness_revision_for(self.focus).unwrap_or(0);
            let mode = match self.evolve_mode {
                crate::harness::Mode::Sequential => "sequential",
                crate::harness::Mode::Parallel => "parallel",
            };
            let status = format!(
                "harness v{rev} · learns when a command fails and then passes · {mode} k={}\n\
                /evolve history · /evolve rollback <rev>",
                self.evolve_k,
            );
            if let Some(t) = self.threads.get_mut(self.focus) {
                t.push(Block::Notice(status));
                self.save(self.focus);
            } else {
                self.say(status.replace('\n', " · "));
            }
            return;
        }
        if tokens == ["on"] || tokens == ["off"] || tokens == ["now"] {
            return self.say("The harness already learns. When a command fails and then passes, kiln keeps it for the next turn. The agent still keeps memory and skills as it works. /evolve history · /evolve rollback <rev>");
        }
        if tokens == ["history"] {
            let (kind, dir) = match self.focused() {
                Some(t) => (t.meta.kind.clone(), t.meta.cwd.clone()),
                None => (self.default_kind(), self.cwd.clone()),
            };
            let key = self.harness_key(&kind, &dir);
            let proj = self.project_for(&dir);
            let Some(store) = self.store.as_ref() else {
                return self.say("no persistent store in this session");
            };
            let entries = match store.harness_history(&key, 15) {
                Ok(v) if !v.is_empty() => v,
                Ok(_) => match store.harness_history(&proj, 15) {
                    Ok(v) => v,
                    Err(e) => return self.say(format!("cannot load harness history: {e}")),
                },
                Err(e) => return self.say(format!("cannot load harness history: {e}")),
            };
            let msg = if entries.is_empty() {
                format!("no harness history yet for {key}")
            } else {
                let mut lines = vec![format!("Harness history ({key}):")];
                for (rev, bundle, lesson, source, _at) in entries {
                    let sum = provider::one_line(&lesson, 90);
                    let instr = provider::one_line(&bundle.instructions, 50);
                    lines.push(format!("  v{rev} [{source}] {sum} ({instr})"));
                }
                lines.join("\n")
            };
            if let Some(t) = self.threads.get_mut(self.focus) {
                t.push(Block::Notice(msg));
                self.save(self.focus);
            } else {
                self.say(msg.replace('\n', " · "));
            }
            return;
        }
        if tokens.first() == Some(&"rollback") {
            let Some(rev) = tokens.get(1).and_then(|s| s.trim_start_matches('v').parse::<i64>().ok()) else {
                return self.say("usage: /evolve rollback <rev>");
            };
            let (kind, dir) = match self.focused() {
                Some(t) => (t.meta.kind.clone(), t.meta.cwd.clone()),
                None => (self.default_kind(), self.cwd.clone()),
            };
            let key = self.harness_key(&kind, &dir);
            let Some(store) = self.store.as_ref() else {
                return self.say("no persistent store in this session");
            };
            let rolled = store.rollback_harness(&key, rev);
            match rolled {
                Ok(Some(new_rev)) => {
                    if let Some(t) = self.threads.get_mut(self.focus) {
                        if t.resumable && t.tx.is_some() && !t.busy {
                            t.tx = None;
                            t.starting = false;
                            t.asleep = true;
                        }
                        t.push(Block::Notice(format!("rolled back harness to v{rev} (saved as v{new_rev})")));
                        self.save(self.focus);
                    } else {
                        self.say(format!("rolled back harness to v{rev} (saved as v{new_rev})"));
                    }
                }
                Ok(None) => self.say(format!("harness revision v{rev} not found or live revision changed")),
                Err(e) => self.say(format!("rollback failed: {e}")),
            }
            return;
        }
        let mut run_now = false;
        let mut cfg_tokens = Vec::new();
        for tok in &tokens {
            if *tok == "now" {
                run_now = true;
            } else {
                cfg_tokens.push(*tok);
            }
        }
        let cfg_raw = cfg_tokens.join(" ");
        if !run_now {
            // Apply configuration flags (k=N, parallel, sequential).
            for tok in &cfg_tokens {
                if *tok == "parallel" {
                    self.evolve_mode = crate::harness::Mode::Parallel;
                } else if *tok == "sequential" {
                    self.evolve_mode = crate::harness::Mode::Sequential;
                } else if let Some(n) = parse_k_flag(tok) {
                    self.evolve_k = n;
                } else {
                    return self.say("usage: /evolve [history|rollback <rev>]");
                }
            }
            let mode = match self.evolve_mode {
                crate::harness::Mode::Sequential => "sequential",
                crate::harness::Mode::Parallel => "parallel",
            };
            return self.say(format!("evolve config · mode={mode} · k={}", self.evolve_k));
        }
        let i = self.focus;
        let Some(t) = self.threads.get(i) else {
            return self.say("Start a room first");
        };
        let fallback_task = last_user_prompt(t)
            .or_else(|| (!self.input.trim().is_empty() && !self.input.starts_with('/')).then(|| self.input.trim().to_string()))
            .unwrap_or_else(|| "Improve the execution instructions, tool guidance, and guardrails for this project.".to_string());
        let mut parsed = match parse_compare_args(&cfg_raw, self.evolve_mode, self.evolve_k) {
            Ok(p) => p,
            Err(e) => return self.say(e),
        };
        if parsed.task.is_empty() {
            parsed.task = fallback_task;
        }
        self.start_comparison(i, parsed, "evolve");
    }

    fn memory_cmd(&mut self, rest: &str) {
        let cwd = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        let proj_scope = self.project_scope(&cwd);
        let trimmed = rest.trim();
        let (cmd, tail) = trimmed
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((trimmed, ""));
        let show_out = |app: &mut App, msg: String, is_err: bool| {
            if is_err {
                app.say(msg);
            } else if let Some(t) = app.threads.get_mut(app.focus) {
                t.push(Block::Notice(msg));
                app.save(app.focus);
            } else {
                app.say(msg.replace('\n', " · "));
            }
        };
        match cmd {
            "" | "list" | "show" => {
                if cmd == "show" && !tail.is_empty() {
                    let proj = crate::memory::read_memory(&proj_scope).unwrap_or_default();
                    let user = crate::memory::read_memory(&crate::memory::Scope::User).unwrap_or_default();
                    if let Some(e) = proj.into_iter().find(|e| e.key == tail) {
                        show_out(self, format!("[project] ## {}\n{}", e.key, e.text), false);
                    } else if let Some(e) = user.into_iter().find(|e| e.key == tail) {
                        show_out(self, format!("[user] ## {}\n{}", e.key, e.text), false);
                    } else {
                        show_out(self, format!("memory key {tail:?} not found"), true);
                    }
                    return;
                }
                let user = crate::memory::read_memory(&crate::memory::Scope::User).unwrap_or_default();
                let proj = crate::memory::read_memory(&proj_scope).unwrap_or_default();
                if user.is_empty() && proj.is_empty() {
                    show_out(self, "no durable memory entries yet · /memory add <key> <text>".into(), false);
                    return;
                }
                let mut lines = Vec::new();
                if !proj.is_empty() {
                    lines.push("Project memory:".to_string());
                    for e in &proj {
                        lines.push(format!("  • {}: {}", e.key, provider::one_line(&e.text, 120)));
                    }
                }
                if !user.is_empty() {
                    lines.push("User memory:".to_string());
                    for e in &user {
                        lines.push(format!("  • {}: {}", e.key, provider::one_line(&e.text, 120)));
                    }
                }
                show_out(self, lines.join("\n"), false);
            }
            "add" => {
                let (scope, rest_after_scope) = if let Some(r) = tail.strip_prefix("--user ") {
                    (crate::memory::Scope::User, r.trim())
                } else {
                    (proj_scope, tail)
                };
                let Some((key, text)) = rest_after_scope.split_once(char::is_whitespace).map(|(k, v)| (k.trim(), v.trim())) else {
                    return self.say("usage: /memory add <key> <text>");
                };
                if key.is_empty() || text.is_empty() {
                    return self.say("usage: /memory add <key> <text>");
                }
                match crate::memory::upsert_memory(&scope, key, text) {
                    Ok(()) => {
                        let label = if matches!(scope, crate::memory::Scope::User) { "user" } else { "project" };
                        show_out(self, format!("saved {label} memory `{key}`"), false);
                    }
                    Err(e) => show_out(self, format!("cannot save memory: {e}"), true),
                }
            }
            "rm" | "remove" => {
                let (scope, key) = if let Some(r) = tail.strip_prefix("--user ") {
                    (crate::memory::Scope::User, r.trim())
                } else {
                    (proj_scope, tail.trim())
                };
                if key.is_empty() {
                    return self.say("usage: /memory rm <key>");
                }
                match crate::memory::remove_memory(&scope, key) {
                    Ok(true) => {
                        let label = if matches!(scope, crate::memory::Scope::User) { "user" } else { "project" };
                        show_out(self, format!("removed {label} memory `{key}`"), false);
                    }
                    Ok(false) => show_out(self, format!("memory key {key:?} not found"), true),
                    Err(e) => show_out(self, format!("cannot remove memory: {e}"), true),
                }
            }
            _ => self.say("usage: /memory [list|show|add <key> <text>|rm <key>]"),
        }
    }

    fn skills_cmd(&mut self, rest: &str) {
        let cwd = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        let proj_scope = self.project_scope(&cwd);
        let arg = rest.trim();
        if !arg.is_empty() && arg != "list" {
            let slug = arg.strip_prefix("read ").unwrap_or(arg).trim();
            if let Ok(sk) = crate::memory::read_skill(&proj_scope, slug).or_else(|_| crate::memory::read_skill(&crate::memory::Scope::User, slug)) {
                let body = format!("Skill `{}` v{} ({})\n{}\n\n{}", sk.slug, sk.version, sk.path.display(), sk.description, sk.body);
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.push(Block::Notice(body));
                    self.save(self.focus);
                } else {
                    self.say(format!("{} v{}: {}", sk.slug, sk.version, sk.description));
                }
                return;
            }
            return self.say(format!("skill {slug:?} not found · usage: /skills [list]"));
        }
        let proj = crate::memory::list_skills(&proj_scope).unwrap_or_default();
        let user = crate::memory::list_skills(&crate::memory::Scope::User).unwrap_or_default();
        if proj.is_empty() && user.is_empty() {
            let msg = "no evolved skills yet · agents can create skills with skill_manage";
            if let Some(t) = self.threads.get_mut(self.focus) {
                t.push(Block::Notice(msg.into()));
                self.save(self.focus);
            } else {
                self.say(msg);
            }
            return;
        }
        let mut lines = Vec::new();
        if !proj.is_empty() {
            lines.push("Project skills:".to_string());
            for s in &proj {
                lines.push(format!("  /{} (v{}) — {} ({})", s.slug, s.version, s.description, s.path.display()));
            }
        }
        if !user.is_empty() {
            lines.push("User skills:".to_string());
            for s in &user {
                lines.push(format!("  /{} (v{}) — {} ({})", s.slug, s.version, s.description, s.path.display()));
            }
        }
        let msg = lines.join("\n");
        if let Some(t) = self.threads.get_mut(self.focus) {
            t.push(Block::Notice(msg));
            self.save(self.focus);
        } else {
            self.say(msg.replace('\n', " · "));
        }
    }

    fn maybe_auto_evolve(&mut self, i: usize) {
        self.witness_turn(i);
    }

    /// A side chat's commands count for its parent. Helpers, delegated rooms, research rooms, and bili do not write the record.
    fn witness_index(&self, i: usize) -> Option<usize> {
        let t = self.threads.get(i)?;
        if t.meta.research || t.meta.helper || t.meta.bili || t.delegated.is_some() {
            return None;
        }
        if let Some(parent) = t.meta.parent {
            let p = self.idx(parent)?;
            let pt = self.threads.get(p)?;
            if pt.meta.research || pt.meta.helper || pt.meta.bili || pt.delegated.is_some() {
                return None;
            }
            return Some(p);
        }
        Some(i)
    }

    fn witness_turn(&mut self, i: usize) {
        let Some(record_at) = self.witness_index(i) else { return };
        let room = self.threads[record_at].meta.id;
        if self.evolve_jobs.contains_key(&room) || self.comparisons.contains_key(&room) {
            return;
        }
        let events = shell_events(&self.threads[i]);
        if events.is_empty() {
            return;
        }
        let (kind, dir) = {
            let t = &self.threads[record_at];
            (t.meta.kind.clone(), t.meta.cwd.clone())
        };
        let Ok((project, mut bundle, expected_rev)) = self.load_harness_for(&kind, &dir) else { return };
        let Some(update) = bundle.note_commands(&events) else { return };
        self.commit_witness(record_at, &project, expected_rev, bundle, update);
    }

    fn note_goal_witness(&mut self, i: usize, goal: &str, cmd: &str, ok: bool) {
        let Some(record_at) = self.witness_index(i) else { return };
        let room = self.threads[record_at].meta.id;
        if self.evolve_jobs.contains_key(&room) || self.comparisons.contains_key(&room) {
            return;
        }
        let (kind, dir) = {
            let t = &self.threads[record_at];
            (t.meta.kind.clone(), t.meta.cwd.clone())
        };
        let Ok((project, mut bundle, expected_rev)) = self.load_harness_for(&kind, &dir) else { return };
        let Some(update) = bundle.note_goal(goal, cmd, ok) else { return };
        self.commit_witness(record_at, &project, expected_rev, bundle, update);
    }

    fn commit_witness(
        &mut self,
        i: usize,
        project: &str,
        expected_rev: i64,
        mut bundle: crate::store::HarnessBundle,
        update: crate::store::WitnessUpdate,
    ) {
        if bundle.instructions.trim() == "Complete the supplied task accurately." {
            bundle.instructions.clear();
        }
        let saved = match self.store.as_ref().map(|s| s.adopt_harness(project, expected_rev, &bundle, &update.lesson, "witness")) {
            Some(Ok(rev)) => rev,
            Some(Err(e)) => {
                self.threads[i].push(Block::Notice(format!("could not save harness: {e}")));
                self.save(i);
                return;
            }
            None => return,
        };
        let Some(rev) = saved else {
            self.threads[i].push(Block::Notice("harness moved to a newer revision".into()));
            self.save(i);
            return;
        };
        if !update.prompt_changed {
            return;
        }
        {
            let t = &mut self.threads[i];
            if t.resumable && t.tx.is_some() && !t.busy {
                t.tx = None;
                t.starting = false;
                t.asleep = true;
            }
            t.push(Block::Notice(format!("harness v{rev} · {}", provider::one_line(&update.lesson, 120))));
        }
        self.save(i);
    }

    fn on_evolve_proposal(
        &mut self,
        room: ThreadId,
        serial: u64,
        project: String,
        expected_rev: i64,
        result: Result<Option<(crate::store::HarnessBundle, String)>, String>,
    ) {
        if !self.evolve_jobs.get(&room).is_some_and(|(s, _)| *s == serial) {
            return;
        }
        self.evolve_jobs.remove(&room);
        let Ok(Some((bundle, lesson))) = result else { return };
        let Some(i) = self.idx(room) else { return };
        if self.auto_of(i) {
            let note = match self.store.as_ref().map(|s| s.adopt_harness(&project, expected_rev, &bundle, &lesson, "auto-evolve")) {
                Some(Ok(Some(rev))) => {
                    let t = &mut self.threads[i];
                    if t.resumable && t.tx.is_some() && !t.busy {
                        t.tx = None;
                        t.starting = false;
                        t.asleep = true;
                    }
                    format!("auto-evolve · adopted harness v{rev}: {}", provider::one_line(&lesson, 100))
                }
                Some(Ok(None)) => "auto-evolve · skipped (harness moved to a newer revision)".into(),
                Some(Err(e)) => format!("auto-evolve · could not save harness: {e}"),
                None => "auto-evolve · proposal ready (no store)".into(),
            };
            self.threads[i].push(Block::Notice(note));
            self.save(i);
            return;
        }
        let target_v = expected_rev + 1;
        let (kind, dir) = {
            let t = &self.threads[i];
            (t.meta.kind.clone(), t.meta.cwd.clone())
        };
        let prev_bundle = self
            .load_harness_for(&kind, &dir)
            .map(|(_, b, _)| b)
            .unwrap_or_else(|_| default_harness_bundle());
        let bullets = evolve_proposal_bullets(&prev_bundle, &bundle, &lesson);
        let mut card = crate::standing::Card {
            id: 0,
            room,
            question: format!("Adopt evolved harness v{target_v}?"),
            bullets,
            recommend: "yes to adopt, no to keep current".into(),
            at: crate::todo::now(),
            answer: None,
            snooze: None,
            delivered: false,
        };
        card.id = self
            .store
            .as_ref()
            .and_then(|st| st.save_card(&card).ok())
            .unwrap_or_else(|| self.cards.iter().map(|c| c.id).max().unwrap_or(0) + 1);
        let card_id = card.id;
        let replaced_ids: Vec<i64> = self
            .evolve_proposals
            .iter()
            .filter(|(_, p)| p.room == room)
            .map(|(cid, _)| *cid)
            .collect();
        for cid in replaced_ids {
            self.evolve_proposals.remove(&cid);
            if let Some(old) = self.cards.iter_mut().find(|c| c.id == cid) {
                old.answer = Some("(replaced by a newer evolve proposal)".into());
                old.delivered = true;
                if let Some(st) = &self.store {
                    let _ = st.save_card(old);
                }
            }
        }
        self.cards.retain(|c| !c.delivered);
        self.cards.push(card);
        self.evolve_proposals.insert(
            card_id,
            EvolveProposal {
                room,
                project,
                expected_rev,
                bundle,
                lesson,
            },
        );
        self.threads[i].unread = true;
        self.threads[i].push(Block::Notice(format!(
            "auto-evolve proposed harness v{target_v} · review card in sidebar"
        )));
        self.notify.push(format!("{}: Adopt evolved harness v{target_v}?", self.threads[i].meta.title));
        self.dirty = true;
        self.save(i);
    }

    /// The project the todo view and `/todo` act on: the focused room's, else kiln's folder.
    pub fn todo_project(&mut self) -> String {
        let dir = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        self.project_for(&dir)
    }

    /// Open todos in a project.
    pub fn todo_open(&self, project: &str) -> usize {
        self.todos.iter().filter(|t| !t.done && t.project == project).count()
    }

    /// What the todo view lists, in order.
    pub fn todo_rows(&mut self) -> Vec<usize> {
        let all = matches!(self.view, View::Todo { all: true, .. });
        let p = self.todo_project();
        (0..self.todos.len()).filter(|&k| all || self.todos[k].project == p).collect()
    }

    pub fn workspace_tab(&self) -> Option<WorkspaceTab> {
        match self.view {
            View::Chat => Some(WorkspaceTab::Chat),
            View::GitGraph(_) => Some(WorkspaceTab::GitGraph),
            View::Diff { .. } => Some(WorkspaceTab::Changes),
            View::Files => Some(WorkspaceTab::Files),
            View::File if self.side_file.as_ref().is_some_and(|sf| sf.full) => Some(WorkspaceTab::File),
            _ => None,
        }
    }

    fn workspace_view_open(&self) -> bool {
        self.workspace_tab().is_some_and(|tab| tab != WorkspaceTab::Chat)
    }

    fn replace_workspace_view(&mut self, view: View) {
        self.clear_selection();
        self.menu = None;
        self.branch_menu = None;
        self.branches_dropdown = None;
        self.todo_box = false;
        self.dock_keys = false;
        if self.launcher {
            self.close_panel();
        }
        match std::mem::replace(&mut self.view, view) {
            View::GitGraph(mut st) => {
                st.searching = false;
                self.parked_graph.retain(|p| p.repo != st.repo);
                self.parked_graph.push(st);
            }
            mut diff @ View::Diff { .. } => {
                if let View::Diff { confirm, tid, .. } = &mut diff {
                    *confirm = false;
                    let tid = *tid;
                    self.parked_diff.retain(|view| !matches!(view, View::Diff { tid: parked, .. } if *parked == tid));
                }
                self.parked_diff.push(diff);
            }
            _ => {}
        }
    }

    fn workspace_dir(&self) -> &Path {
        self.focused().map(|t| t.meta.cwd.as_path()).unwrap_or(&self.cwd)
    }

    fn select_workspace_tab(&mut self, tab: WorkspaceTab) {
        if self.workspace_tab() == Some(tab) && !self.launcher {
            return;
        }
        match tab {
            WorkspaceTab::Chat => self.replace_workspace_view(View::Chat),
            WorkspaceTab::GitGraph => self.open_git_graph(),
            WorkspaceTab::Changes => self.open_changes(),
            WorkspaceTab::Files => self.open_files(),
            WorkspaceTab::File => self.open_file_fullscreen(),
        }
    }

    fn open_file_fullscreen(&mut self) {
        if let Some(sf) = &mut self.side_file {
            sf.full = true;
            sf.focus = true;
            self.replace_workspace_view(View::File);
        }
    }

    fn open_files(&mut self) {
        if !matches!(self.view, View::Files) {
            self.replace_workspace_view(View::Files);
        }
        let root = self.workspace_dir().to_path_buf();
        if self.explorer.root != root || self.explorer.folders.is_empty() {
            self.explorer.close_preview();
            self.explorer.load(root, &self.out);
        }
    }

    fn open_file_preview(&mut self, path: PathBuf) {
        let under = match self.pal.ground {
            ratatui::style::Color::Rgb(r, g, b) => [r, g, b],
            _ => [0; 3],
        };
        self.explorer.activate(path, under, &self.out);
    }

    pub fn open_file_side(&mut self, path: PathBuf, line: Option<usize>) {
        self.open_file_mode(path, line, false);
    }

    pub fn open_file_mode(&mut self, path: PathBuf, line: Option<usize>, full: bool) {
        let from_files = matches!(self.view, View::Files);
        if self.side_file.as_ref().is_some_and(|sf| sf.dirty || sf.is_editing()) {
            if self.side_file.as_ref().is_some_and(|sf| sf.path == path) {
                self.open_file_fullscreen();
            } else {
                self.say("Finish editing the open file before opening another");
            }
            return;
        }
        if from_files {
            match crate::explorer::contained(&self.explorer.root, &path) {
                Ok(file) if file.is_file() => {}
                Ok(_) => return self.say("Select a regular file to open"),
                Err(e) => return self.say(format!("Could not open file: {e}")),
            }
        }
        self.launcher = false;
        self.split = None;
        if full {
            self.replace_workspace_view(View::File);
        } else {
            self.view = View::File;
            self.note_dock(DockTab::File);
        }
        let root = self.workspace_dir().to_path_buf();
        let rel = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
        self.side_file_serial += 1;
        let serial = self.side_file_serial;
        self.side_file = Some(SideFile {
            from_files,
            owner: self.focused().map(|t| t.meta.id),
            path: path.clone(),
            rel,
            preview: None,
            layout: None,
            scroll: 0,
            shown_scroll: 0.0,
            pan_x: 0,
            shown_pan_x: 0.0,
            pdf_zoom: 1.0,
            pdf_max_pan: (0, 0),
            area: None,
            caret: None,
            target_line: line,
            csv: None,
            csv_wrap: true,
            raw_mode: false,
            full,
            edit: None,
            dirty: false,
            discard_armed: false,
            focus: true,
            serial,
        });
        self.spawn_side_file_load(serial, path, 0);
    }

    fn sync_file_tab(&mut self) {
        let owner = self.focused().map(|t| t.meta.id);
        if self.side_file.as_ref().is_some_and(|sf| sf.owner != owner) {
            let file = self.side_file.take().unwrap();
            let docked = self.dock_tabs.contains(&DockTab::File);
            self.dock_tabs.retain(|tab| *tab != DockTab::File);
            self.dock_at = self.dock_at.min(self.dock_tabs.len().saturating_sub(1));
            if let Some(i) = file.owner.and_then(|id| self.idx(id)) {
                self.threads[i].parked_file = Some((Box::new(file), docked));
            }
            self.pdf_drag = None;
            self.file_menu = None;
            if matches!(self.view, View::File) {
                self.view = View::Chat;
            }
        }
        if let Some((file, docked)) = self.threads.get_mut(self.focus).and_then(|t| t.parked_file.take()) {
            self.side_file = Some(*file);
            if docked {
                self.note_dock(DockTab::File);
            }
            self.spawn_side_file_pdf_prefetch();
        }
    }

    fn file_by_serial(&mut self, serial: u64) -> Option<&mut SideFile> {
        self.side_file.iter_mut().chain(
            self.threads.iter_mut().filter_map(|t| t.parked_file.as_mut().map(|(file, _)| file.as_mut()))
        ).find(|sf| sf.serial == serial)
    }

    fn spawn_side_file_load(&self, serial: u64, path: PathBuf, page: usize) {
        let under = match self.pal.ground {
            ratatui::style::Color::Rgb(r, g, b) => [r, g, b],
            _ => [0; 3],
        };
        let out = self.out.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::spawn_blocking(move || {
                let result = crate::explorer::read_side_file_preview(&path, page, under);
                let _ = out.send(Msg::SideFile(serial, result));
            });
        } else {
            let result = crate::explorer::read_side_file_preview(&path, page, under);
            let _ = out.send(Msg::SideFile(serial, result));
        }
    }

    fn resolve_file_ref(&self, room: usize, raw: &str) -> Option<(PathBuf, Option<usize>)> {
        let (rel, line) = parse_file_ref(raw)?;
        let p = Path::new(&rel);
        if p.is_absolute() {
            return p.is_file().then(|| (p.to_path_buf(), line));
        }
        if let Some(t) = self.threads.get(room) {
            let cand = t.meta.cwd.join(p);
            if cand.is_file() {
                return Some((cand, line));
            }
        }
        let cand = self.cwd.join(p);
        cand.is_file().then_some((cand, line))
    }

    fn open_chat_link(&mut self, room: usize, block: usize, line: usize, width: u16, col: u16) {
        let url = self.threads.get(room).and_then(|t| match t.blocks.get(block) {
            Some(Block::Assistant(s)) | Some(Block::User(s)) | Some(Block::Notice(s)) => {
                crate::md::link_at(s, width as usize, &self.pal, line, col)
            }
            _ => None,
        });
        let Some(url) = url else { return };
        if url.starts_with("http://") || url.starts_with("https://") {
            let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
            let _ = std::process::Command::new(opener)
                .arg(&url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            return;
        }
        if let Some((path, target_line)) = self.resolve_file_ref(room, &url) {
            if room != self.focus {
                self.set_focus(room);
            }
            self.open_file_side(path, target_line);
        } else {
            self.say(format!("file not found: {url}"));
        }
    }

    fn open_chat_file(&mut self, room: usize, text: &str) {
        if let Some((path, target_line)) = self.resolve_file_ref(room, text) {
            if room != self.focus {
                self.set_focus(room);
            }
            self.open_file_side(path, target_line);
        }
    }

    fn side_file_enter_edit(&mut self) {
        let Some(sf) = self.side_file.as_mut() else { return };
        sf.focus = true;
        sf.discard_armed = false;
        let truncated = matches!(&sf.preview, Some(Ok(crate::explorer::Preview::Text(t))) if t.truncated);
        if truncated {
            self.say("file is over 256 KB preview limit · read-only");
            return;
        }
        if !sf.raw_mode && let Some(csv) = &mut sf.csv {
            if csv.sheet.rows.is_empty() {
                csv.sheet.rows.push(vec![String::new()]);
                csv.sel_row = 0;
                csv.sel_col = 0;
            }
            let r = csv.sel_row.min(csv.sheet.rows.len() - 1);
            let cols = csv.sheet.col_count().max(1);
            let c = csv.sel_col.min(cols - 1);
            let val = csv.sheet.rows[r].get(c).cloned().unwrap_or_default();
            let cursor = val.len();
            csv.editing = Some(CellEdit { row: r, col: c, text: val, cursor });
            csv.confirm_del = None;
            return;
        }
        if sf.edit.is_some() {
            return;
        }
        let Some(Ok(crate::explorer::Preview::Text(text))) = &sf.preview else { return };
        let crlf = text.contents.contains("\r\n");
        let trailing_nl = text.contents.ends_with('\n');
        let normalized = text.contents.replace("\r\n", "\n");
        let mut lines: Vec<String> = normalized.split('\n').map(str::to_string).collect();
        if trailing_nl && lines.last().is_some_and(String::is_empty) && lines.len() > 1 {
            lines.pop();
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        let row = sf.scroll.min(lines.len().saturating_sub(1));
        sf.edit = Some(TextEdit { lines, row, col: 0, scroll: sf.scroll, crlf, trailing_nl });
        sf.dirty = false;
    }

    fn side_file_save_text(&mut self) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let Some(edit) = &sf.edit else { return };
        let sep = if edit.crlf { "\r\n" } else { "\n" };
        let mut out = edit.lines.join(sep);
        if edit.trailing_nl && !out.is_empty() {
            out.push_str(sep);
        }
        if let Err(e) = std::fs::write(&sf.path, &out) {
            self.say(format!("save failed: {e}"));
            return;
        }
        let delim = crate::csv::delim_of(&sf.path);
        sf.csv = delim.map(|d| {
            let sheet = crate::csv::Sheet::parse(&out, d);
            let sel_row = usize::from(sheet.rows.len() > 1);
            CsvView {
                sheet,
                sel_row,
                sel_col: 0,
                col_offset: 0,
                col_widths: Vec::new(),
                editing: None,
                confirm_del: None,
            }
        });
        self.explorer.saved_text(&sf.path, &out);
        sf.preview = Some(Ok(crate::explorer::Preview::Text(crate::explorer::Text {
            contents: out,
            truncated: false,
        })));
        sf.layout = None;
        sf.scroll = edit.scroll;
        sf.edit = None;
        sf.dirty = false;
        sf.discard_armed = false;
        let name = sf.path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        self.say(format!("saved {name}"));
    }

    fn side_file_write_csv(&mut self, msg: &str) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let Some(csv) = &sf.csv else { return };
        let out = csv.sheet.serialize();
        if let Err(e) = std::fs::write(&sf.path, &out) {
            self.say(format!("save failed: {e}"));
            return;
        }
        self.explorer.saved_text(&sf.path, &out);
        sf.preview = Some(Ok(crate::explorer::Preview::Text(crate::explorer::Text {
            contents: out,
            truncated: false,
        })));
        sf.layout = None;
        self.say(msg.to_string());
    }

    fn side_file_csv_commit(&mut self, step: isize) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let Some(csv) = &mut sf.csv else { return };
        let Some(ed) = csv.editing.take() else { return };
        if let Some(row) = csv.sheet.rows.get_mut(ed.row) && ed.col < row.len() {
            row[ed.col] = ed.text;
        }
        let rows = csv.sheet.rows.len();
        let cols = csv.sheet.col_count();
        let mut next_open = None;
        if step != 0 && rows > 0 && cols > 0 {
            let total = rows * cols;
            let cur = ed.row * cols + ed.col;
            let next = if step > 0 { (cur + 1) % total } else { (cur + total - 1) % total };
            let nr = next / cols;
            let nc = next % cols;
            csv.sel_row = nr;
            csv.sel_col = nc;
            let val = csv.sheet.rows[nr][nc].clone();
            let cursor = val.len();
            next_open = Some(CellEdit { row: nr, col: nc, text: val, cursor });
        }
        let name = sf.path.file_name().and_then(|n| n.to_str()).unwrap_or("csv").to_string();
        self.side_file_write_csv(&format!("saved {name}"));
        if let Some(sf) = self.side_file.as_mut() && let Some(csv) = &mut sf.csv {
            csv.editing = next_open;
        }
    }

    fn side_file_add_row(&mut self) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let truncated = matches!(&sf.preview, Some(Ok(crate::explorer::Preview::Text(t))) if t.truncated);
        if truncated {
            return self.say("file is over 256 KB preview limit · read-only");
        }
        let Some(csv) = &mut sf.csv else { return };
        let cols = csv.sheet.col_count().max(1);
        csv.sheet.rows.push(vec![String::new(); cols]);
        let r = csv.sheet.rows.len() - 1;
        csv.sel_row = r;
        csv.sel_col = 0;
        csv.confirm_del = None;
        csv.editing = Some(CellEdit { row: r, col: 0, text: String::new(), cursor: 0 });
        self.side_file_write_csv("added row");
    }

    fn side_file_del_row(&mut self) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let truncated = matches!(&sf.preview, Some(Ok(crate::explorer::Preview::Text(t))) if t.truncated);
        if truncated {
            return self.say("file is over 256 KB preview limit · read-only");
        }
        let Some(csv) = &mut sf.csv else { return };
        if csv.sheet.rows.len() <= 1 || csv.sel_row == 0 {
            return self.say("cannot delete header row");
        }
        if csv.confirm_del != Some(csv.sel_row) {
            let row_num = csv.sel_row;
            csv.confirm_del = Some(row_num);
            return self.say(format!("press − row again to delete row {row_num}"));
        }
        let r = csv.sel_row;
        csv.confirm_del = None;
        csv.editing = None;
        csv.sheet.rows.remove(r);
        csv.sel_row = r.min(csv.sheet.rows.len().saturating_sub(1));
        self.side_file_write_csv(&format!("deleted row {r}"));
    }

    fn side_file_paste(&mut self, s: &str) {
        let Some(sf) = self.side_file.as_mut() else { return };
        if let Some(csv) = &mut sf.csv && let Some(ed) = &mut csv.editing {
            let clean = s.replace(['\r', '\n'], " ");
            let at = floor_char(&ed.text, ed.cursor.min(ed.text.len()));
            ed.text.insert_str(at, &clean);
            ed.cursor = at + clean.len();
            return;
        }
        if let Some(edit) = &mut sf.edit {
            let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
            let mut parts = normalized.split('\n');
            if let Some(first) = parts.next() {
                let at = floor_char(&edit.lines[edit.row], edit.col);
                let tail = edit.lines[edit.row][at..].to_string();
                edit.lines[edit.row].truncate(at);
                edit.lines[edit.row].push_str(first);
                let rest: Vec<&str> = parts.collect();
                if rest.is_empty() {
                    edit.col = edit.lines[edit.row].len();
                    edit.lines[edit.row].push_str(&tail);
                } else {
                    for (idx, part) in rest.iter().enumerate() {
                        edit.row += 1;
                        let mut line = (*part).to_string();
                        let col = line.len();
                        if idx + 1 == rest.len() {
                            line.push_str(&tail);
                            edit.col = col;
                        }
                        edit.lines.insert(edit.row, line);
                    }
                }
                sf.dirty = true;
                sf.discard_armed = false;
            }
        }
    }

    fn side_file_key(&mut self, k: KeyEvent) -> bool {
        if !matches!(self.view, View::File) {
            return false;
        }
        let Some(sf) = self.side_file.as_mut() else { return false };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let sup = k.modifiers.contains(KeyModifiers::SUPER);

        if let Some(csv) = &mut sf.csv && !sf.raw_mode && csv.editing.is_some() {
            if ctrl || alt || sup {
                return false;
            }
            match k.code {
                KeyCode::Esc => {
                    csv.editing = None;
                    return true;
                }
                KeyCode::Enter => {
                    self.side_file_csv_commit(0);
                    return true;
                }
                KeyCode::Tab => {
                    self.side_file_csv_commit(1);
                    return true;
                }
                KeyCode::BackTab => {
                    self.side_file_csv_commit(-1);
                    return true;
                }
                KeyCode::Left => {
                    let ed = csv.editing.as_mut().unwrap();
                    let at = floor_char(&ed.text, ed.cursor.min(ed.text.len()));
                    if let Some(prev) = ed.text[..at].chars().next_back() {
                        ed.cursor = at - prev.len_utf8();
                    }
                    return true;
                }
                KeyCode::Right => {
                    let ed = csv.editing.as_mut().unwrap();
                    let at = floor_char(&ed.text, ed.cursor.min(ed.text.len()));
                    if let Some(next) = ed.text[at..].chars().next() {
                        ed.cursor = at + next.len_utf8();
                    }
                    return true;
                }
                KeyCode::Home => {
                    csv.editing.as_mut().unwrap().cursor = 0;
                    return true;
                }
                KeyCode::End => {
                    let ed = csv.editing.as_mut().unwrap();
                    ed.cursor = ed.text.len();
                    return true;
                }
                KeyCode::Backspace => {
                    let ed = csv.editing.as_mut().unwrap();
                    let at = floor_char(&ed.text, ed.cursor.min(ed.text.len()));
                    if let Some(prev) = ed.text[..at].chars().next_back() {
                        let from = at - prev.len_utf8();
                        ed.text.replace_range(from..at, "");
                        ed.cursor = from;
                    }
                    return true;
                }
                KeyCode::Delete => {
                    let ed = csv.editing.as_mut().unwrap();
                    let at = floor_char(&ed.text, ed.cursor.min(ed.text.len()));
                    if let Some(next) = ed.text[at..].chars().next() {
                        ed.text.replace_range(at..at + next.len_utf8(), "");
                    }
                    return true;
                }
                KeyCode::Char(c) => {
                    let ed = csv.editing.as_mut().unwrap();
                    let at = floor_char(&ed.text, ed.cursor.min(ed.text.len()));
                    ed.text.insert(at, c);
                    ed.cursor = at + c.len_utf8();
                    return true;
                }
                _ => return true,
            }
        }

        if let Some(edit) = &mut sf.edit {
            if (ctrl || sup) && matches!(k.code, KeyCode::Char('s' | 'S')) {
                self.side_file_save_text();
                return true;
            }
            if ctrl || alt || sup {
                return false;
            }
            match k.code {
                KeyCode::Esc => {
                    if !sf.dirty || sf.discard_armed {
                        sf.edit = None;
                        sf.dirty = false;
                        sf.discard_armed = false;
                    } else {
                        sf.discard_armed = true;
                        self.say("unsaved changes · ctrl-s saves · esc again discards");
                    }
                    return true;
                }
                KeyCode::Up => {
                    edit.row = edit.row.saturating_sub(1);
                    edit.col = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    return true;
                }
                KeyCode::Down => {
                    edit.row = (edit.row + 1).min(edit.lines.len().saturating_sub(1));
                    edit.col = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    return true;
                }
                KeyCode::Left => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    if let Some(prev) = edit.lines[edit.row][..at].chars().next_back() {
                        edit.col = at - prev.len_utf8();
                    } else if edit.row > 0 {
                        edit.row -= 1;
                        edit.col = edit.lines[edit.row].len();
                    }
                    return true;
                }
                KeyCode::Right => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    if let Some(next) = edit.lines[edit.row][at..].chars().next() {
                        edit.col = at + next.len_utf8();
                    } else if edit.row + 1 < edit.lines.len() {
                        edit.row += 1;
                        edit.col = 0;
                    }
                    return true;
                }
                KeyCode::Home => {
                    edit.col = 0;
                    return true;
                }
                KeyCode::End => {
                    edit.col = edit.lines[edit.row].len();
                    return true;
                }
                KeyCode::PageUp => {
                    let page = sf.area.map_or(10, |r| r.height.saturating_sub(2).max(1)) as usize;
                    edit.row = edit.row.saturating_sub(page);
                    edit.col = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    return true;
                }
                KeyCode::PageDown => {
                    let page = sf.area.map_or(10, |r| r.height.saturating_sub(2).max(1)) as usize;
                    edit.row = (edit.row + page).min(edit.lines.len().saturating_sub(1));
                    edit.col = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    return true;
                }
                KeyCode::Enter => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    let tail = edit.lines[edit.row].split_off(at);
                    edit.row += 1;
                    edit.lines.insert(edit.row, tail);
                    edit.col = 0;
                    sf.dirty = true;
                    sf.discard_armed = false;
                    return true;
                }
                KeyCode::Tab => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    edit.lines[edit.row].insert_str(at, "  ");
                    edit.col = at + 2;
                    sf.dirty = true;
                    sf.discard_armed = false;
                    return true;
                }
                KeyCode::Backspace => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    if let Some(prev) = edit.lines[edit.row][..at].chars().next_back() {
                        let from = at - prev.len_utf8();
                        edit.lines[edit.row].replace_range(from..at, "");
                        edit.col = from;
                        sf.dirty = true;
                        sf.discard_armed = false;
                    } else if edit.row > 0 {
                        let cur = edit.lines.remove(edit.row);
                        edit.row -= 1;
                        edit.col = edit.lines[edit.row].len();
                        edit.lines[edit.row].push_str(&cur);
                        sf.dirty = true;
                        sf.discard_armed = false;
                    }
                    return true;
                }
                KeyCode::Delete => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    if let Some(next) = edit.lines[edit.row][at..].chars().next() {
                        edit.lines[edit.row].replace_range(at..at + next.len_utf8(), "");
                        sf.dirty = true;
                        sf.discard_armed = false;
                    } else if edit.row + 1 < edit.lines.len() {
                        let next = edit.lines.remove(edit.row + 1);
                        edit.lines[edit.row].push_str(&next);
                        sf.dirty = true;
                        sf.discard_armed = false;
                    }
                    return true;
                }
                KeyCode::Char(c) => {
                    let at = floor_char(&edit.lines[edit.row], edit.col.min(edit.lines[edit.row].len()));
                    edit.lines[edit.row].insert(at, c);
                    edit.col = at + c.len_utf8();
                    sf.dirty = true;
                    sf.discard_armed = false;
                    return true;
                }
                _ => return true,
            }
        }

        if ctrl && !alt && !sup {
            match k.code {
                KeyCode::Char('e' | 'E') => {
                    self.side_file_enter_edit();
                    return true;
                }
                KeyCode::Char('r' | 'R') if sf.csv.is_some() => {
                    sf.raw_mode = !sf.raw_mode;
                    return true;
                }
                KeyCode::Char('+' | '=') if sf.preview_is_pdf() => {
                    self.side_file_zoom(1);
                    return true;
                }
                KeyCode::Char('-' | '_') if sf.preview_is_pdf() => {
                    self.side_file_zoom(-1);
                    return true;
                }
                KeyCode::Char('0') if sf.preview_is_pdf() => {
                    self.side_file_zoom(0);
                    return true;
                }
                _ => return false,
            }
        }

        if k.code == KeyCode::Esc && k.modifiers.is_empty() && sf.from_files && sf.full
            && !sf.csv.as_ref().is_some_and(|csv| csv.confirm_del.is_some())
        {
            self.open_files();
            return true;
        }
        if !self.input.is_empty() && !sf.full || ctrl || alt || sup {
            return false;
        }
        let page = sf.area.map_or(self.body_h, |r| r.height).saturating_sub(3).max(1) as usize;
        let full = sf.full;
        if let Some(play) = sf.video_mut() {
            match k.code {
                KeyCode::Char(' ') => {
                    play.toggle_pause();
                    return true;
                }
                KeyCode::Left | KeyCode::Right => {
                    play.seek_by(if k.code == KeyCode::Left { -5.0 } else { 5.0 });
                    return true;
                }
                _ => {}
            }
        }
        if sf.preview_is_pdf() {
            let step_y = 2usize;
            let step_x = 4usize;
            let zoomed_wide = sf.pdf_zoom > 1.01 || sf.pdf_max_pan.0 > 0;
            match k.code {
                KeyCode::Char('+' | '=') => {
                    self.side_file_zoom(1);
                    return true;
                }
                KeyCode::Char('-' | '_') => {
                    self.side_file_zoom(-1);
                    return true;
                }
                KeyCode::Char('0') => {
                    self.side_file_zoom(0);
                    return true;
                }
                KeyCode::Char('[') | KeyCode::Char('p') => {
                    self.side_file_pdf_page(-1);
                    return true;
                }
                KeyCode::Char(']') | KeyCode::Char('n') => {
                    self.side_file_pdf_page(1);
                    return true;
                }
                KeyCode::Left if !zoomed_wide => {
                    self.side_file_pdf_page(-1);
                    return true;
                }
                KeyCode::Right if !zoomed_wide => {
                    self.side_file_pdf_page(1);
                    return true;
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    sf.pan_x = sf.pan_x.saturating_sub(step_x);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    sf.pan_x = (sf.pan_x + step_x).min(sf.pdf_max_pan.0);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    sf.scroll = sf.scroll.saturating_sub(step_y);
                    self.spawn_side_file_pdf_prefetch();
                    return true;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    sf.scroll = (sf.scroll + step_y).min(sf.pdf_max_pan.1);
                    self.spawn_side_file_pdf_prefetch();
                    return true;
                }
                KeyCode::PageUp => {
                    sf.scroll = sf.scroll.saturating_sub(page);
                    self.spawn_side_file_pdf_prefetch();
                    return true;
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    sf.scroll = (sf.scroll + page).min(sf.pdf_max_pan.1);
                    self.spawn_side_file_pdf_prefetch();
                    return true;
                }
                KeyCode::Home => {
                    sf.scroll = 0;
                    sf.pan_x = 0;
                    self.spawn_side_file_pdf_prefetch();
                    return true;
                }
                KeyCode::End => {
                    sf.scroll = sf.pdf_max_pan.1;
                    self.spawn_side_file_pdf_prefetch();
                    return true;
                }
                _ => {}
            }
        }
        if !sf.raw_mode && let Some(csv) = &mut sf.csv {
            let rows = csv.sheet.rows.len();
            let cols = csv.sheet.col_count().max(1);
            match k.code {
                KeyCode::Up => {
                    csv.confirm_del = None;
                    csv.sel_row = csv.sel_row.saturating_sub(1);
                    return true;
                }
                KeyCode::Down => {
                    csv.confirm_del = None;
                    if rows > 0 {
                        csv.sel_row = (csv.sel_row + 1).min(rows - 1);
                    }
                    return true;
                }
                KeyCode::Left | KeyCode::BackTab => {
                    csv.confirm_del = None;
                    csv.sel_col = csv.sel_col.saturating_sub(1);
                    return true;
                }
                KeyCode::Right | KeyCode::Tab => {
                    csv.confirm_del = None;
                    csv.sel_col = (csv.sel_col + 1).min(cols - 1);
                    return true;
                }
                KeyCode::PageUp => {
                    csv.confirm_del = None;
                    csv.sel_row = csv.sel_row.saturating_sub(page);
                    return true;
                }
                KeyCode::PageDown => {
                    csv.confirm_del = None;
                    if rows > 0 {
                        csv.sel_row = (csv.sel_row + page).min(rows - 1);
                    }
                    return true;
                }
                KeyCode::Home => {
                    csv.confirm_del = None;
                    csv.sel_row = usize::from(rows > 1);
                    csv.sel_col = 0;
                    return true;
                }
                KeyCode::End => {
                    csv.confirm_del = None;
                    csv.sel_row = rows.saturating_sub(1);
                    return true;
                }
                KeyCode::Enter => {
                    self.side_file_enter_edit();
                    return true;
                }
                KeyCode::Delete => {
                    self.side_file_del_row();
                    return true;
                }
                KeyCode::Char('e') if full => {
                    self.side_file_enter_edit();
                    return true;
                }
                KeyCode::Char('w') if full => {
                    sf.csv_wrap = !sf.csv_wrap;
                    return true;
                }
                KeyCode::Char('r') if full => {
                    sf.raw_mode = !sf.raw_mode;
                    return true;
                }
                KeyCode::Char('+') if full => {
                    self.side_file_add_row();
                    return true;
                }
                KeyCode::Esc => {
                    if csv.confirm_del.take().is_none() {
                        self.toggle_dock();
                    }
                    return true;
                }
                _ => return false,
            }
        }
        let is_pdf = matches!(&sf.preview, Some(Ok(crate::explorer::Preview::Pdf { .. })));
        let needs_pdf_engine = matches!(&sf.preview, Some(Ok(crate::explorer::Preview::PdfNeedsEngine { installing: false })));
        match k.code {
            KeyCode::Up => sf.scroll = sf.scroll.saturating_sub(1),
            KeyCode::Down => sf.scroll += 1,
            KeyCode::PageUp => sf.scroll = sf.scroll.saturating_sub(page),
            KeyCode::PageDown | KeyCode::Char(' ') => sf.scroll += page,
            KeyCode::Home => sf.scroll = 0,
            KeyCode::End => sf.scroll = usize::MAX / 2,
            KeyCode::Left | KeyCode::Char('[') | KeyCode::Char('p') if is_pdf => self.side_file_pdf_page(-1),
            KeyCode::Right | KeyCode::Char(']') | KeyCode::Char('n') if is_pdf => self.side_file_pdf_page(1),
            KeyCode::Enter if needs_pdf_engine => self.side_file_install_pdf(),
            KeyCode::Enter => self.side_file_enter_edit(),
            KeyCode::Char('e') if full => self.side_file_enter_edit(),
            KeyCode::Char('r') if full && sf.csv.is_some() => sf.raw_mode = !sf.raw_mode,
            KeyCode::Char('w') if full && sf.csv.is_some() => sf.csv_wrap = !sf.csv_wrap,
            KeyCode::Esc => self.toggle_dock(),
            _ => return false,
        }
        true
    }

    fn side_file_zoom(&mut self, delta: i8) {
        const ZOOMS: &[f32] = &[0.25, 0.35, 0.5, 0.67, 0.75, 1.0, 1.25, 1.5, 2.0, 2.5, 3.0, 4.0];
        let Some(sf) = self.side_file.as_mut() else { return };
        if !sf.preview_is_pdf() {
            return;
        }
        let old = sf.pdf_zoom;
        let next = if delta == 0 {
            1.0
        } else if delta > 0 {
            ZOOMS.iter().copied().find(|&z| z > old + 0.01).unwrap_or(4.0)
        } else {
            ZOOMS.iter().copied().rfind(|&z| z < old - 0.01).unwrap_or(0.25)
        };
        if (next - old).abs() < 0.001 {
            return;
        }
        let is_book = matches!(&sf.preview, Some(Ok(crate::explorer::Preview::PdfDoc(_))));
        sf.pdf_zoom = next;
        if let Some(area) = sf.area {
            let ratio = next / old.max(0.1);
            let vw = area.width as f32;
            let vh = area.height as f32;
            if next <= 1.01 {
                sf.pan_x = 0;
                if is_book {
                    let cy = (sf.scroll as f32 + vh * 0.5) * ratio - vh * 0.5;
                    sf.scroll = cy.max(0.0).round() as usize;
                } else {
                    sf.scroll = 0;
                }
            } else {
                let cx = (sf.pan_x as f32 + vw * 0.5) * ratio - vw * 0.5;
                let cy = (sf.scroll as f32 + vh * 0.5) * ratio - vh * 0.5;
                sf.pan_x = cx.max(0.0).round() as usize;
                sf.scroll = cy.max(0.0).round() as usize;
            }
            sf.shown_pan_x = sf.pan_x as f32;
            sf.shown_scroll = sf.scroll as f32;
        } else if next <= 1.01 {
            sf.pan_x = 0;
            sf.shown_pan_x = 0.0;
            if !is_book {
                sf.scroll = 0;
                sf.shown_scroll = 0.0;
            }
        }
    }

    pub fn spawn_side_file_pdf_prefetch(&mut self) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let Some(Ok(crate::explorer::Preview::PdfDoc(book))) = &mut sf.preview else { return };
        if !book.loading.is_empty() {
            return;
        }
        let pages = book.missing_around(book.current_page, 24);
        if pages.is_empty() {
            return;
        }
        for &p in &pages {
            book.loading.insert(p);
        }
        let path = sf.path.clone();
        let serial = sf.serial;
        let out = self.out.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::spawn_blocking(move || {
                crate::docpdf::render_pages_batch(&path, &pages, |page, res| {
                    let _ = out.send(Msg::SideFilePdfPage {
                        serial,
                        page,
                        result: res.map(crate::explorer::Picture::new),
                    });
                });
            });
        } else {
            crate::docpdf::render_pages_batch(&path, &pages, |page, res| {
                let _ = out.send(Msg::SideFilePdfPage {
                    serial,
                    page,
                    result: res.map(crate::explorer::Picture::new),
                });
            });
        }
    }

    fn side_file_pdf_page(&mut self, delta: isize) {
        let Some(sf) = self.side_file.as_mut() else { return };
        if let Some(Ok(crate::explorer::Preview::PdfDoc(book))) = &mut sf.preview {
            let pages = book.pages();
            if pages == 0 {
                return;
            }
            let target = book.current_page.saturating_add_signed(delta).min(pages - 1);
            if let Some(area) = sf.area {
                let (layout, total_h, _) = book.layout(area.width, area.height, sf.pdf_zoom);
                if let Some(&(y_start, _, _)) = layout.get(target) {
                    sf.scroll = y_start.min(total_h.saturating_sub(area.height as usize));
                }
            }
            book.current_page = target;
            self.spawn_side_file_pdf_prefetch();
            return;
        }
        let Some(Ok(crate::explorer::Preview::Pdf { index, pages, .. })) = &sf.preview else { return };
        let page = index.saturating_add_signed(delta).min(pages.saturating_sub(1));
        if page != *index {
            let path = sf.path.clone();
            sf.preview = None;
            sf.scroll = 0;
            sf.shown_scroll = 0.0;
            sf.pan_x = 0;
            sf.shown_pan_x = 0.0;
            sf.pdf_max_pan = (0, 0);
            self.side_file_serial += 1;
            let serial = self.side_file_serial;
            sf.serial = serial;
            self.spawn_side_file_load(serial, path, page);
        }
    }

    fn side_file_install_pdf(&mut self) {
        let Some(sf) = self.side_file.as_mut() else { return };
        let Some(Ok(crate::explorer::Preview::PdfNeedsEngine { installing: false })) = sf.preview else { return };
        sf.preview = Some(Ok(crate::explorer::Preview::PdfNeedsEngine { installing: true }));
        let path = sf.path.clone();
        let serial = sf.serial;
        let out = self.out.clone();
        let under = match self.pal.ground {
            ratatui::style::Color::Rgb(r, g, b) => [r, g, b],
            _ => [255; 3],
        };
        tokio::task::spawn_blocking(move || {
            let result = crate::pdfium::install().and_then(|_| crate::explorer::read_side_file_preview(&path, 0, under));
            let _ = out.send(Msg::SideFile(serial, result));
        });
    }

    fn files_key(&mut self, k: KeyEvent) -> bool {
        if !matches!(self.view, View::Files) {
            return false;
        }
        if matches!(k.modifiers, KeyModifiers::CONTROL | KeyModifiers::SUPER) {
            match k.code {
                KeyCode::Char('c') => {
                    if let Some(path) = self.explorer.selected.clone() {
                        self.file_transfer(crate::file_transfer::Request::Copy(path));
                    } else {
                        self.say("Select a file to copy");
                    }
                    return true;
                }
                KeyCode::Char('v') => {
                    self.paste_files(self.paste_dir(self.explorer.selected.as_deref()), None);
                    return true;
                }
                _ => {}
            }
        }
        if k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return false;
        }
        if k.code == KeyCode::Esc {
            if self.explorer.preview_path.is_some() {
                self.explorer.close_preview();
            } else {
                self.select_workspace_tab(WorkspaceTab::Chat);
            }
            return true;
        }
        if matches!(k.code, KeyCode::Left | KeyCode::Right)
            && self.explorer.preview_path.as_deref().and_then(crate::doc::kind_of) == Some(crate::doc::Kind::Pdf)
        {
            self.explorer.pdf_page(if k.code == KeyCode::Left { -1 } else { 1 }, &self.out);
            return true;
        }
        if let Some(play) = self.explorer.video_mut() {
            match k.code {
                KeyCode::Char(' ') => {
                    play.toggle_pause();
                    return true;
                }
                KeyCode::Char('r') => {
                    play.seek_to(0.0);
                    return true;
                }
                KeyCode::Char('l') => {
                    play.toggle_loop();
                    return true;
                }
                KeyCode::Left | KeyCode::Right => {
                    play.seek_by(if k.code == KeyCode::Left { -5.0 } else { 5.0 });
                    return true;
                }
                _ => {}
            }
        }
        if matches!(k.code, KeyCode::PageUp | KeyCode::PageDown) {
            let page = self.explorer.preview_area.or(self.explorer.tree_area).map_or(1, |r| r.height.max(1));
            let scroll = if self.explorer.preview_path.is_some() { &mut self.explorer.preview_top } else { &mut self.explorer.top };
            let delta = if k.code == KeyCode::PageUp { -(page as isize) } else { page as isize };
            *scroll = scroll.saturating_add_signed(delta);
            return true;
        }
        let rows = self.explorer.rows();
        let current = rows.iter().position(|(e, _)| self.explorer.selected.as_ref() == Some(&e.path));
        let last = rows.len().saturating_sub(1);
        let index = current.unwrap_or(0);
        match k.code {
            KeyCode::Enter | KeyCode::Right => {
                if let Some((entry, _)) = rows.get(index) {
                    let path = entry.path.clone();
                    if k.code == KeyCode::Enter && entry.kind == crate::explorer::Kind::File {
                        self.open_file_mode(path, None, true);
                        return true;
                    } else if k.code == KeyCode::Enter || !self.explorer.expanded.contains(&path) {
                        self.open_file_preview(path);
                    } else if rows.get(index + 1).is_some_and(|(_, depth)| *depth > rows[index].1) {
                        self.explorer.selected = Some(rows[index + 1].0.path.clone());
                    }
                }
            }
            KeyCode::Left => {
                if let Some(path) = self.explorer.selected.clone() {
                    if !self.explorer.expanded.remove(&path) {
                        self.explorer.selected = path.parent().filter(|p| *p != self.explorer.root).map(Path::to_path_buf);
                    }
                }
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                let next = match k.code {
                    KeyCode::Up => index.saturating_sub(1),
                    KeyCode::Down if current.is_some() => (index + 1).min(last),
                    KeyCode::End => last,
                    _ => 0,
                };
                self.explorer.selected = rows.get(next).map(|(e, _)| e.path.clone());
            }
            _ => return false,
        }
        if let Some(index) = self.explorer.rows().iter().position(|(e, _)| self.explorer.selected.as_ref() == Some(&e.path)) {
            let height = self.explorer.tree_area.map_or(1, |r| r.height.max(1)) as usize;
            self.explorer.top = self.explorer.top.clamp((index + 1).saturating_sub(height), index);
        }
        true
    }

    /// The Docs panel: the project's documents, then a reader.
    pub fn open_docs(&mut self) {
        self.launcher = false;
        if !matches!(self.view, View::Docs { .. }) {
            self.view = View::Docs { sel: 0, scroll: 0 };
        }
        self.note_dock(DockTab::Docs);
        let root = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        if root != self.docs.root {
            self.docs.open = None;
            self.docs.entries = None;
        }
        self.docs.root = root.clone();
        let out = self.out.clone();
        std::thread::spawn(move || {
            let list = crate::doc::scan(&root);
            let _ = out.send(Msg::DocList(root, list));
        });
    }

    /// Read `path` into the Docs panel, at 1-based `page`.
    pub fn open_doc(&mut self, path: PathBuf, page: Option<usize>) {
        if !matches!(self.view, View::Docs { .. }) {
            self.open_docs();
        }
        self.docs.serial += 1;
        let serial = self.docs.serial;
        self.docs.live.store(serial, std::sync::atomic::Ordering::Relaxed);
        let rel = path.strip_prefix(&self.docs.root).map(|r| r.display().to_string()).unwrap_or_else(|_| path.display().to_string());
        self.docs.open = Some(OpenDoc { path: path.clone(), rel, title: String::new(), total: None, pages: Vec::new(), err: None, scroll: 0, at_page: page.map(|p| p.saturating_sub(1)), cache: None, figs: Default::default(), needs_engine: false, installing: false });
        let out = self.out.clone();
        let live = self.docs.live.clone();
        // A newer document stops this one's loader at its next page.
        let under = match self.pal.ground {
            ratatui::style::Color::Rgb(r, g, b) => [r, g, b],
            _ => [0, 0, 0],
        };
        crate::doc::load(path, under, move |l| live.load(std::sync::atomic::Ordering::Relaxed) == serial && out.send(Msg::Doc(serial, l)).is_ok());
    }

    fn docs_key(&mut self, k: KeyEvent) -> bool {
        if !matches!(self.view, View::Docs { .. }) || !self.input.is_empty() || k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return false;
        }
        let page = self.body_h.saturating_sub(3).max(1) as isize;
        if let Some(o) = self.docs.open.as_mut().filter(|o| o.needs_engine && k.code == KeyCode::Enter) {
            // The person said yes: fetch PDFium once, then the document opens.
            if !o.installing {
                o.installing = true;
                o.err = None;
                let (out, serial) = (self.out.clone(), self.docs.serial);
                crate::doc::install_engine(move |l| out.send(Msg::Doc(serial, l)).is_ok());
            }
            return true;
        }
        if let Some(o) = &mut self.docs.open {
            let now = o.cache.as_ref().map_or(0, |c| c.3.iter().rposition(|&s| s <= o.scroll).unwrap_or(0));
            match k.code {
                KeyCode::Up => o.scroll = o.scroll.saturating_sub(1),
                KeyCode::Down => o.scroll += 1,
                KeyCode::PageUp => o.scroll = (o.scroll as isize - page).max(0) as usize,
                KeyCode::PageDown | KeyCode::Char(' ') => o.scroll += page as usize,
                KeyCode::Home => o.scroll = 0,
                KeyCode::End => o.scroll = usize::MAX / 2,
                KeyCode::Left => o.at_page = Some(now.saturating_sub(1)),
                KeyCode::Right => o.at_page = Some(now + 1),
                KeyCode::Esc => {
                    self.docs.open = None;
                    self.docs.live.store(0, std::sync::atomic::Ordering::Relaxed);
                }
                _ => return false,
            }
            return true;
        }
        let n = self.docs.entries.as_ref().map_or(0, |l| l.len());
        let View::Docs { sel, .. } = &mut self.view else { return false };
        match k.code {
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(n.saturating_sub(1)),
            KeyCode::PageUp => *sel = sel.saturating_sub(page as usize),
            KeyCode::PageDown => *sel = (*sel + page as usize).min(n.saturating_sub(1)),
            KeyCode::Home => *sel = 0,
            KeyCode::End => *sel = n.saturating_sub(1),
            KeyCode::Enter => {
                let k = *sel;
                if let Some(e) = self.docs.entries.as_ref().and_then(|l| l.get(k)) {
                    let path = e.path.clone();
                    self.open_doc(path, None);
                }
            }
            KeyCode::Esc => self.view = View::Chat,
            _ => return false,
        }
        true
    }

    pub fn open_todo(&mut self) {
        self.launcher = false;
        if !matches!(self.view, View::Todo { .. }) {
            self.view = View::Todo { all: false, sel: 0, scroll: 0 };
            self.todo_box = true;
            self.todo_input.clear();
            self.todo_cur = 0;
            self.todo_edit = None;
        }
        self.reload_todos();
        self.note_dock(DockTab::Todo);
    }

    /// Add a todo; `text @ 10m` (or `@3pm`, `@tomorrow 9:00`) also sets a reminder.
    fn add_todo(&mut self, text: &str) {
        let off = crate::usage::utc_offset();
        let now = crate::todo::now();
        let (body, due) = match text.rsplit_once(" @") {
            Some((b, w)) => match crate::todo::parse_when(w, now, off) {
                Some(d) => (b.trim().to_string(), Some(d)),
                None => {
                    self.say(format!("can't read the time {:?}; try 10m, 2h, 15:30, 3pm, tomorrow 9:00", w.trim()));
                    return;
                }
            },
            None => (text.trim().to_string(), None),
        };
        if body.is_empty() {
            return;
        }
        let project = self.todo_project();
        let Some(db) = &self.todo_db else { return };
        if crate::todo::add(db, &project, &body, due).is_ok() {
            self.say(match due {
                Some(d) => format!("added · rings {}", crate::todo::when_label(d, now, off)),
                None => "added to the todo".to_string(),
            });
            self.reload_todos();
        }
    }

    /// `(body, due, dated)`. `dated` is set when the text named a time with `@`.
    fn split_todo(&mut self, text: &str) -> Option<(String, Option<i64>, bool)> {
        let off = crate::usage::utc_offset();
        let now = crate::todo::now();
        match text.rsplit_once(" @") {
            Some((b, w)) => match crate::todo::parse_when(w, now, off) {
                Some(d) => Some((b.trim().to_string(), Some(d), true)),
                None => {
                    self.say(format!("can't read the time {:?}; try 10m, 2h, 15:30, 3pm, tomorrow 9:00", w.trim()));
                    None
                }
            },
            None => Some((text.trim().to_string(), None, false)),
        }
    }

    fn begin_todo_edit(&mut self, id: i64) {
        let Some(text) = self.todos.iter().find(|t| t.id == id).map(|t| t.text.clone()) else { return };
        self.todo_input = text;
        self.todo_cur = self.todo_input.len();
        self.todo_edit = Some(id);
        self.todo_box = true;
        let rows = self.todo_rows();
        if let Some(n) = rows.iter().position(|&k| self.todos[k].id == id) {
            if let View::Todo { sel, .. } = &mut self.view {
                *sel = n;
            }
        }
    }

    /// Enter in the todo box: add, or save the row being edited. The room composer is left alone.
    fn commit_todo_box(&mut self) {
        let raw = self.todo_input.trim().to_string();
        if raw.is_empty() {
            return;
        }
        let editing = self.todo_edit;
        let Some((body, due, dated)) = self.split_todo(&raw) else { return };
        if body.is_empty() {
            return;
        }
        let project = self.todo_project();
        let Some(db) = &self.todo_db else { return };
        if let Some(id) = editing {
            let due = if dated { due } else { self.todos.iter().find(|t| t.id == id).and_then(|t| t.due) };
            if crate::todo::edit(db, id, &body, due).is_ok() {
                self.say("updated");
                self.todo_input.clear();
                self.todo_cur = 0;
                self.todo_edit = None;
                self.reload_todos();
            }
        } else if crate::todo::add(db, &project, &body, due).is_ok() {
            self.say(if due.is_some() { "added to the todo, with a reminder".to_string() } else { "added to the todo".to_string() });
            self.todo_input.clear();
            self.todo_cur = 0;
            self.reload_todos();
        }
    }

    fn todo_insert(&mut self, s: &str) {
        let s = s.replace(['\r', '\n'], " ");
        if s.is_empty() {
            return;
        }
        let at = floor_char(&self.todo_input, self.todo_cur.min(self.todo_input.len()));
        self.todo_input.insert_str(at, &s);
        self.todo_cur = at + s.len();
    }

    fn nudge_todo(&mut self, d: isize) {
        let rows = self.todo_rows();
        let View::Todo { sel, .. } = &mut self.view else { return };
        if d < 0 {
            *sel = sel.saturating_sub(1);
        } else {
            *sel = (*sel + 1).min(rows.len().saturating_sub(1));
        }
    }

    /// `/remind <when> <text>`: the longest leading words that read as a time.
    fn remind(&mut self, rest: &str) {
        let off = crate::usage::utc_offset();
        let now = crate::todo::now();
        let words: Vec<&str> = rest.split_whitespace().collect();
        let hit = (1..=words.len().min(3)).rev().find_map(|n| {
            let w = words[..n].join(" ");
            crate::todo::parse_when(&w, now, off).map(|d| (n, d))
        });
        match hit {
            Some((n, due)) if n < words.len() => {
                let text = words[n..].join(" ");
                let w = words[..n].join(" ");
                self.add_todo(&format!("{text} @{w}"));
                let _ = due;
            }
            _ => self.say("usage: /remind 10m|15:30|3pm|tomorrow 9:00 <what>"),
        }
    }

    pub fn toggle_todo(&mut self, id: i64) {
        let done = self.todos.iter().find(|t| t.id == id).map(|t| !t.done);
        if let (Some(done), Some(db)) = (done, &self.todo_db) {
            let _ = crate::todo::set_done(db, id, done);
            self.ringing.retain(|r| *r != id);
            self.reload_todos();
        }
    }

    pub fn delete_todo(&mut self, id: i64) {
        if let Some(db) = &self.todo_db {
            let _ = crate::todo::delete(db, id);
            self.ringing.retain(|r| *r != id);
            self.reload_todos();
        }
    }

    /// When the next reminder rings (unix seconds).
    pub fn next_reminder(&self) -> Option<i64> {
        crate::todo::next_due(&self.todos)
    }

    /// Ring every reminder that is due: bell, desktop notification, lit in the list.
    pub fn fire_reminders(&mut self) {
        self.reload_todos();
        let now = crate::todo::now();
        let due: Vec<(i64, String)> = self.todos.iter().filter(|t| !t.done && !t.fired && t.due.is_some_and(|d| d <= now)).map(|t| (t.id, t.text.clone())).collect();
        if due.is_empty() {
            return;
        }
        if let Some(db) = &self.todo_db {
            let _ = crate::todo::mark_fired(db, &due.iter().map(|d| d.0).collect::<Vec<_>>());
        }
        for (id, text) in &due {
            self.ringing.push(*id);
            self.notify.push(text.clone());
        }
        self.say(format!("⏰ {}", due.iter().map(|d| d.1.as_str()).collect::<Vec<_>>().join(" · ")));
        self.reload_todos();
        self.dirty = true;
    }

    fn todo_box_key(&mut self, k: KeyEvent) -> bool {
        if !self.todo_box || !matches!(self.view, View::Todo { .. }) {
            return false;
        }
        if k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return false;
        }
        match k.code {
            KeyCode::Char(c) => self.todo_insert(&c.to_string()),
            KeyCode::Backspace => {
                let at = floor_char(&self.todo_input, self.todo_cur.min(self.todo_input.len()));
                if let Some(prev) = self.todo_input[..at].chars().next_back() {
                    let from = at - prev.len_utf8();
                    self.todo_input.replace_range(from..at, "");
                    self.todo_cur = from;
                }
            }
            KeyCode::Delete => {
                let at = floor_char(&self.todo_input, self.todo_cur.min(self.todo_input.len()));
                if let Some(next) = self.todo_input[at..].chars().next() {
                    self.todo_input.replace_range(at..at + next.len_utf8(), "");
                    self.todo_cur = at;
                }
            }
            KeyCode::Left => {
                let at = floor_char(&self.todo_input, self.todo_cur.min(self.todo_input.len()));
                self.todo_cur = self.todo_input[..at].chars().next_back().map(|c| at - c.len_utf8()).unwrap_or(0);
            }
            KeyCode::Right => {
                let at = floor_char(&self.todo_input, self.todo_cur.min(self.todo_input.len()));
                self.todo_cur = self.todo_input[at..].chars().next().map(|c| at + c.len_utf8()).unwrap_or(at);
            }
            KeyCode::Home => self.todo_cur = 0,
            KeyCode::End => self.todo_cur = self.todo_input.len(),
            KeyCode::Enter => self.commit_todo_box(),
            KeyCode::Up => self.nudge_todo(-1),
            KeyCode::Down => self.nudge_todo(1),
            KeyCode::Esc => {
                if self.todo_edit.is_some() || !self.todo_input.is_empty() {
                    self.todo_input.clear();
                    self.todo_cur = 0;
                    self.todo_edit = None;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }

    fn todo_key(&mut self, k: KeyEvent) -> bool {
        if !matches!(self.view, View::Todo { .. }) || !self.input.is_empty() || k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        let rows = self.todo_rows();
        let View::Todo { all, sel, .. } = &mut self.view else { return false };
        let id = rows.get(*sel).map(|&k| self.todos[k].id);
        match k.code {
            KeyCode::Up => *sel = sel.saturating_sub(1),
            KeyCode::Down => *sel = (*sel + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Tab | KeyCode::BackTab => {
                *all = !*all;
                *sel = 0;
            }
            KeyCode::Char(' ') => {
                if let Some(id) = id {
                    self.toggle_todo(id);
                }
            }
            KeyCode::Char('e') => {
                if let Some(id) = id {
                    self.begin_todo_edit(id);
                }
            }
            KeyCode::Delete | KeyCode::Backspace => {
                if let Some(id) = id {
                    self.delete_todo(id);
                    if let View::Todo { sel, .. } = &mut self.view {
                        *sel = sel.saturating_sub(1).min(rows.len().saturating_sub(2));
                    }
                }
            }
            KeyCode::Esc => self.view = View::Chat,
            _ => return false,
        }
        true
    }

    // ------------------------------------------------------------ loops and goals

    /// `/loop …` or `/goal …` on the focused room; no arguments shows what is running.
    fn start_drive(&mut self, rest: &str, is_loop: bool) {
        let Some(t) = self.focused() else { return self.say("Start a room first") };
        if t.meta.research { return self.say("Research runs one question at a time"); }
        if self.comparisons.contains_key(&t.meta.id) { return self.say("Finish the comparison first"); }
        let i = self.root_of(self.focus);
        let now = crate::todo::now();
        match rest.trim() {
            "" => {
                let s = match &self.threads[i].meta.drive {
                    Some(d) => d.chip(now),
                    None if is_loop => "usage: /loop [10m] [x5] <prompt>; no interval: again right after each turn".into(),
                    None => "usage: /goal [x8] <objective> [check: <command that passes when it is done>]".into(),
                };
                return self.say(s);
            }
            "stop" | "off" => return self.drive_cmd("stop"),
            "pause" => return self.drive_cmd("pause"),
            "resume" => return self.drive_cmd("resume"),
            _ => {}
        }
        let parsed = if is_loop { crate::drive::parse_loop(rest, now) } else { crate::drive::parse_goal(rest) };
        let d = match parsed {
            Ok(d) => d,
            Err(e) => return self.say(e),
        };
        let t = &mut self.threads[i];
        if t.meta.title.starts_with("new ") {
            let what = match &d {
                crate::drive::Drive::Loop { prompt, .. } => format!("↻ {prompt}"),
                crate::drive::Drive::Goal { text, .. } => format!("◎ {text}"),
            };
            t.meta.title = provider::one_line(&what, 40);
        }
        if let Some((_, h)) = self.checks.remove(&t.meta.id) { h.abort(); }
        t.meta.drive = Some(d);
        self.save(i);
        self.set_focus(i);
        if self.threads[i].busy {
            self.say("starts when this turn ends");
        } else {
            self.drive_step(i);
        }
    }

    /// Pause, resume or stop the focused room's loop or goal.
    fn drive_cmd(&mut self, what: &str) {
        if self.threads.is_empty() { return self.say("Start a room first"); }
        let i = self.root_of(self.focus);
        // A check still running belongs to the old state: kill it (its child dies with the task).
        if !matches!(what.trim(), "resume") {
            if let Some((_, h)) = self.checks.remove(&self.threads[i].meta.id) {
                h.abort();
            }
        }
        let Some(d) = self.threads[i].meta.drive.as_mut() else { return self.say("no loop or goal here") };
        match what.trim() {
            "pause" => d.set_paused(true),
            "resume" => {
                if !d.paused() { return; }
                d.set_paused(false);
                if let crate::drive::Drive::Loop { every: Some(e), next, .. } = d {
                    *next = crate::todo::now() + *e as i64;
                }
                if !self.threads[i].busy && matches!(self.threads[i].meta.drive, Some(crate::drive::Drive::Goal { .. } | crate::drive::Drive::Loop { every: None, .. })) {
                    self.drive_step(i);
                }
            }
            _ => {
                self.threads[i].meta.drive = None;
                self.threads[i].push(Block::Notice("stopped the loop/goal".into()));
            }
        }
        self.save(i);
        self.dirty = true;
    }

    /// Send the next prompt of room `i`'s loop or goal.
    fn drive_step(&mut self, i: usize) {
        use crate::drive::{goal_prompt, retry_prompt, Drive};
        let now = crate::todo::now();
        let t = &mut self.threads[i];
        let text = match t.meta.drive.as_mut() {
            Some(Drive::Loop { prompt, every, runs, max, next, paused: false }) => {
                if *runs >= *max {
                    t.meta.drive = None;
                    t.push(Block::Notice("↻ loop finished".into()));
                    self.save(i);
                    return;
                }
                *runs += 1;
                if let Some(e) = every {
                    *next = now + *e as i64;
                }
                prompt.clone()
            }
            Some(Drive::Goal { text, check, turns, status, paused: false, .. }) => {
                let first = *turns == 0;
                *turns += 1;
                *status = "working".into();
                if first { goal_prompt(text, check.as_deref()) } else { retry_prompt(text, check.as_deref(), None) }
            }
            _ => return,
        };
        self.send_prompt(i, text, Vec::new());
    }

    /// A turn ended in a room that may have a loop or goal.
    fn drive_after_turn(&mut self, i: usize, stopped: bool) {
        use crate::drive::Drive;
        let t = &mut self.threads[i];
        let Some(d) = t.meta.drive.as_mut().filter(|d| !d.paused()) else { return };
        if stopped || t.failed {
            d.set_paused(true);
            if let Drive::Goal { status, .. } = d {
                *status = if stopped { "stopped".into() } else { "turn failed".into() };
            }
            t.push(Block::Notice(format!("{}; paused", if stopped { "interrupted" } else { "turn failed" })));
            self.save(i);
            return;
        }
        if matches!(d, Drive::Goal { turns: 0, .. } | Drive::Loop { runs: 0, .. }) {
            self.drive_step(i);
            return;
        }
        match d {
            Drive::Loop { every: None, .. } => self.drive_step(i),
            Drive::Loop { runs, max, .. } => {
                if *runs >= *max {
                    t.meta.drive = None;
                    t.push(Block::Notice("↻ loop finished".into()));
                    self.save(i);
                }
                // A timed loop waits for its timer (`fire_loops`).
            }
            Drive::Goal { check: Some(cmd), status, .. } => {
                *status = "checking".into();
                let (id, dir, cmd, out) = (t.meta.id, t.meta.cwd.clone(), cmd.clone(), self.out.clone());
                self.check_serial += 1;
                let serial = self.check_serial;
                let h = tokio::spawn(async move {
                    let (ok, tail) = crate::drive::run_check(dir, cmd).await;
                    let _ = out.send(Msg::Check(id, serial, ok, tail));
                });
                if let Some((_, old)) = self.checks.insert(id, (serial, h.abort_handle())) { old.abort(); }
                self.dirty = true;
            }
            Drive::Goal { check: None, turns, budget, status, .. } => {
                let reply = t.blocks.iter().rev().take_while(|b| !matches!(b, Block::User(_))).find_map(|b| match b {
                    Block::Assistant(s) => Some(s.as_str()),
                    _ => None,
                });
                if reply.is_some_and(crate::drive::says_met) {
                    t.meta.drive = None;
                    t.push(Block::Notice("◎ goal met; the agent says so (no check command to confirm)".into()));
                    self.notify.push(format!("goal met · {}", t.meta.title));
                    self.save(i);
                } else if *turns >= *budget {
                    *status = format!("not met after {turns} turns");
                    d.set_paused(true);
                    self.save(i);
                } else {
                    self.drive_step(i);
                }
            }
        }
    }

    fn goal_checked(&mut self, i: usize, ok: bool, out: String) {
        use crate::drive::{retry_prompt, Drive};
        let Some(t) = self.threads.get(i) else { return };
        let (goal_text, check_cmd) = match &t.meta.drive {
            Some(Drive::Goal { text, check, .. }) => (text.clone(), check.clone().unwrap_or_default()),
            _ => return,
        };
        let t = &mut self.threads[i];
        let Some(Drive::Goal { text, check, turns, budget, status, paused }) = t.meta.drive.as_mut() else { return };
        if ok {
            let c = check.clone().unwrap_or_default();
            t.meta.drive = None;
            t.push(Block::Notice(format!("◎ goal met; `{c}` passes")));
            self.notify.push(format!("goal met · {}", t.meta.title));
            self.save(i);
            self.note_goal_witness(i, &goal_text, &check_cmd, true);
            return;
        }
        if *paused || t.busy {
            *status = "check failing".into();
            return;
        }
        if *turns >= *budget {
            *status = format!("check failing after {turns} turns");
            *paused = true;
            let msg = format!("goal not met after {turns} turns; `{}` still fails", check.clone().unwrap_or_default());
            t.push(Block::Error(msg));
            self.save(i);
            self.note_goal_witness(i, &goal_text, &check_cmd, false);
            return;
        }
        *turns += 1;
        *status = "check failing".into();
        let prompt = retry_prompt(text, check.as_deref(), Some(&out));
        self.note_goal_witness(i, &goal_text, &check_cmd, false);
        self.send_prompt(i, prompt, Vec::new());
    }
    pub fn next_loop(&self) -> Option<i64> {
        self.threads
            .iter()
            .filter(|t| !t.busy && !t.starting && t.approvals.is_empty())
            .filter_map(|t| match &t.meta.drive {
                Some(crate::drive::Drive::Loop { every: Some(_), next, paused: false, .. }) => Some(*next),
                _ => None,
            })
            .min()
    }

    pub fn fire_loops(&mut self) {
        let now = crate::todo::now();
        for i in 0..self.threads.len() {
            let t = &self.threads[i];
            let due = matches!(&t.meta.drive, Some(crate::drive::Drive::Loop { every: Some(_), next, paused: false, .. }) if *next <= now);
            if due && !t.busy && !t.starting && t.approvals.is_empty() {
                self.drive_step(i);
            }
        }
    }

    /// When the next standing run is due, or a snoozed card comes back.
    pub fn next_standing(&self) -> Option<i64> {
        let runs = self.threads.iter().filter_map(|t| t.meta.standing.as_ref().filter(|s| !s.paused).map(|s| s.next));
        let snoozed = self.cards.iter().filter(|c| c.answer.is_none()).filter_map(|c| c.snooze);
        runs.chain(snoozed).min()
    }

    /// Start every standing run that is due and whose room is free. Runs missed
    /// while kiln was closed collapse into one.
    pub fn fire_standing(&mut self) {
        let now = crate::todo::now();
        for c in &mut self.cards {
            if c.snooze.is_some_and(|s| s <= now) {
                c.snooze = None;
                self.dirty = true;
            }
        }
        for i in 0..self.threads.len() {
            let t = &self.threads[i];
            let due = t.meta.standing.as_ref().is_some_and(|s| !s.paused && s.next <= now);
            if !due {
                continue;
            }
            if t.busy || t.starting || !t.approvals.is_empty() {
                // Busy now: try again in a minute rather than spinning.
                if let Some(s) = &mut self.threads[i].meta.standing {
                    s.next = now + 60;
                }
                continue;
            }
            self.run_standing(i);
        }
    }

    /// The soonest kernel trigger across rooms that opted into octopus mode.
    pub fn next_kernel(&self) -> Option<i64> {
        let now = crate::todo::now();
        self.threads
            .iter()
            .filter(|t| t.meta.octopus.on && t.meta.parent.is_none() && t.delegated.is_none())
            .filter_map(|t| crate::kern::next_due(&self.kernel_dir(t.meta.id), now))
            .min()
    }

    /// Wake every due trigger. A free room starts a turn; a busy one queues the action.
    pub fn fire_kernel(&mut self) {
        let now = crate::todo::now();
        let rooms: Vec<usize> = self
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| t.meta.octopus.on && t.meta.parent.is_none() && t.delegated.is_none())
            .map(|(i, _)| i)
            .collect();
        for i in rooms {
            let home = self.kernel_dir(self.threads[i].meta.id);
            let Ok(fired) = crate::kern::take_due(&home, now) else { continue };
            if fired.is_empty() {
                continue;
            }
            for f in fired {
                if !f.repeating {
                    crate::octopus::set_trigger_done(&mut self.threads[i].meta.octopus, &f.id, true);
                }
                let notice = format!("trigger {}", f.id);
                let busy = self.threads[i].busy || self.threads[i].starting || !self.threads[i].approvals.is_empty();
                if busy {
                    self.threads[i].queue.push((f.action, Vec::new()));
                } else {
                    self.send_kiln(i, notice, f.action);
                }
            }
            self.save(i);
        }
    }

    /// On-message triggers are admitted into the next thing the person sends.

    fn take_message_triggers(&mut self, i: usize) -> Option<String> {
        if i >= self.threads.len() {
            return None;
        }
        let root = self.root_of(i);
        if !self.threads[root].meta.octopus.on || self.threads[i].meta.id != self.threads[root].meta.id {
            return None;
        }
        let home = self.kernel_dir(self.threads[root].meta.id);
        let fired = crate::kern::take_message(&home).ok()?;
        if fired.is_empty() {
            return None;
        }
        let mut out = String::from("Kernel trigger, admitted on this message:\n");
        for f in &fired {
            crate::octopus::set_trigger_done(&mut self.threads[root].meta.octopus, &f.id, true);
            out.push_str(&format!("- {}: {}\n", f.id, f.action));
        }
        self.save(root);
        Some(out)
    }

    fn run_standing(&mut self, i: usize) {
        let now = crate::todo::now();
        let off = crate::usage::utc_offset();
        self.ensure_loaded(i);
        let room = self.threads[i].meta.id;
        let waiting = self.cards.iter().rev().find(|c| c.room == room && c.answer.is_none()).map(|c| c.question.clone());
        let t = &mut self.threads[i];
        let Some(st) = t.meta.standing.as_mut() else { return };
        let last = st.last;
        if let Err(why) = st.start(now, off) {
            let title = t.meta.title.clone();
            self.save(i);
            return self.say(format!("{title} {why}"));
        }
        let st = st.clone();
        let changes = (last > 0 && crate::git::root(&t.meta.cwd).is_some())
            .then(|| {
                std::process::Command::new("git")
                    .args(["log", "--oneline", "-n", "20", &format!("--since=@{last}")])
                    .current_dir(&t.meta.cwd)
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            })
            .flatten();
        let text = crate::standing::prompt(&st, now, changes, waiting.as_deref());
        t.run_from = Some(t.blocks.len());
        self.save(i);
        self.send_kiln(i, "⟳ scheduled check".into(), text);
    }

    /// The person answered a card: "yes", "no", "later", or their own words.
    pub fn answer_card(&mut self, id: i64, answer: &str) {
        let Some(k) = self.cards.iter().position(|c| c.id == id) else { return };
        if answer != "later" && self.evolve_proposals.contains_key(&id) {
            let proposal = self.evolve_proposals.remove(&id).unwrap();
            let c = &mut self.cards[k];
            c.answer = Some(answer.to_string());
            c.delivered = true;
            if let Some(st) = &self.store {
                let _ = st.save_card(c);
            }
            self.cards.retain(|c| !c.delivered);
            self.dirty = true;
            let adopt = matches!(answer.trim().to_ascii_lowercase().as_str(), "yes" | "y" | "adopt");
            let note = if adopt {
                match self.store.as_ref().map(|s| {
                    s.adopt_harness(
                        &proposal.project,
                        proposal.expected_rev,
                        &proposal.bundle,
                        &proposal.lesson,
                        "auto-evolve",
                    )
                }) {
                    Some(Ok(Some(rev))) => {
                        if let Some(i) = self.idx(proposal.room) {
                            let t = &mut self.threads[i];
                            if t.resumable && t.tx.is_some() && !t.busy {
                                t.tx = None;
                                t.starting = false;
                                t.asleep = true;
                            }
                        }
                        format!("adopted evolved harness v{rev}")
                    }
                    Some(Ok(None)) => "evolved harness skipped (newer revision already exists)".into(),
                    Some(Err(e)) => format!("could not adopt evolved harness: {e}"),
                    None => "evolved harness accepted (ephemeral room)".into(),
                }
            } else {
                "declined evolved harness proposal".into()
            };
            if let Some(i) = self.idx(proposal.room) {
                self.threads[i].push(Block::Notice(note));
                self.save(i);
            } else {
                self.say(note);
            }
            return;
        }
        let c = &mut self.cards[k];
        if answer == "later" {
            c.snooze = Some(crate::todo::now() + 3 * 3600);
        } else {
            c.answer = Some(answer.to_string());
        }
        let room = c.room;
        if let Some(st) = &self.store {
            let _ = st.save_card(&self.cards[k]);
        }
        self.dirty = true;
        if answer != "later" {
            // The room is free: it hears now. Otherwise it hears when its turn ends.
            self.wake(room);
        }
    }

    /// `/agent every 30m <job>`: a new room on the focused agent that wakes on schedule.
    /// `/agent run|pause|resume|stop` act on the focused standing room.
    /// /connect: GitHub (through gh), Linear and Slack keys (keychain), and the
    /// person's own MCP servers. Checks run in the background.
    fn connect_cmd(&mut self, args: &[&str]) {
        use crate::integrations as int;
        let out = self.out.clone();
        let cwd = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        match args {
            ["linear", "team", key] => {
                let key = key.to_string();
                tokio::task::spawn_blocking(move || {
                    let msg = match int::secret("linear").ok_or("connect Linear first: /connect linear <key>".to_string()).and_then(|k| int::linear_check(&k)) {
                        Ok((_, teams)) => match teams.into_iter().find(|(_, k)| k.eq_ignore_ascii_case(&key)) {
                            Some((id, k)) => {
                                let mut c = int::config();
                                c.linear_team = Some((id, k.clone()));
                                int::save_config(&c);
                                format!("Linear issues will go to team {k}")
                            }
                            None => format!("no Linear team with key {key}"),
                        },
                        Err(e) => e,
                    };
                    let _ = out.send(Msg::Note(msg));
                });
            }
            ["linear", "off"] | ["slack", "off"] => {
                int::forget(args[0]);
                self.say(format!("{} disconnected; its key is gone from the keychain", args[0]));
            }
            ["linear", key] => {
                let key = key.to_string();
                self.say("checking the Linear key…");
                tokio::task::spawn_blocking(move || {
                    let msg = match int::linear_check(&key) {
                        Ok((who, teams)) => match int::set_secret("linear", &key) {
                            Ok(()) => {
                                let mut c = int::config();
                                if teams.len() == 1 {
                                    c.linear_team = Some(teams[0].clone());
                                }
                                int::save_config(&c);
                                let names: Vec<String> = teams.iter().map(|t| t.1.clone()).collect();
                                let pick = if teams.len() > 1 { format!(" · pick a team: /connect linear team <{}>", names.join("|")) } else { String::new() };
                                format!("Linear connected as {who} (key saved in your keychain){pick}")
                            }
                            Err(e) => format!("couldn't save to the keychain: {e}"),
                        },
                        Err(e) => format!("that Linear key didn't work: {e}"),
                    };
                    let _ = out.send(Msg::Note(msg));
                });
            }
            ["slack", "channel", ch] => {
                let mut c = int::config();
                c.slack_channel = Some(ch.to_string());
                int::save_config(&c);
                self.say(format!("Slack posts go to {ch}"));
            }
            ["slack", secret] => {
                let secret = secret.to_string();
                self.say("checking Slack…");
                tokio::task::spawn_blocking(move || {
                    let msg = match int::slack_check(&secret).and_then(|what| int::set_secret("slack", &secret).map(|_| what)) {
                        Ok(what) => format!("Slack connected: {what} (saved in your keychain){}", if secret.starts_with("xoxb-") && int::config().slack_channel.is_none() { " · choose where: /connect slack channel #name" } else { "" }),
                        Err(e) => format!("Slack didn't connect: {e}"),
                    };
                    let _ = out.send(Msg::Note(msg));
                });
            }
            ["mcp", name] => {
                let known = int::user_mcp().iter().any(|(k, _)| k == name);
                if !known {
                    return self.say(format!("no MCP server called {name} in ~/.claude.json"));
                }
                let mut c = int::config();
                let on = if let Some(p) = c.mcp_on.iter().position(|k| k == name) {
                    c.mcp_on.remove(p);
                    false
                } else {
                    c.mcp_on.push(name.to_string());
                    true
                };
                int::save_config(&c);
                self.say(format!("{name} {} for agent rooms (from each room's next start)", if on { "on" } else { "off" }));
            }
            // Bare service name: start connecting it (gh sign-in or the hidden key field).
            [svc @ ("github" | "linear" | "slack")] => match self.start_link(svc) {
                Ok(m) if *svc == "github" => self.say(m),
                Ok(_) => {}
                Err(e) => self.say(e),
            },
            _ => {
                self.say("checking connections…");
                tokio::task::spawn_blocking(move || {
                    let text = int::linked(&cwd).describe();
                    let _ = out.send(Msg::Note(format!("{text}\nTo connect one, ask any agent (\"connect Linear\") or type /connect linear.")));
                });
            }
        }
    }

    fn standing_cmd(&mut self, args: &[&str]) {
        let i = self.root_of(self.focus);
        let here = self.threads.get(i).is_some_and(|t| t.meta.standing.is_some());
        match args.first().copied() {
            Some("run") if here => self.run_standing(i),
            Some(w @ ("pause" | "resume")) if here => {
                if let Some(s) = &mut self.threads[i].meta.standing {
                    s.paused = w == "pause";
                    if !s.paused {
                        s.next = s.next.max(crate::todo::now());
                    }
                }
                self.save(i);
                self.say(if w == "pause" { "paused; it won't run until you resume it" } else { "resumed" });
            }
            Some("autopilot") if here => {
                let in_wt = self.threads[i].meta.cwd.starts_with(crate::store::data_dir().join("worktrees"));
                if !in_wt {
                    return self.say("autopilot needs the agent in its own worktree; start one with /agent fixer");
                }
                let on = {
                    let s = self.threads[i].meta.standing.as_mut().unwrap();
                    s.autopilot = !s.autopilot;
                    s.autopilot
                };
                self.save(i);
                self.say(if on {
                    "autopilot on: edits in its worktree, runs checks, files issues (deduped, 2 a day) and opens kiln/* pull requests without asking. Merging, pushing other branches, deletes and other commands still ask."
                } else {
                    "autopilot off: it asks before every change again"
                });
            }
            Some("stop") if here => {
                self.threads[i].meta.standing = None;
                self.save(i);
                self.say("standing job stopped; the room stays as a normal chat");
            }
            _ => {
                let mut rest: Vec<&str> = args.to_vec();
                let fixer = rest.first() == Some(&"fixer");
                if fixer {
                    rest.remove(0);
                }
                let mut every = if fixer { 7200 } else { 3600 };
                if rest.first() == Some(&"every") {
                    rest.remove(0);
                }
                if let Some(e) = rest.first().and_then(|a| crate::standing::parse_every(a)) {
                    every = e;
                    rest.remove(0);
                }
                let kind = rest.first().and_then(|a| self.parse_kind(a));
                if kind.is_some() {
                    rest.remove(0);
                }
                let mut brief = rest.join(" ");
                if fixer {
                    let extra = if brief.trim().is_empty() { String::new() } else { format!(" Focus: {brief}.") };
                    brief = format!("Find and fix real problems in this repo.{extra} Each run: run the project's tests/lint and look at github_ci for red runs; read the new commits. Pick at most one mechanically proven problem (a failing test, a lint error, a red CI job). Check github_issues so you don't duplicate one, then github_issue_create with a fingerprint (e.g. the failing test's name). Fix it on a new branch (git switch -c kiln/fix-<short-name>), run the check until it passes, commit, and github_pr with 'Fixes #N'. Then post a card asking the person to review the pull request. A problem you only suspect from reading code goes in a card first; never file it. Never merge. If everything passes, reply NOTHING.");
                }
                if brief.trim().is_empty() {
                    return self.say("say what it should watch: /agent every 30m check CI on main and tell me when it breaks");
                }
                let kind = kind.or_else(|| self.threads.get(i).map(|t| t.meta.kind.clone())).unwrap_or_else(|| self.default_kind());
                let cwd = self.threads.get(i).map(|t| t.meta.cwd.clone());
                let j = self.new_thread(kind, None, fixer, false, cwd);
                let public = fixer && {
                    let dir = self.threads[j].meta.cwd.clone();
                    crate::integrations::origin(&dir).is_some_and(|r| crate::integrations::repo_public(&dir, &r))
                };
                let t = &mut self.threads[j];
                t.meta.title = if fixer { "⟳ fixer".to_string() } else { format!("⟳ {}", provider::one_line(&brief, 34)) };
                t.renamed = true;
                let mut st = crate::standing::Standing::new(brief, every, crate::todo::now());
                st.public = public;
                t.meta.standing = Some(st);
                if fixer {
                    t.push(Block::Notice(format!(
                        "fixer · works in its own worktree on kiln/* branches · asks before each change until you turn on autopilot (/agent autopilot){}",
                        if public { " · this repo is public, so issues are shown to you before filing" } else { "" }
                    )));
                }
                t.push(Block::Notice(format!(
                    "standing agent · checks every {} · at most 12 runs a day · asks before it acts · brings you a card only when it needs a decision",
                    crate::standing::span(every)
                )));
                self.save(j);
                self.run_standing(j);
            }
        }
    }

    /// Ask this room's agent to hand big work to subagents, or stop asking.
    fn toggle_delegate(&mut self) {
        if self.focused().is_some_and(|t| t.meta.research) { return self.say("Research stays read-only"); }
        let i = self.root_of(self.focus);
        let t = &mut self.threads[i];
        t.meta.delegate = !t.meta.delegate;
        let on = t.meta.delegate;
        // Instructions go in at spawn: an idle process restarts (its session resumes) on the next message.
        if t.tx.is_some() && !t.busy && !t.starting && t.resumable {
            t.tx = None;
            t.asleep = true;
        }
        self.save(i);
        self.say(if on { "delegation on; big tasks go to subagents (from the next message)" } else { "delegation off" });
    }

    /// This thread is an orchestrator room's main agent (not a helper, side chat or subagent).
    fn orchestrating(&self, i: usize) -> bool {
        let t = &self.threads[i];
        t.meta.orchestrate && t.delegated.is_none() && t.meta.lane.is_none() && t.meta.parent.is_none()
    }

    /// Python mode for room `i` (lanes and helpers follow the room they belong to).
    pub fn python_of(&self, i: usize) -> bool {
        let r = self.root_of(i);
        if self.threads.get(i).is_some_and(|t| t.meta.python) {
            return true;
        }
        if let Some(d) = self.threads.get(i).and_then(|t| t.delegated) {
            if let Some(j) = self.delegs.get(&d).and_then(|d| self.idx(d.room)) {
                return self.threads[j].meta.python;
            }
        }
        self.threads.get(r).is_some_and(|t| t.meta.python)
    }

    fn toggle_native(&mut self) {
        if self.focused().is_some_and(|t| t.meta.research) { return self.say("Research stays read-only"); }
        let i = self.root_of(self.focus);
        let t = &mut self.threads[i];
        t.meta.native = !t.meta.native;
        let on = t.meta.native;
        if t.tx.is_some() && !t.busy {
            t.tx = None;
            t.starting = false;
            t.asleep = t.resumable;
        }
        self.save(i);
        self.say(if on {
            "native: the agent uses its CLI's own tools and system prompt (from the next message)"
        } else {
            "kiln harness: kiln's system prompt and tools drive the agent (from the next message)"
        });
    }

    fn toggle_python(&mut self) {
        if self.focused().is_some_and(|t| t.meta.research) { return self.say("Research stays read-only"); }
        if !crate::kernel::available() {
            return self.say("python mode needs python3 on your PATH");
        }
        let i = self.root_of(self.focus);
        let t = &mut self.threads[i];
        t.meta.python = !t.meta.python;
        let on = t.meta.python;
        if t.tx.is_some() && !t.busy {
            t.tx = None;
            t.starting = false;
            t.asleep = t.resumable;
        }
        let id = t.meta.id;
        if !on {
            self.kernels.remove(&id);
        }
        self.save(i);
        self.say(if on {
            "python mode on: the agent works through one Python kernel that keeps its variables (from the next message)"
        } else {
            "python mode off: the agent uses its usual tools again"
        });
    }

    fn octopus_cmd(&mut self, rest: &str) {
        if self.focused().is_some_and(|t| t.meta.research) { return self.say("Research stays read-only"); }
        if self.threads.is_empty() {
            return self.say("Start a room first");
        }
        let i = self.root_of(self.focus);
        let rest = rest.trim();
        if rest == "ceiling" || rest.starts_with("ceiling ") {
            let list = rest.trim_start_matches("ceiling").trim();
            return match self.narrow_kernel(i, list) {
                Ok(s) => self.say(s),
                Err(e) => self.say(e),
            };
        }
        if let Some(id) = rest.strip_prefix("done").map(str::trim).filter(|s| !s.is_empty()) {
            return match self.finish_goal(i, id, true) {
                Ok(s) => self.say(s),
                Err(e) => self.say(e),
            };
        }
        match rest {
            "" => self.set_octopus(i, !self.threads[i].meta.octopus.on),
            "on" => self.set_octopus(i, true),
            "off" => self.set_octopus(i, false),
            "show" => {
                let text = self.octopus_view(i);
                self.threads[i].push(Block::Notice(text));
                self.save(i);
            }
            _ => self.say("usage: /octopus [on|off|show|done <id>|ceiling <tools>]"),
        }
    }

    fn set_octopus(&mut self, i: usize, on: bool) {
        if on {
            let home = self.kernel_dir(self.threads[i].meta.id);
            if let Err(e) = crate::kern::ensure(&home) {
                return self.say(e);
            }
        }
        let t = &mut self.threads[i];
        t.meta.octopus.on = on;
        t.octopus_gen = t.octopus_gen.saturating_add(1);
        if t.tx.is_some() && !t.busy {
            t.tx = None;
            t.starting = false;
            t.asleep = t.resumable;
        }
        self.save(i);
        self.say(if on {
            "octopus mode on: kiln's kernel admits every tool call here. Triggers fire on their own. A goal is marked only after its check passes, and a worker's calls stay inside its policy."
        } else {
            "octopus mode off: the records stay saved, and tool calls skip the kernel again"
        });
    }

    fn kernel_dir(&self, id: u64) -> std::path::PathBuf {
        let base = self
            .store
            .as_ref()
            .and_then(|s| s.path().parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| self.cwd.clone());
        base.join("kernel").join(id.to_string())
    }

    fn octopus_view(&self, i: usize) -> String {
        let mut text = crate::octopus::render(&self.threads[i].meta.octopus);
        text.push('\n');
        text.push_str(&crate::kern::tail(&self.kernel_dir(self.threads[i].meta.id), 8));
        text
    }

    /// `reset` is the person's slash only. Any other list must be a subset of the current grant.
    fn narrow_kernel(&mut self, i: usize, list: &str) -> Result<String, String> {
        if !self.threads[i].meta.octopus.on {
            return Err("octopus mode is off in this room".into());
        }
        let home = self.kernel_dir(self.threads[i].meta.id);
        let python = self.threads[i].meta.python;
        let catalog = crate::kern::catalog(python);
        let grant = if list == "reset" {
            crate::kern::reset(&home)?;
            catalog.iter().map(|s| (*s).to_string()).collect()
        } else {
            let names: Vec<String> = list.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
            crate::kern::narrow(&home, &catalog, &names)?
        };
        self.threads[i].octopus_gen = self.threads[i].octopus_gen.saturating_add(1);
        self.save(i);
        Ok(format!("grant: {}", grant.join(", ")))
    }

    fn kernel_admit(&self, i: usize, name: &str, args: &serde_json::Value) -> Result<Option<crate::kern::Admission>, String> {
        let root = self.root_of(i);
        if !self.threads[root].meta.octopus.on {
            return Ok(None);
        }
        let home = self.kernel_dir(self.threads[root].meta.id);
        let caller = self.threads[i].meta.id;
        let catalog = crate::kern::catalog(self.threads[root].meta.python);
        let payload = serde_json::to_vec(args).unwrap_or_default();
        let a = crate::kern::admit(&home, caller, name, &payload, &catalog)?;
        if !a.admitted {
            return Err(a.reason);
        }
        Ok(Some(a))
    }

    /// The agent asked to run a Python cell: run it (full access) or ask the person first.
    fn python_cell(&mut self, req: &serde_json::Value, reply: crate::kernel::Reply) {
        use serde_json::json;
        let room: ThreadId = req["room"].as_str().and_then(|s| s.parse().ok()).or_else(|| req["room"].as_u64()).unwrap_or(0);
        let Some(i) = self.idx(room) else {
            let _ = reply.send(json!({"error": "this room is gone"}));
            return;
        };
        let code = req["code"].as_str().unwrap_or("").to_string();
        if code.trim().is_empty() {
            let _ = reply.send(json!({"error": "code is empty"}));
            return;
        }
        if self.auto_of(i) {
            return self.run_cell(room, code, reply);
        }
        let n = self.next_py;
        self.next_py += 1;
        let who = self.threads[i].meta.kind.name().to_string();
        let shown: String = code.chars().take(2000).collect();
        self.py_wait.insert(n, (room, code, reply));
        let t = &mut self.threads[i];
        t.approvals.push_back(ApprovalReq {
            token: json!({"kiln_python": n}),
            title: format!("{who} wants to run Python"),
            detail: shown,
            choices: vec![
                Choice { key: 'y', label: "run it".into(), value: json!(true) },
                Choice { key: 'n', label: "deny".into(), value: json!(false) },
            ],
            allow: Some(json!(true)),
        });
    }

    /// The agent called one of kiln's own tools (read, edit, bash, ...): run it, or ask first.
    /// Read-only tools, full-access rooms and tools allowed with "a" run straight away.
    fn tool_call(&mut self, req: &serde_json::Value, reply: crate::kernel::Reply) {
        use serde_json::json;
        let room: ThreadId = req["room"].as_str().and_then(|s| s.parse().ok()).or_else(|| req["room"].as_u64()).unwrap_or(0);
        let Some(i) = self.idx(room) else {
            let _ = reply.send(json!({"error": "this room is gone"}));
            return;
        };
        if self.threads[i].meta.research {
            let _ = reply.send(json!({"error": "Research rooms only have access to their public-web tools"}));
            return;
        }
        let name = req["op"].as_str().unwrap_or("").to_string();
        let mut args = req.clone();
        if let Some(o) = args.as_object_mut() {
            o.remove("op");
            o.remove("room");
        }
        let root = self.root_of(i);
        let standing = self.threads[root].meta.standing.clone();
        let cmd = args["command"].as_str().unwrap_or("").to_string();
        if standing.is_some() && name == "bash" && crate::integrations::forbidden_bash(&cmd) {
            let _ = reply.send(json!({"error": "Standing agents don't push or call gh themselves. Commit, then use github_pr (it pushes your kiln/* branch) or github_issue_create."}));
            return;
        }
        let integ = crate::integrations::NAMES.contains(&name.as_str());
        let evolve = crate::todo::EVOLVE_TOOLS.contains(&name.as_str());
        let octopus = name == "octopus";
        let read_only = crate::tools::is_read_only_call(&name, &args, &self.threads[i].meta.cwd)
            || crate::integrations::read_only(&name)
            || evolve_read_only(&name, &args);
        let autopilot = standing.as_ref().is_some_and(|s| s.autopilot) && self.threads[root].meta.cwd.starts_with(crate::store::data_dir().join("worktrees"));
        let pilot_ok = autopilot
            && match name.as_str() {
                "write" | "edit" => crate::tools::inside(&self.threads[i].meta.cwd, args["path"].as_str().unwrap_or("/")),
                "bash" => crate::integrations::autopilot_bash(&cmd),
                "github_issue_create" => !standing.as_ref().is_some_and(|s| s.public),
                "github_pr" | "linear_create" | "slack_post" | "memory_manage" | "skill_manage" => true,
                _ => false,
            };
        if read_only || pilot_ok || self.auto_of(i) || self.threads[root].allow_tools.contains(&name) {
            if pilot_ok && !read_only {
                let line = if evolve {
                    evolve_preview(&name, &args)
                } else {
                    crate::tools::preview(&name, &args)
                };
                self.threads[i].push(Block::Notice(format!("autopilot · {name} · {}", provider::one_line(&line, 80))));
            }
            return self.run_tool(room, name, args, reply);
        }
        let n = self.next_py;
        self.next_py += 1;
        let who = self.threads[i].meta.kind.name().to_string();
        let what = match name.as_str() {
            "github_issue_create" => "open a GitHub issue",
            "github_pr" => "push its kiln branch and open a pull request",
            "linear_create" => "create a Linear issue",
            "slack_post" => "post to Slack",
            "memory_manage" => match args["action"].as_str().unwrap_or("") {
                "remove" => "remove a durable memory entry",
                _ => "update durable memory",
            },
            "skill_manage" => match args["action"].as_str().unwrap_or("") {
                "create" => "create a skill playbook",
                "patch" => "update a skill playbook",
                "delete" => "delete a skill playbook",
                _ => "modify a skill playbook",
            },
            "octopus" => "update the octopus board",
            "bash" => "run a command",
            "write" => "write a file",
            "edit" => "edit a file",
            "read" => "read a file outside the project",
            "grep" => "search files outside the project",
            "glob" => "list files outside the project",
            "ls" => "list a folder outside the project",
            "web_fetch" => "fetch a URL",
            "web_search" => "search the web",
            _ => "use a tool",
        };
        let detail = if evolve {
            evolve_preview(&name, &args)
        } else if octopus {
            crate::octopus::preview(&args)
        } else if integ {
            let f = |k: &str| args[k].as_str().unwrap_or("").to_string();
            [f("title"), f("text"), f("body"), f("description")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("\n\n").chars().take(1500).collect()
        } else {
            crate::tools::preview(&name, &args)
        };
        self.tool_wait.insert(n, (room, name.clone(), args, reply));
        self.threads[i].approvals.push_back(ApprovalReq {
            token: json!({"kiln_tool": n}),
            title: format!("{who} wants to {what}"),
            detail,
            choices: vec![
                Choice { key: 'y', label: "allow".into(), value: json!(true) },
                Choice { key: 'a', label: format!("always {name} here"), value: json!("always") },
                Choice { key: 'n', label: "deny".into(), value: json!(false) },
            ],
            allow: Some(json!(true)),
        });
        let _ = std::io::Write::write_all(&mut std::io::stdout(), b"\x07");
    }

    fn tool_answer(&mut self, n: u64, value: &serde_json::Value) {
        let Some((room, name, args, reply)) = self.tool_wait.remove(&n) else { return };
        if value.as_str() == Some("always") {
            if let Some(i) = self.idx(room) {
                let r = self.root_of(i);
                self.threads[r].allow_tools.insert(name.clone());
            }
        }
        if value.as_bool() == Some(true) || value.as_str() == Some("always") {
            self.run_tool(room, name, args, reply);
        } else {
            let _ = reply.send(serde_json::json!({"error": "The person declined this. Ask them what they want, or try another way."}));
        }
    }

    fn cancel_bash_for(&mut self, room: ThreadId) {
        let keys: Vec<String> = self
            .bash_procs
            .iter()
            .filter(|(_, (r, _, _))| *r == room)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            self.bash_routes.remove(&key);
            if let Some((_, root_id, cancel)) = self.bash_procs.remove(&key) {
                cancel.cancel();
                if let Some(r) = self.idx(root_id) {
                    self.threads[r].procs.retain(|p| p.0 != key);
                    self.threads[r].proc_tail.remove(&key);
                }
            }
        }
    }

    /// Deterministically bind a running `kiln-bash-*` call `key` to its matching running Bash block
    /// in `room`, refusing to fall back to an unrelated running Bash block.
    fn resolve_bash_block(&mut self, room: ThreadId, key: &str, detail: &str) -> Option<usize> {
        let i = self.idx(room)?;
        if let Some((bound_room, idx, tid)) = self.bash_routes.get(key).cloned() {
            if bound_room == room
                && matches!(
                    self.threads[i].blocks.get(idx),
                    Some(Block::Tool { id, title, state: ToolState::Running, .. })
                    if matches!(title.as_str(), "Bash" | "bash") && *id == tid
                )
            {
                return Some(idx);
            }
            return None;
        }
        let taken: HashSet<usize> = self
            .bash_routes
            .values()
            .filter(|(r, _, _)| *r == room)
            .map(|(_, idx, _)| *idx)
            .collect();
        let found = self.threads[i].blocks.iter().enumerate().find_map(|(idx, b)| {
            if taken.contains(&idx) {
                return None;
            }
            match b {
                Block::Tool { id, title, detail: d, state: ToolState::Running, .. }
                    if matches!(title.as_str(), "Bash" | "bash") && *d == detail =>
                {
                    Some((idx, id.clone()))
                }
                _ => None,
            }
        });
        if let Some((idx, tid)) = found {
            self.bash_routes.insert(key.to_string(), (room, idx, tid));
            Some(idx)
        } else {
            None
        }
    }

    fn run_tool(&mut self, room: ThreadId, name: String, args: serde_json::Value, reply: crate::kernel::Reply) {
        let Some(i) = self.idx(room) else {
            let _ = reply.send(serde_json::json!({"error": "this room is gone"}));
            return;
        };
        let cwd = self.threads[i].meta.cwd.clone();
        let standing = self.threads[self.root_of(i)].meta.standing.is_some();
        let admission = match self.kernel_admit(i, &name, &args) {
            Ok(a) => a,
            Err(e) => {
                let _ = reply.send(serde_json::json!({"error": e}));
                self.dirty = true;
                return;
            }
        };
        if crate::todo::EVOLVE_TOOLS.contains(&name.as_str()) {
            let r = match self.run_evolve_tool(i, &name, &args) {
                Ok(text) => serde_json::json!({"text": text}),
                Err(e) => serde_json::json!({"error": e}),
            };
            finish_tool(admission, &name, r, reply);
            self.dirty = true;
            return;
        }
        if name == "octopus" {
            let root = self.root_of(i);
            let r = match self.run_octopus(root, &args) {
                Ok(text) => serde_json::json!({"text": text}),
                Err(e) => serde_json::json!({"error": e}),
            };
            finish_tool(admission, &name, r, reply);
            self.dirty = true;
            return;
        }
        if name == "bash" {
            let root = self.root_of(i);
            let root_id = self.threads[root].meta.id;
            self.next_proc += 1;
            let key = format!("kiln-bash-{}", self.next_proc);
            let cmd = args["command"].as_str().unwrap_or("").to_string();
            let secs = args["timeout"].as_u64().unwrap_or(300).clamp(1, 3600);
            let detail = crate::provider::preview(&args);
            let label = crate::provider::one_line(&cmd, 200);
            let cancel = std::sync::Arc::new(crate::tools::BashCancel::new());
            self.threads[root].procs.push((key.clone(), label, Instant::now()));
            self.bash_procs.insert(key.clone(), (room, root_id, cancel.clone()));
            self.resolve_bash_block(room, &key, &detail);
            self.dirty = true;
            let out_tx = self.out.clone();
            let admission_bg = admission.clone();
            let name_bg = name.clone();
            tokio::task::spawn_blocking(move || {
                let res = crate::tools::bash_streaming(
                    &cmd,
                    &cwd,
                    Duration::from_secs(secs),
                    Some(&cancel),
                    |chunk| {
                        let _ = out_tx.send(Msg::ToolChunk {
                            room,
                            key: key.clone(),
                            detail: detail.clone(),
                            chunk: chunk.to_string(),
                        });
                    },
                );
                let _ = out_tx.send(Msg::ToolDone { room, key });
                let r = match res {
                    Ok(text) => serde_json::json!({"text": text}),
                    Err(e) => serde_json::json!({"error": e}),
                };
                finish_tool(admission_bg, &name_bg, r, reply);
            });
            return;
        }
        let admission_bg = admission.clone();
        let name_bg = name.clone();
        tokio::task::spawn_blocking(move || {
            let out = if crate::integrations::NAMES.contains(&name.as_str()) {
                crate::integrations::call(&name, &args, &cwd, standing)
            } else {
                crate::tools::run(&name, &args, &cwd)
            };
            let r = match out {
                Ok(text) => serde_json::json!({"text": text}),
                Err(e) => serde_json::json!({"error": e}),
            };
            finish_tool(admission_bg, &name_bg, r, reply);
        });
    }

    fn run_octopus(&mut self, i: usize, args: &serde_json::Value) -> Result<String, String> {
        if !self.threads[i].meta.octopus.on {
            return Err("octopus mode is off in this room; the person turns it on with /octopus".into());
        }
        let action = args["action"].as_str().unwrap_or("show").trim().to_ascii_lowercase();
        if action == "ceiling" {
            return self.narrow_kernel(i, args["text"].as_str().unwrap_or(""));
        }
        let home = self.kernel_dir(self.threads[i].meta.id);
        let catalog = crate::kern::catalog(self.threads[i].meta.python);
        match action.as_str() {
            "add" => {
                let kind = args["kind"].as_str().unwrap_or("").trim();
                let text = args["text"].as_str().unwrap_or("");
                let detail = args["detail"].as_str().unwrap_or("");
                let rec = crate::kern::add_record(&home, kind, text, detail, &catalog)?;
                crate::octopus::push(&mut self.threads[i].meta.octopus, &rec.kind, &rec.id, &rec.text, &rec.detail)?;
                self.threads[i].octopus_gen = self.threads[i].octopus_gen.saturating_add(1);
                self.save(i);
                Ok(format!("added {}\n{}", rec.id, crate::octopus::render(&self.threads[i].meta.octopus)))
            }
            "done" => {
                let id = args["id"].as_str().unwrap_or("").trim();
                if id.is_empty() {
                    return Err("id is required".into());
                }
                let msg = self.finish_goal(i, id, false)?;
                Ok(format!("{msg}\n{}", crate::octopus::render(&self.threads[i].meta.octopus)))
            }
            "drop" => {
                let id = args["id"].as_str().unwrap_or("").trim();
                if id.is_empty() {
                    return Err("id is required".into());
                }
                let removed = crate::kern::remove(&home, id);
                let dropped = crate::octopus::drop_id(&mut self.threads[i].meta.octopus, id);
                if removed.is_err() && !dropped {
                    return Err(removed.err().unwrap_or_else(|| format!("no record {id}")));
                }
                self.threads[i].octopus_gen = self.threads[i].octopus_gen.saturating_add(1);
                self.save(i);
                Ok(format!("dropped {id}\n{}", crate::octopus::render(&self.threads[i].meta.octopus)))
            }
            "focus" => {
                let id = args["id"].as_str().unwrap_or("").trim();
                if id.is_empty() {
                    crate::kern::unfocus(&home)?;
                } else {
                    crate::kern::focus(&home, id)?;
                }
                self.threads[i].octopus_gen = self.threads[i].octopus_gen.saturating_add(1);
                self.save(i);
                Ok(crate::kern::grant_line(&home))
            }
            "" | "show" | "note" => {
                let mut text = crate::octopus::apply(&mut self.threads[i].meta.octopus, args)?;
                if matches!(action.as_str(), "" | "show") {
                    text.push('\n');
                    text.push_str(&crate::kern::tail(&home, 8));
                } else {
                    self.threads[i].octopus_gen = self.threads[i].octopus_gen.saturating_add(1);
                    self.save(i);
                }
                Ok(text)
            }
            other => Err(format!("unknown octopus action {other}; use show, add, done, drop, note, focus, or ceiling")),
        }
    }

    /// Close or reopen a goal. The model path runs the check; the person's slash does not.
    fn finish_goal(&mut self, i: usize, id: &str, operator: bool) -> Result<String, String> {
        if !self.threads[i].meta.octopus.on {
            return Err("octopus mode is off in this room".into());
        }
        let cwd = self.threads[i].meta.cwd.clone();
        let home = self.kernel_dir(self.threads[i].meta.id);
        let msg = crate::kern::close_goal(&home, id, &cwd, operator)?;
        let open = msg.ends_with(" open");
        let _ = crate::octopus::set_done(&mut self.threads[i].meta.octopus, id, !open);
        self.threads[i].octopus_gen = self.threads[i].octopus_gen.saturating_add(1);
        self.save(i);
        Ok(msg)
    }

    fn run_evolve_tool(&mut self, i: usize, name: &str, args: &serde_json::Value) -> Result<String, String> {
        let cwd = self.threads[i].meta.cwd.clone();
        let proj_scope = self.project_scope(&cwd);
        let scope_str = args["scope"].as_str().unwrap_or("project").trim().to_ascii_lowercase();
        let (scope, scope_label) = match scope_str.as_str() {
            "" | "project" => (proj_scope, "project"),
            "user" => (crate::memory::Scope::User, "user"),
            other => return Err(format!("invalid scope {other:?}; use \"project\" or \"user\"")),
        };
        let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
        match name {
            "memory_manage" => match action.as_str() {
                "list" => {
                    let keys = crate::memory::list_memory(&scope).map_err(|e| e.to_string())?;
                    if keys.is_empty() {
                        Ok(format!("no {scope_label} memory entries"))
                    } else {
                        Ok(keys.join("\n"))
                    }
                }
                "read" => {
                    let entries = crate::memory::read_memory(&scope).map_err(|e| e.to_string())?;
                    let key = args["key"].as_str().map(str::trim).unwrap_or("");
                    if key.is_empty() {
                        if entries.is_empty() {
                            Ok(format!("no {scope_label} memory entries"))
                        } else {
                            Ok(entries
                                .into_iter()
                                .map(|e| format!("## {}\n{}", e.key, e.text))
                                .collect::<Vec<_>>()
                                .join("\n\n"))
                        }
                    } else if let Some(entry) = entries.into_iter().find(|e| e.key == key) {
                        Ok(format!("## {}\n{}", entry.key, entry.text))
                    } else {
                        Err(format!("{scope_label} memory key {key:?} not found"))
                    }
                }
                "upsert" => {
                    let key = args["key"]
                        .as_str()
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .ok_or("key is required")?;
                    let entry = args["entry"].as_str().ok_or("entry is required")?;
                    crate::memory::upsert_memory(&scope, key, entry).map_err(|e| e.to_string())?;
                    Ok(format!("saved {scope_label} memory {key:?}"))
                }
                "remove" => {
                    let key = args["key"]
                        .as_str()
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .ok_or("key is required")?;
                    if crate::memory::remove_memory(&scope, key).map_err(|e| e.to_string())? {
                        Ok(format!("removed {scope_label} memory {key:?}"))
                    } else {
                        Err(format!("{scope_label} memory key {key:?} not found"))
                    }
                }
                other => Err(format!("unknown memory_manage action {other:?}; use read, list, upsert, or remove")),
            },
            "skill_manage" => match action.as_str() {
                "list" => {
                    let skills = crate::memory::list_skills(&scope).map_err(|e| e.to_string())?;
                    if skills.is_empty() {
                        Ok(format!("no {scope_label} skills"))
                    } else {
                        Ok(crate::memory::format_skills_index(&skills))
                    }
                }
                "read" => {
                    let slug = args["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or("name is required")?;
                    let sk = crate::memory::read_skill(&scope, slug).map_err(|e| e.to_string())?;
                    Ok(format!(
                        "name: {}\ndescription: {}\nversion: {}\npath: {}\n\n{}",
                        sk.name,
                        sk.description,
                        sk.version,
                        sk.path.display(),
                        sk.body
                    ))
                }
                "create" => {
                    let slug = args["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or("name is required")?;
                    let description = args["description"].as_str().unwrap_or("").trim().to_string();
                    let body = args["content"].as_str().unwrap_or("").to_string();
                    let tags = args["tags"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    let draft = crate::memory::SkillDraft {
                        name: slug.to_string(),
                        description,
                        tags,
                        body,
                    };
                    let sk = crate::memory::create_skill(&scope, slug, &draft).map_err(|e| e.to_string())?;
                    self.refresh_prompts();
                    Ok(format!("created {scope_label} skill {} v{} at {}", sk.slug, sk.version, sk.path.display()))
                }
                "patch" => {
                    let slug = args["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or("name is required")?;
                    let description = args.get("description").and_then(|v| v.as_str()).map(|s| s.trim().to_string());
                    let tags = args.get("tags").and_then(|v| v.as_array()).map(|arr| {
                        arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()
                    });
                    let body = if let Some(from) = args.get("old").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        let to = args.get("new").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        crate::memory::BodyPatch::ReplaceExact { from: from.to_string(), to }
                    } else if let Some(content) = args.get("content").and_then(|v| v.as_str()) {
                        crate::memory::BodyPatch::Overwrite(content.to_string())
                    } else if let Some(new_body) = args.get("new").and_then(|v| v.as_str()) {
                        crate::memory::BodyPatch::Overwrite(new_body.to_string())
                    } else {
                        crate::memory::BodyPatch::Keep
                    };
                    let patch = crate::memory::SkillPatch { name: None, description, tags, body };
                    let sk = crate::memory::patch_skill(&scope, slug, &patch).map_err(|e| e.to_string())?;
                    self.refresh_prompts();
                    Ok(format!("updated {scope_label} skill {} to v{}", sk.slug, sk.version))
                }
                "delete" => {
                    let slug = args["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or("name is required")?;
                    if crate::memory::delete_skill(&scope, slug).map_err(|e| e.to_string())? {
                        self.refresh_prompts();
                        Ok(format!("deleted {scope_label} skill {slug}"))
                    } else {
                        Err(format!("{scope_label} skill {slug:?} not found"))
                    }
                }
                other => Err(format!("unknown skill_manage action {other:?}; use list, read, create, patch, or delete")),
            },
            _ => Err(format!("unknown evolve tool {name}")),
        }
    }

    fn python_answer(&mut self, n: u64, yes: bool) {
        let Some((room, code, reply)) = self.py_wait.remove(&n) else { return };
        if yes {
            self.run_cell(room, code, reply);
        } else {
            let _ = reply.send(serde_json::json!({"error": "The person declined to run this cell. Ask them, or try something else."}));
        }
    }

    fn run_cell(&mut self, room: ThreadId, code: String, reply: crate::kernel::Reply) {
        let (cwd, admission) = match self.idx(room) {
            Some(i) => match self.kernel_admit(i, "python", &serde_json::json!({"code": &code})) {
                Ok(a) => (self.threads[i].meta.cwd.clone(), a),
                Err(e) => return drop(reply.send(serde_json::json!({"error": e}))),
            },
            None => return drop(reply.send(serde_json::json!({"error": "this room is gone"}))),
        };
        let reply = if let Some(a) = admission {
            let (tx, rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                if let Ok(v) = rx.await {
                    finish_tool(Some(a), "python", v, reply);
                }
            });
            tx
        } else {
            reply
        };
        if !self.kernels.get(&room).is_some_and(|k| k.alive()) {
            match crate::kernel::Kernel::start(&cwd) {
                Some(k) => {
                    self.kernels.insert(room, k);
                }
                None => return drop(reply.send(serde_json::json!({"error": "couldn't start python3"}))),
            }
        }
        if let Err(reply) = self.kernels[&room].run(code, reply) {
            self.kernels.remove(&room);
            let _ = reply.send(serde_json::json!({"error": "the python kernel exited; call again to start a fresh one"}));
        }
    }

    fn toggle_orchestrate(&mut self) {
        if self.focused().is_some_and(|t| t.meta.research) { return self.say("Research stays read-only"); }
        let i = self.root_of(self.focus);
        let t = &mut self.threads[i];
        t.meta.orchestrate = !t.meta.orchestrate;
        let on = t.meta.orchestrate;
        // Tools and instructions are fixed at spawn: an idle process restarts (resuming) on the next message.
        if t.tx.is_some() && !t.busy {
            t.tx = None;
            t.starting = false;
            t.asleep = t.resumable;
        }
        let busy = t.busy;
        self.save(i);
        self.say(match (on, busy) {
            (true, false) => "orchestrator on: the agent plans and delegates, workers do the work (from the next message)",
            (true, true) => "orchestrator on after this turn",
            (false, _) => "orchestrator off: the agent works directly again",
        });
    }

    fn say(&mut self, s: impl Into<String>) {
        self.flash = Some((s.into(), Instant::now()));
    }

    fn resolve_video_path(&self, raw: &str) -> PathBuf {
        let raw = raw.trim().trim_matches('"');
        if let Some(rest) = raw.strip_prefix("~/") {
            dirs::home_dir().unwrap_or_default().join(rest)
        } else {
            let p = PathBuf::from(raw);
            if p.is_absolute() { p } else { self.workspace_dir().join(p) }
        }
    }

    fn workspace_videos(&self) -> Vec<(String, u64)> {
        let root = self.workspace_dir().to_path_buf();
        if let Some((cached_root, at, list)) = self.video_cache.borrow().as_ref() {
            if cached_root == &root && at.elapsed() < Duration::from_secs(3) {
                return list.clone();
            }
        }
        let list = crate::video::discover_videos(&root);
        *self.video_cache.borrow_mut() = Some((root, Instant::now(), list.clone()));
        list
    }

    fn fmt_video_size(bytes: u64) -> String {
        if bytes >= 1_000_000_000 {
            format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
        } else if bytes >= 1_000_000 {
            format!("{:.1} MB", bytes as f64 / 1_000_000.0)
        } else if bytes >= 1_000 {
            format!("{} KB", bytes / 1_000)
        } else {
            format!("{bytes} B")
        }
    }

    fn video_choices(&self, query: &str) -> Vec<Item> {
        let q = query.trim().trim_matches('"');
        let items: Vec<Item> = self
            .workspace_videos()
            .into_iter()
            .map(|(rel, bytes)| {
                let ext = Path::new(&rel).extension().and_then(|e| e.to_str()).unwrap_or("video").to_ascii_lowercase();
                let detail = format!("{} · {ext}", Self::fmt_video_size(bytes));
                let cmd = format!("video \"{rel}\"");
                Item::new(rel, detail, Act::Run(cmd)).hint("play")
            })
            .collect();
        let mut filtered = menu::filter(items, q);
        if !q.is_empty() {
            let resolved = self.resolve_video_path(q);
            if resolved.is_file() {
                let exact = filtered.first().is_some_and(|i| i.label.eq_ignore_ascii_case(q) || self.resolve_video_path(&i.label) == resolved);
                if !exact {
                    filtered.insert(0, Item::new(q, "open path in popup", Act::Run(format!("video \"{q}\""))).hint("play"));
                }
            }
        }
        filtered
    }

    fn video_data(&self, m: &Menu) -> MenuData {
        let mut items = self.video_choices(&m.query);
        let q = m.query.trim().trim_matches('"');
        let has_videos = !items.is_empty();
        if !has_videos && !q.is_empty() {
            items.push(Item::new(format!("Open {q}"), "play path in popup", Act::Run(format!("video \"{q}\""))).hint("play"));
        }
        let placeholder = if has_videos || !q.is_empty() {
            "Search videos in this folder or type a path…"
        } else {
            "No videos in this folder · type a path to play…"
        };
        MenuData {
            items,
            placeholder: placeholder.into(),
            keys: vec![("↵".into(), "play".into()), ("↑↓".into(), "move".into()), ("esc".into(), "close".into())],
            ..Default::default()
        }
    }

    fn open_video(&mut self, raw: &str) {
        let path = self.resolve_video_path(raw);
        match crate::video::Play::open(&path) {
            Ok(play) => {
                self.say(format!("playing {} \u{00b7} space pauses \u{00b7} esc closes", play.title));
                self.video_area = None;
                self.video = Some(play);
            }
            Err(e) => self.say(e),
        }
    }

    /// Persist thread `i`: its row, plus only the blocks changed since the last save.
    fn save(&mut self, i: usize) {
        if let (Some(store), Some(t)) = (self.store.as_mut(), self.threads.get_mut(i)) {
            let from = if t.loaded { Some(t.dirty_from.min(t.blocks.len())) } else { None };
            if store.save_at(&t.meta, &t.blocks, from, t.updated).is_ok() {
                t.dirty_from = usize::MAX;
                self.search_store_epoch = self.search_store_epoch.wrapping_add(1);
            }
        }
    }

    /// Stop agent processes idle longer than `KILN_IDLE_MIN` (default 10) whose
    /// sessions resume, freeing their memory; returns when the next one falls due.
    /// A one-shot deadline, so an idle kiln still wakes zero times per second.
    pub fn reap(&mut self) -> Option<Duration> {
        let after = self.idle_after?;
        let mut next: Option<Duration> = None;
        // A room with a subagent still running keeps its process: stopping it would kill the agent.
        let running: Vec<ThreadId> =
            self.threads.iter().filter(|t| t.meta.lane.is_some() && t.meta.done.is_none()).filter_map(|t| t.meta.parent).collect();
        for t in &mut self.threads {
            if running.contains(&t.meta.id) {
                continue;
            }
            if t.tx.is_none() || t.busy || t.starting || !t.resumable || !t.approvals.is_empty() || !t.queue.is_empty() || !t.procs.is_empty() || t.meta.drive.as_ref().is_some_and(|d| !d.paused()) {
                continue;
            }
            let idle = t.since.elapsed().min(t.heard.elapsed());
            if idle >= after {
                t.tx = None; // closes the command channel; the provider task exits and kills the process
                t.asleep = true;
                self.dirty = true;
            } else {
                let left = after - idle;
                next = Some(next.map_or(left, |n| n.min(left)));
            }
        }
        next
    }

    /// Read a thread's transcript the first time it is needed.
    /// Who touched what, rebuilt from saved tool rows: the room and everything under it.
    pub fn scan_touched(&mut self, root: usize) {
        let id = self.threads[root].meta.id;
        let mut kin: Vec<usize> = vec![root];
        kin.extend((0..self.threads.len()).filter(|&j| self.threads[j].meta.parent == Some(id)));
        let mut found = Vec::new();
        for j in kin {
            self.ensure_loaded(j);
            let t = &self.threads[j];
            let role = if j == root { 0 } else if t.meta.lane.is_some() { 1 } else if t.delegated.is_some() || t.meta.helper { 3 } else { 2 };
            for b in &t.blocks {
                if let Block::Tool { title, detail, .. } = b {
                    if is_edit(title) && !detail.is_empty() {
                        found.push((detail.clone(), t.meta.kind.clone(), role));
                    }
                }
            }
        }
        let r = &mut self.threads[root];
        for f in found {
            if !r.touched.contains(&f) {
                r.touched.push(f);
            }
        }
    }

    pub fn ensure_loaded(&mut self, i: usize) {
        let Some(t) = self.threads.get_mut(i) else { return };
        if t.loaded {
            return;
        }
        let blocks = self.store.as_ref().and_then(|s| s.blocks(t.meta.id).ok()).unwrap_or_default();
        t.set_blocks(blocks);
    }

    pub fn save_sessions(&mut self) {
        for i in 0..self.threads.len() { self.save(i); }
    }

    pub fn save_all(&mut self) {
        let unused: Vec<usize> = (0..self.threads.len()).rev().filter(|&i| self.is_unused_room(i)).collect();
        for i in unused {
            self.drop_unused_room_at(i);
        }
        for i in 0..self.threads.len() {
            self.cancel_comparison(i);
            self.save(i);
        }
    }

    // ---------------------------------------------------------------- agents

    pub fn on_msg(&mut self, msg: Msg) {
        self.dirty = true;
        match msg {
            Msg::Attachment(result) => self.finish_attachment(result),
            Msg::Explorer(update) => self.explorer.update(update),
            Msg::FileTransfer(update) => match update {
                crate::file_transfer::Update::Notice(text) => self.say(text),
                crate::file_transfer::Update::Pasted { root, dir, files, error } => {
                    if let Some(last) = files.last() {
                        if root == self.explorer.root {
                            if matches!(self.view, View::Files)
                                && self.paste_dir(self.explorer.selected.as_deref()) == dir
                            {
                                if dir != root { self.explorer.expanded.insert(dir.clone()); }
                                self.explorer.selected = Some(last.clone());
                            }
                            self.explorer.read_folder(dir.clone(), &self.out);
                        }
                        let pasted = if files.len() == 1 { crate::file_transfer::name(last) } else { format!("{} files", files.len()) };
                        let folder = dir.strip_prefix(&root).ok().filter(|p| !p.as_os_str().is_empty())
                            .unwrap_or_else(|| root.file_name().map(Path::new).unwrap_or(&root));
                        let mut message = format!("Pasted {pasted} into {}", folder.display());
                        if let Some(e) = error { message.push_str(&format!(" · {e}")); }
                        self.say(message);
                    } else if let Some(e) = error {
                        self.say(e);
                    }
                }
            },
            Msg::Connection(serial, name, status) => {
                if serial == self.auth_serial {
                    let selected = self.welcome && self.connection.and_then(|i| self.installed.get(i)).is_some_and(|(n,_)| n == &name);
                    if selected {
                        self.connection_action = match status {
                            crate::connect::Status::Missing => 3,
                            crate::connect::Status::SignedOut => 1,
                            _ => 0,
                        };
                    }
                    let launch = selected && self.pending_connection.as_deref() == Some(name.as_str()) && status.can_reuse();
                    if self.pending_connection.as_deref() == Some(name.as_str()) { self.pending_connection = None; }
                    self.auth.insert(name, status);
                    if launch { self.click(Hit::ConnectStart, 0, 0); }
                }
            }
            Msg::Experiment(id, serial, event) => self.experiment_update(id, serial, event),
            Msg::EvolveProposal { room, serial, project, expected_rev, result } => {
                self.on_evolve_proposal(room, serial, project, expected_rev, result);
            }
            Msg::Routed(id, generation, ev) => {
                if self.idx(id).is_some_and(|i| self.threads[i].generation == generation) { self.on_agent(id, ev); }
            }
            Msg::Catalog(agent, models) => {
                self.discovering.remove(&agent);
                if !models.is_empty() {
                    self.catalog.insert(agent, models);
                    write_json("models.json", &self.catalog);
                    self.fix_effort();
                }
            }
            Msg::Agent(id, ev) => self.on_agent(id, ev),
            Msg::Usage(rows, off) => {
                if let View::Usage { rows: r, .. } = &mut self.view {
                    *r = Some((rows, off));
                }
            }
            Msg::DocList(root, list) => {
                if root == self.docs.root {
                    self.docs.entries = Some(list);
                }
            }
            Msg::Doc(serial, load) => {
                if serial == self.docs.serial {
                    if let Some(o) = &mut self.docs.open {
                        match load {
                            crate::doc::Load::Meta { title, pages } => {
                                o.title = title;
                                o.total = Some(pages);
                            }
                            crate::doc::Load::Page(n, md, figs) => {
                                if n == o.pages.len() {
                                    o.pages.push(md);
                                    o.figs.extend(figs);
                                }
                            }
                            crate::doc::Load::Failed(e) => {
                                o.installing = false;
                                o.err = Some(e);
                            }
                            crate::doc::Load::NeedsEngine => o.needs_engine = true,
                            crate::doc::Load::EngineReady => {
                                let (path, page) = (o.path.clone(), o.at_page.map(|p| p + 1));
                                self.open_doc(path, page);
                                self.say("PDFium is installed; PDFs read from now on");
                            }
                        }
                    }
                }
            }
            Msg::Imports(found) => {
                if found.is_empty() {
                    self.say("no agent sessions for this project");
                } else {
                    self.imports = found;
                    self.open_menu(MenuKind::Import);
                }
            }
            Msg::Worktrees(res) => {
                let is_main_dirty = res.as_ref().ok().is_some_and(|raw| raw.iter().any(|w| w.is_main && !w.bare && w.dirty));
                let items = res.as_ref().ok().map(|raw| self.build_worktree_items(raw.clone()));
                if let View::Worktrees { items: slot, sel, main_dirty, confirm_merge, confirm_remove, busy, error, .. } = &mut self.view {
                    *busy = false;
                    match res {
                        Ok(_) => {
                            let list = items.unwrap_or_default();
                            *main_dirty = is_main_dirty;
                            *sel = (*sel).min(list.len().saturating_sub(1));
                            if let Some(p) = confirm_merge.as_ref() {
                                if !list.iter().any(|it| &it.wt.path == p) {
                                    *confirm_merge = None;
                                }
                            }
                            if let Some(p) = confirm_remove.as_ref() {
                                if !list.iter().any(|it| &it.wt.path == p) {
                                    *confirm_remove = None;
                                }
                            }
                            *slot = Some(list);
                        }
                        Err(e) => {
                            *error = Some(e);
                            if slot.is_none() {
                                *slot = Some(Vec::new());
                            }
                        }
                    }
                }
            }
            Msg::WorktreeDone { removed, res } => {
                let repo = match &self.view {
                    View::Worktrees { repo, .. } => repo.clone(),
                    _ => None,
                };
                match res {
                    Ok(msg) => {
                        if let Some(removed_path) = removed {
                            let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                            let rem_canon = canon(&removed_path);
                            if let Some(main_dir) = repo.or_else(|| git::root(&self.cwd)) {
                                let main_branch = git::branch(&main_dir);
                                let mut updated = Vec::new();
                                for (i, t) in self.threads.iter_mut().enumerate() {
                                    if canon(&t.meta.cwd) == rem_canon {
                                        if t.tx.is_some() {
                                            t.tx = None;
                                            t.starting = false;
                                            t.asleep = true;
                                        }
                                        t.meta.cwd = main_dir.clone();
                                        t.meta.branch = main_branch.clone();
                                        updated.push(i);
                                    }
                                }
                                for i in updated {
                                    self.save(i);
                                }
                            }
                        }
                        self.say(msg);
                    }
                    Err(e) => {
                        if let View::Worktrees { error, busy, .. } = &mut self.view {
                            *error = Some(e.clone());
                            *busy = false;
                        }
                        self.say(e);
                    }
                }
                self.refresh_worktrees();
            }
            Msg::GitGraph { repo, all_branches, hidden, res } => {
                let should_load = if let View::GitGraph(st) = &mut self.view {
                    if st.repo.as_ref() == Some(&repo) && st.all_branches == all_branches && st.hidden_branches == hidden {
                        st.busy = false;
                        match res {
                            Ok((commits, rows, available_refs)) => {
                                let prev_hash = {
                                    let filtered = st.filtered_commits();
                                    filtered.get(st.sel).and_then(|&i| st.commits.get(i)).map(|c| c.hash.clone())
                                };
                                st.commits = commits;
                                st.rows = rows;
                                st.available_refs = available_refs;
                                st.error = None;
                                let filtered = st.filtered_commits();
                                st.sel = prev_hash
                                    .and_then(|h| st.commits.iter().position(|c| c.hash == h))
                                    .and_then(|at| filtered.iter().position(|&i| i == at))
                                    .unwrap_or(0);
                                if !filtered.is_empty() {
                                    st.sel = st.sel.min(filtered.len() - 1);
                                }
                                st.detail = None;
                                st.detail_loading = None;
                                st.detail_open && !st.commits.is_empty()
                            }
                            Err(e) => {
                                st.error = Some(e);
                                false
                            }
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if should_load {
                    self.load_graph_detail();
                }
            }
            Msg::GitBranchDone { repo, renamed, res } => {
                match res {
                    Ok(msg) => {
                        if let Some((old, new)) = renamed {
                            let update_hidden = |st: &mut GitGraphState| {
                                if st.repo.as_ref() == Some(&repo) && st.hidden_branches.remove(&old) {
                                    st.hidden_branches.insert(new.clone());
                                }
                            };
                            if let View::GitGraph(st) = &mut self.view {
                                update_hidden(st);
                            }
                            for st in &mut self.parked_graph {
                                update_hidden(st);
                            }
                            for t in &mut self.threads {
                                if t.meta.branch.as_deref() == Some(old.as_str())
                                    && crate::git::root(&t.meta.cwd).as_ref() == Some(&repo)
                                {
                                    t.meta.branch = Some(new.clone());
                                }
                            }
                        }
                        self.say(msg);
                        if matches!(&self.view, View::GitGraph(st) if st.repo.as_ref() == Some(&repo)) {
                            self.refresh_git_graph();
                        }
                    }
                    Err(e) => self.say(e),
                }
            }
            Msg::GitGraphDetail { repo, hash, res } => {
                if let View::GitGraph(st) = &mut self.view {
                    if st.repo.as_ref() == Some(&repo) && st.detail_loading.as_deref() == Some(hash.as_str()) {
                        st.detail_loading = None;
                        match res {
                            Ok(detail) => {
                                st.detail = Some(detail);
                                st.file_sel = 0;
                                st.file_scroll = 0;
                                st.diff_scroll = 0;
                                st.diff_cache = None;
                                st.error = None;
                            }
                            Err(e) => {
                                st.detail = None;
                                st.error = Some(e);
                            }
                        }
                    }
                }
            }
            Msg::Base(id, tree) => {
                if let Some(i) = self.idx(id) {
                    self.threads[i].base = Some(tree);
                }
            }
            Msg::Live(id, mode, text) => {
                let Some(i) = self.idx(id) else { return };
                let t = &mut self.threads[i];
                t.diffing = false;
                if mode == DiffMode::Turn {
                    let stat = diff_stat(&text);
                    t.live = (stat.0 > 0).then_some(stat);
                }
                let rail_mode = if t.base.is_some() && !self.rail_all { DiffMode::Turn } else { DiffMode::All };
                if mode == rail_mode {
                    t.files = file_stats(&text);
                }
                let again = std::mem::take(&mut t.diff_again);
                if let View::Diff { tid, text: shown, cache, mode: view_mode, sel, scroll, preview, confirm, .. } = &mut self.view {
                    if *tid == id && *view_mode == mode && *shown != text {
                        let old = diff_targets(shown);
                        let path = old.get(*sel).map(|t| &t.path);
                        let old_file = path.and_then(|p| old.iter().find(|t| t.kind == DiffKind::File && &t.path == p));
                        let offset = old_file.map_or(0, |file| {
                            let base = cache.as_ref().map_or(file.line, |(_, lines)| lines.partition_point(|(r, _)| *r < file.line));
                            scroll.saturating_sub(base)
                        });
                        let next = diff_targets(&text);
                        if let Some((i, file)) = next.iter().enumerate().find(|(_, t)| t.kind == DiffKind::File && path == Some(&t.path)) {
                            *sel = i;
                            let base = cache.as_ref()
                                .filter(|_| old_file.is_some_and(|f| f.line == file.line))
                                .map_or(file.line, |(_, lines)| lines.partition_point(|(r, _)| *r < file.line));
                            *scroll = base + offset;
                        } else {
                            *sel = 0;
                            *scroll = 0;
                            *preview = false;
                            self.diff_list_top = None;
                        }
                        *shown = text;
                        *cache = None;
                        *confirm = false;
                    }
                }
                if again {
                    self.refresh_live(id);
                }
            }
            Msg::Delegate(req, reply) if req["op"].as_str().is_some_and(|o| crate::tools::NAMES.contains(&o)) => {
                self.tool_call(&req, reply);
                self.dirty = true;
            }
            Msg::Delegate(req, reply) if req["op"].as_str().is_some_and(|o| crate::integrations::NAMES.contains(&o)) => {
                self.tool_call(&req, reply);
                self.dirty = true;
            }
            Msg::Delegate(req, reply) if req["op"].as_str().is_some_and(|o| crate::todo::EVOLVE_TOOLS.contains(&o) || o == "octopus") => {
                self.tool_call(&req, reply);
                self.dirty = true;
            }
            Msg::Delegate(req, reply) if req["op"] == "python" => {
                self.python_cell(&req, reply);
                self.dirty = true;
            }
            Msg::Delegate(req, reply) => {
                let name = req["op"].as_str().unwrap_or("").to_string();
                let room: ThreadId = req["room"].as_str().and_then(|s| s.parse().ok()).or_else(|| req["room"].as_u64()).unwrap_or(0);
                if let Some(i) = self.idx(room) {
                    match self.kernel_admit(i, &name, &req) {
                        Ok(a) => finish_tool(a, &name, self.delegate(&req), reply),
                        Err(e) => {
                            let _ = reply.send(serde_json::json!({"error": e}));
                        }
                    }
                } else {
                    let _ = reply.send(self.delegate(&req));
                }
                self.dirty = true;
            }
            Msg::ToolChunk { room, key, detail, chunk } => {
                let pos = self.resolve_bash_block(room, &key, &detail);
                if let Some(i) = self.idx(room) {
                    let root = self.root_of(i);
                    let last_line = if let Some(j) = pos {
                        if let Block::Tool { output, .. } = &mut self.threads[i].blocks[j] {
                            crate::tools::append_tailed(output, &chunk, crate::tools::CAP);
                            let last = output.lines().rev().map(|l| strip_ansi(l)).find(|l| !l.trim().is_empty());
                            self.threads[i].touch(j);
                            last
                        } else {
                            None
                        }
                    } else {
                        chunk.lines().rev().map(|l| strip_ansi(l)).find(|l| !l.trim().is_empty())
                    };
                    if let Some(last) = last_line {
                        if self.threads[root].procs.iter().any(|p| p.0 == key) {
                            self.threads[root].proc_tail.insert(key, (None, last));
                        }
                    }
                    self.dirty = true;
                }
            }
            Msg::ToolDone { room, key } => {
                self.bash_procs.remove(&key);
                self.bash_routes.remove(&key);
                if let Some(i) = self.idx(room) {
                    let root = self.root_of(i);
                    self.threads[root].procs.retain(|p| p.0 != key);
                    self.threads[root].proc_tail.remove(&key);
                    self.dirty = true;
                }
            }
            Msg::Check(id, serial, ok, out) => {
                if !self.checks.get(&id).is_some_and(|(current, _)| *current == serial) { return; }
                self.checks.remove(&id);
                if let Some(i) = self.idx(id) {
                    self.goal_checked(i, ok, out);
                }
            }
            Msg::Note(text) => {
                // Multi-line status lands in the room; one line (or no room) flashes.
                let f = self.focus;
                match self.threads.get_mut(f) {
                    Some(t) if text.contains('\n') => t.push(Block::Notice(text)),
                    _ => self.say(text.replace('\n', " · ")),
                }
                // Notes come from /connect's background checks: re-read what's linked.
                self.refresh_linked();
                self.dirty = true;
            }
            Msg::Linked(l) => {
                self.linked = Some(l);
                self.dirty = true;
            }
            Msg::SearchResults { id, query, epoch, hits } => {
                if id == self.search_cache.in_flight_id
                    && self.search_cache.query == query
                    && self.search_cache.epoch == epoch
                {
                    self.search_cache.db_hits = hits;
                    self.search_cache.merged = merge_search_hits(
                        &self.search_cache.in_memory,
                        &self.search_cache.db_hits,
                        60,
                    );
                }
            }
            Msg::UpdateAvailable(rel) => {
                self.update_available = Some(rel);
                self.dirty = true;
            }
            Msg::UpdateStage(st) => {
                if let crate::update::Stage::Done { already_latest: false, .. } = &st {
                    self.update_available = None;
                }
                self.update_stage = Some(st);
                self.dirty = true;
            }
            Msg::Weather { query, result } => {
                self.weather_in_flight = false;
                if query != self.weather_loc {
                    // A location change supersedes an in-flight fetch; its data
                    // must never become the cached location for future refreshes.
                    self.weather_at = None;
                    return;
                }
                self.weather_at = Some(Instant::now());
                let announce = std::mem::take(&mut self.weather_announce);
                match result {
                    Ok(w) => {
                        let summary = w.summary();
                        let (from_scenery, from_look) = self.shown_scene();
                        let from_pin = self.shown_pin();
                        let prev = self.look.weather;
                        self.weather = Some(w);
                        self.tick_look();
                        if self.motion_ok && self.scenery && prev.is_none() && self.look.weather.is_some() {
                            self.begin_fade(from_scenery, from_pin, from_look);
                        }
                        if announce {
                            self.say(format!("weather: {summary}"));
                        }
                        self.dirty = true;
                    }
                    Err(e) => {
                        if announce {
                            self.say(format!("weather unavailable: {e}"));
                        }
                    }
                }
            }
            Msg::FileContents(Ok(text)) => {
                copy_text(&text);
                self.say("copied file contents");
            }
            Msg::FileContents(Err(e)) => self.say(format!("couldn't copy file contents: {e}")),
            Msg::SideFile(serial, result) => {
                if let Some(sf) = self.file_by_serial(serial) {
                    sf.layout = None;
                    sf.edit = None;
                    sf.dirty = false;
                    sf.discard_armed = false;
                    sf.csv = match (&result, crate::csv::delim_of(&sf.path)) {
                        (Ok(crate::explorer::Preview::Text(text)), Some(delim)) => {
                            let sheet = crate::csv::Sheet::parse(&text.contents, delim);
                            let sel_row = usize::from(sheet.rows.len() > 1);
                            Some(CsvView {
                                sheet,
                                sel_row,
                                sel_col: 0,
                                col_offset: 0,
                                col_widths: Vec::new(),
                                editing: None,
                                confirm_del: None,
                            })
                        }
                        _ => None,
                    };
                    if let (Ok(crate::explorer::Preview::Text(text)), Some(line)) = (&result, sf.target_line) {
                        if let Some(csv) = &mut sf.csv {
                            let max_r = csv.sheet.rows.len().saturating_sub(1);
                            csv.sel_row = line.saturating_sub(1).min(max_r);
                            sf.scroll = csv.sel_row.saturating_sub(2);
                        } else {
                            let total = text.contents.lines().count();
                            sf.scroll = line.saturating_sub(1).min(total.saturating_sub(1));
                        }
                    }
                    sf.preview = Some(result);
                    sf.shown_scroll = sf.scroll as f32;
                    sf.shown_pan_x = sf.pan_x as f32;
                    self.spawn_side_file_pdf_prefetch();
                    self.dirty = true;
                }
            }
            Msg::SideFilePdfPage { serial, page, result } => {
                if let Some(sf) = self.file_by_serial(serial)
                    && let Some(Ok(crate::explorer::Preview::PdfDoc(book))) = &mut sf.preview
                {
                    book.loading.remove(&page);
                    match result {
                        Ok(pic) if page < book.pictures.len() => {
                            book.pictures[page] = Some(pic);
                            book.errors.remove(&page);
                            book.trim_far(book.current_page, 28);
                        }
                        Ok(_) => {}
                        Err(e) => {
                            book.errors.insert(page, e);
                        }
                    }
                    if book.loading.is_empty() {
                        self.spawn_side_file_pdf_prefetch();
                    }
                    self.dirty = true;
                }
            }
            Msg::GitDone(id, res) => {
                let flash = match &res {
                    Ok(s) => s.lines().next().unwrap_or("done").to_string(),
                    Err(e) => e.lines().next().unwrap_or("git error").to_string(),
                };
                if let Some(i) = self.idx(id) {
                    let t = &mut self.threads[i];
                    match res {
                        Ok(s) => t.push(Block::Notice(s)),
                        Err(e) => t.push(Block::Error(e)),
                    }
                    self.save(i);
                }
                if matches!(self.view, View::Diff { .. }) {
                    self.say(flash);
                }
                self.refresh_live(id);
            }
        }
    }

    fn on_agent(&mut self, id: ThreadId, ev: AgentEvent) {
        let Some(i) = self.idx(id) else { return };
        self.ensure_loaded(i);
        let bucket = self.bucket();
        let focused = i == self.focus;
        let auto_now = self.auto_of(i);
        let t = &mut self.threads[i];
        match ev {
            AgentEvent::Ready { session, resumable } => {
                crate::perf::mark("ready", id);
                t.starting = false;
                t.resumable = resumable;
                t.asleep = false;
                if !session.is_empty() {
                    t.meta.session = Some(session);
                }
                self.save(i);
            }
            AgentEvent::TextDelta(s) => {
                crate::perf::mark("delta", s.len() as u64);
                t.heard = Instant::now();
                t.first_at.get_or_insert(t.heard);
                t.out_bytes += s.len();
                t.trail.add(bucket, s.len() as f32);
                t.append_text(&s);
            }
            AgentEvent::Break => t.break_text(),
            AgentEvent::ThinkingDelta(s) => {
                t.first_at.get_or_insert_with(Instant::now);
                t.out_bytes += s.len();
                t.trail.add(bucket, s.len() as f32 * 0.5);
                t.append_thinking(&s);
            }
            AgentEvent::ToolStart { id, title, detail } => {
                t.heard = Instant::now();
                t.first_at.get_or_insert(t.heard);
                t.trail.add(bucket, 60.0);
                let (title, detail) = kiln_tool_label(title, detail);
                let edits = is_edit(&title);
                let who = (t.meta.kind.clone(), if t.meta.lane.is_some() { 1 } else if t.delegated.is_some() || t.meta.helper { 3 } else if t.meta.parent.is_some() { 2 } else { 0 });
                let path = detail.clone();
                t.push(Block::Tool { id, title, detail, state: ToolState::Running, output: String::new() });
                if edits && !path.is_empty() {
                    let root = self.root_of(i);
                    let r = &mut self.threads[root];
                    if !r.touched.iter().any(|(p, k, w)| *p == path && *k == who.0 && *w == who.1) {
                        r.touched.push((path, who.0, who.1));
                    }
                }
            }
            AgentEvent::ToolEnd { id, ok, output } => {
                t.trail.add(bucket, 30.0);
                if let Some(j) = t.blocks.iter().rposition(|b| matches!(b, Block::Tool { id: bid, .. } if *bid == id)) {
                    if let Block::Tool { state, output: o, .. } = &mut t.blocks[j] {
                        *state = if ok { ToolState::Ok } else { ToolState::Failed };
                        if !output.is_empty() {
                            *o = output;
                        }
                    }
                    t.touch(j);
                }
                if t.meta.lane.is_none() {
                    let room = t.meta.id;
                    self.refresh_live(room);
                }
                // An agent may have used kiln's todo tools; the table is tiny.
                self.reload_todos();
            }
            AgentEvent::Approval(mut req) => {
                if req.allow.is_some() && t.meta.research {
                    if let Some(value) = req.choices.iter().find(|c| c.key == 'n').map(|c| c.value.clone())
                        && let Some(tx) = &t.tx
                    {
                        let _ = tx.send(Cmd::Answer { token: req.token, value });
                    }
                    t.push(Block::Notice("Research refused a request outside its web tools".into()));
                    return;
                }
                // An orchestrator (codex, ACP) runs read-only: kiln refuses what it asks to do itself.
                if req.allow.is_some() && self.orchestrating(i) && !matches!(self.threads[i].meta.kind, Kind::Claude) {
                    if let Some(no) = req.choices.iter().find(|c| c.key == 'n').map(|c| c.value.clone()) {
                        let t = &mut self.threads[i];
                        t.push(Block::Notice(format!("refused · {} · orchestrator hands this to a worker", provider::one_line(&req.title, 80))));
                        if let Some(tx) = &t.tx {
                            let _ = tx.send(Cmd::Answer { token: req.token, value: no });
                        }
                        return;
                    }
                }
                if req.allow.is_some() && self.auto_of(i) {
                    self.auto_answer(i, req);
                    return;
                }
                if req.allow.is_some() {
                    req.choices.push(Choice { key: 'f', label: "allow everything in this room".into(), value: serde_json::json!("kiln_full") });
                }
                let t = &mut self.threads[i];
                t.trail.add(bucket, 80.0);
                t.approvals.push_back(req);
                if focused {
                    self.deferred = false;
                } else {
                    bell();
                }
            }
            AgentEvent::ApprovalGone => t.approvals.clear(),
            AgentEvent::Spend { cost, tokens } => {
                t.meta.spend += cost;
                if let Some(n) = tokens {
                    // Codex counts per thread; a fresh process restarts at 0.
                    t.meta.tokens = t.meta.tokens.max(n);
                }
            }
            AgentEvent::TurnDone { usage } => {
                crate::perf::mark("done", id);
                // Full access changed mid-turn: codex restarts (resuming) with the new sandbox next time.
                if t.resumable && ((matches!(t.meta.kind, Kind::Codex) && t.full_proc != auto_now) || (t.tx.is_some() && (t.orch_proc != t.meta.orchestrate || t.py_proc != t.meta.python || t.oct_proc != t.meta.octopus.on || t.oct_gen_proc != t.octopus_gen))) {
                    t.tx = None;
                    t.asleep = true;
                }
                let stopped = std::mem::take(&mut t.interrupting);
                if stopped {
                    t.push(Block::Notice("interrupted".into()));
                }
                t.busy = false;
                t.since = Instant::now();
                t.updated = unix_now();
                let sent = t.sent_at.take();
                let first = t.first_at.take();
                let elapsed = sent.map(|s| t.since.duration_since(s).as_secs_f32());
                let out_bytes = t.out_bytes;
                let token_delta = t.meta.tokens.saturating_sub(t.turn_tokens);
                let usage_tok = parse_usage_tokens(usage.as_deref());
                if let (Some(sent), Some(first)) = (sent, first) {
                    let secs = t.since.duration_since(first).as_secs_f32();
                    // ~4 bytes per token: an estimate, labelled as one.
                    let rate = if secs > 0.3 { format!(" · ~{:.0} tok/s", out_bytes as f32 / 4.0 / secs) } else { String::new() };
                    t.pace = Some(format!("first word {:.1}s{rate}", first.duration_since(sent).as_secs_f32()));
                }
                if usage.is_some() {
                    t.usage = usage;
                }
                for j in 0..t.blocks.len() {
                    if let Block::Tool { state: s @ ToolState::Running, .. } = &mut t.blocks[j] {
                        *s = ToolState::Failed;
                        t.touch(j);
                    }
                }
                if let Some(c) = t.stream.take() {
                    t.touch(c.block);
                }
                t.unread = !focused;
                // A standing run that found nothing leaves no trace: only "checked" moves on.
                if let Some(from) = t.run_from.take() {
                    let reply = match t.blocks.last() {
                        Some(Block::Assistant(a)) => a.clone(),
                        _ => String::new(),
                    };
                    let posted = self.cards.iter().any(|c| c.room == id && c.at >= t.meta.standing.as_ref().map_or(0, |s| s.last));
                    let t = &mut self.threads[i];
                    let note = if !stopped && !posted && crate::standing::says_nothing(&reply) {
                        t.truncate(from);
                        t.unread = false;
                        "nothing new"
                    } else if posted {
                        "brought a card"
                    } else {
                        "reported"
                    };
                    if let Some(st) = &mut t.meta.standing {
                        st.note = note.into();
                    }
                }
                let t = &mut self.threads[i];
                if !stopped {
                    if let Some(secs) = elapsed {
                        let has_answer = t.blocks.get(t.turn_from..).is_some_and(|bs| {
                            bs.iter().any(|b| matches!(b, Block::Assistant(_) | Block::Tool { .. } | Block::Thinking(_)))
                        });
                        if has_answer {
                            let (tokens, estimated) = if token_delta > 0 {
                                (token_delta, false)
                            } else if let Some(tok) = usage_tok {
                                (tok, false)
                            } else if out_bytes > 0 {
                                ((out_bytes as u64).div_ceil(4), true)
                            } else {
                                (0, false)
                            };
                            let seed = t.blocks.len().wrapping_add(secs as usize);
                            t.push(Block::Notice(format_turn_summary(seed, secs, tokens, estimated)));
                        }
                    }
                }
                t.turn_tokens = t.meta.tokens;
                t.turn_from = t.blocks.len();
                let next = (!t.queue.is_empty()).then(|| t.queue.remove(0));
                self.save(i);
                self.refresh_live(id);
                self.delegate_done(i, if stopped { "stopped" } else { "done" });
                if !stopped {
                    self.maybe_auto_evolve(i);
                }
                if let Some((text, images)) = next {
                    self.send_prompt(i, text, images);
                } else if stopped || !self.wake(id) {
                    self.drive_after_turn(i, stopped);
                }
            }
            AgentEvent::Quota(q) => t.quota = Some(q),
            AgentEvent::Limits(w) => {
                // Plan windows belong to the account, so every room of this agent shares them.
                let name = t.meta.kind.name().to_string();
                if self.limits.get(&name) != Some(&w) {
                    self.limits.insert(name, w);
                    write_json("limits.json", &self.limits);
                }
            }
            AgentEvent::Context { used, size } => t.ctx = Some((used, size)),
            AgentEvent::Models(m) => {
                let name = t.meta.kind.name().to_string();
                t.models = m.clone();
                if self.catalog.get(&name) != Some(&m) {
                    self.catalog.insert(name, m);
                    write_json("models.json", &self.catalog);
                    self.fix_effort();
                }
            }
            AgentEvent::Notice(s) => t.push(Block::Notice(s)),
            AgentEvent::Error(e) => {
                if !t.interrupting {
                    t.failed = true;
                    t.push(Block::Error(e));
                }
            }
            AgentEvent::Plan(steps) => t.plan = steps,
            AgentEvent::ProcStart { key, command } => {
                t.procs.retain(|p| p.0 != key);
                t.procs.push((key, command, Instant::now()));
            }
            AgentEvent::ProcDone { key } => t.procs.retain(|p| p.0 != key),
            AgentEvent::Exited(why) => {
                // A restarted thread already has a live sender; this exit is the old process.
                if t.tx.as_ref().is_some_and(|tx| !tx.is_closed()) {
                    return;
                }
                t.procs.clear();
                t.tx = None;
                t.busy = false;
                t.starting = false;
                t.approvals.clear();
                let was = t.delegated;
                if why != "stopped" {
                    t.failed = true;
                    t.push(Block::Error(format!("{} {why}", t.meta.kind.name())));
                    // A crashed agent should not be woken again and again by its loop or goal.
                    if let Some(d) = t.meta.drive.as_mut().filter(|d| !d.paused()) {
                        d.set_paused(true);
                        t.push(Block::Notice("agent exited; loop/goal paused".into()));
                    }
                }
                if was.is_some() {
                    self.delegate_done(i, "failed");
                }
                // Questions this room was asking on another agent's behalf go with it.
                for d in self.delegs.values_mut().filter(|d| d.room == id && d.state == DState::Asking) {
                    d.state = DState::Declined;
                }
                self.save(i);
                self.cancel_bash_for(id);
                for j in self.lanes(id) {
                    let l = &mut self.threads[j];
                    if l.meta.lane.is_some() && l.meta.done.is_none() {
                        l.meta.done = Some(false);
                        l.busy = false;
                        self.save(j);
                    }
                }
            }
            AgentEvent::LaneStart { key, title, agent, prompt } => {
                if self.lane(id, &key).is_some() {
                    return;
                }
                let n = self.next_id;
                self.next_id += 1;
                let p = &self.threads[i].meta;
                let meta = ThreadMeta {
                    id: n,
                    title: if title.is_empty() { agent.clone() } else { title },
                    kind: p.kind.clone(),
                    model: Some(agent),
                    cwd: p.cwd.clone(),
                    branch: p.branch.clone(),
                    session: None,
                    bili: false,
                    effort: None,
                    spend: 0.0,
                prior: 0.0,
                    tokens: 0,
                    parent: Some(id),
                    lane: Some(key),
                    done: None,
            stopped: false,
                    delegate: true,
                    auto: false,
                    orchestrate: false,
                    python: false,
                    native: false,
                    research: false,
                    drive: None,
                    standing: None,
                    helper: false,
                    folder: None,
                    octopus: Default::default(),
                };
                let mut l = Thread::new(meta, Vec::new(), true);
                if !prompt.is_empty() {
                    l.push(Block::User(prompt));
                }
                l.busy = true;
                l.since = Instant::now();
                l.updated = unix_now();
                self.threads.push(l);
                let j = self.threads.len() - 1;
                self.save(j);
            }
            AgentEvent::Lane { key, ev } => {
                self.threads[i].trail.add(bucket, 20.0);
                let Some(j) = self.lane(id, &key) else { return };
                let refresh = matches!(*ev, AgentEvent::ToolEnd { .. } | AgentEvent::TurnDiff);
                match *ev {
                    ev @ (AgentEvent::TextDelta(_)
                    | AgentEvent::Break
                    | AgentEvent::ThinkingDelta(_)
                    | AgentEvent::ToolStart { .. }
                    | AgentEvent::ToolEnd { .. }
                    | AgentEvent::Notice(_)
                    | AgentEvent::Error(_)) => {
                        let lid = self.threads[j].meta.id;
                        self.on_agent(lid, ev);
                    }
                    _ => {}
                }
                if refresh {
                    self.refresh_live(id);
                }
            }
            AgentEvent::LaneDone { key, ok, summary } => {
                let Some(j) = self.lane(id, &key) else { return };
                let shown = self.on_screen(j);
                let l = &mut self.threads[j];
                for b in 0..l.blocks.len() {
                    if let Block::Tool { state: s @ ToolState::Running, .. } = &mut l.blocks[b] {
                        *s = ToolState::Failed;
                        l.touch(b);
                    }
                }
                if l.stopped {
                    if !l.meta.stopped {
                        l.meta.stopped = true;
                        l.push(Block::Notice("stopped".into()));
                    }
                } else if !summary.is_empty() {
                    l.push(Block::Notice(summary));
                }
                l.meta.done = Some(ok);
                l.busy = false;
                l.since = Instant::now();
                l.updated = unix_now();
                l.unread = !shown;
                self.save(j);
                self.refresh_live(id);
            }
            AgentEvent::TurnDiff => self.refresh_live(id),
        }
    }

    /// Whether thread `i` (or the room it belongs to) has full access.
    pub fn auto_of(&self, i: usize) -> bool {
        self.threads.get(self.root_of(i)).is_some_and(|t| t.meta.auto)
    }

    /// Allow one request for a full-access room, with its allow-once answer only, so
    /// switching full access off later leaves no standing trust behind in the agent.
    /// A tool call already has a row in the transcript. Writing "wants to" beside it
    /// turned every turn into a permission log, so only a handoff (no tool row) keeps a line.
    fn auto_answer(&mut self, i: usize, req: ApprovalReq) {
        let Some(value) = req.allow.clone() else { return };
        if let Some(n) = req.token.get("kiln_delegate").and_then(|v| v.as_u64()) {
            self.delegate_answer(n, true);
            return;
        }
        if let Some(n) = req.token.get("kiln_python").and_then(|v| v.as_u64()) {
            self.python_answer(n, true);
            return;
        }
        if let Some(n) = req.token.get("kiln_tool").and_then(|v| v.as_u64()) {
            self.tool_answer(n, &serde_json::json!(true));
            return;
        }
        if let Some(tx) = &self.threads[i].tx {
            let _ = tx.send(Cmd::Answer { token: req.token, value });
        }
    }

    /// Turn full access on or off for the room thread `i` belongs to.
    fn set_auto(&mut self, i: usize, on: bool) {
        let root = self.root_of(i);
        if self.threads.get(i).is_some_and(|t| t.meta.research) {
            return self.say("Research stays read-only");
        }
        if self.threads.get(root).is_none_or(|t| t.meta.auto == on) {
            return;
        }
        self.threads[root].meta.auto = on;
        self.save(root);
        let id = self.threads[root].meta.id;
        let mut family = self.lanes(id);
        family.push(root);
        for &j in &family {
            if on {
                // Whatever is already waiting in the room and its lanes goes through now.
                let pending: Vec<ApprovalReq> = std::mem::take(&mut self.threads[j].approvals).into_iter().collect();
                for req in pending {
                    if req.allow.is_some() {
                        self.auto_answer(j, req);
                    } else {
                        self.threads[j].approvals.push_back(req);
                    }
                }
            }
            // Codex takes its sandbox at start: an idle process restarts (and resumes) on the next message.
            let t = &mut self.threads[j];
            if matches!(t.meta.kind, Kind::Codex) && t.tx.is_some() && !t.busy && !t.starting && t.resumable {
                t.tx = None;
                t.asleep = true;
            }
        }
        self.say(if on {
            "full access on for this room: agents ask for nothing, questions still come to you"
        } else {
            "full access off: agents ask before acting again"
        });
    }

    /// Lanes (side chats and subagents) of room `id`, by index.
    pub fn lanes(&self, id: ThreadId) -> Vec<usize> {
        let mut v: Vec<usize> = (0..self.threads.len()).filter(|&j| self.threads[j].meta.parent == Some(id)).collect();
        v.sort_by_key(|&j| self.threads[j].meta.id); // birth order, however the store returned them
        v
    }

    fn lane(&self, id: ThreadId, key: &str) -> Option<usize> {
        self.threads.iter().position(|t| t.meta.parent == Some(id) && t.meta.lane.as_deref() == Some(key))
    }

    /// Top-level room a thread belongs to.
    pub fn root_of(&self, i: usize) -> usize {
        match self.threads.get(i).and_then(|t| t.meta.parent).and_then(|p| self.idx(p)) {
            Some(r) => r,
            None => i,
        }
    }

    /// Running subagents plus working side chats under room `i`.
    pub fn lanes_busy(&self, id: ThreadId) -> usize {
        self.threads.iter().filter(|t| t.meta.parent == Some(id) && (t.busy || t.starting)).count()
    }

    fn on_screen(&self, j: usize) -> bool {
        let id = self.threads[j].meta.id;
        j == self.focus || self.split == Some(id) || self.left == Some(id)
    }

    fn prepare_spec(&mut self, i: usize) -> Spec {
        // Orchestrator rooms plan and delegate; helpers of anyone do the work themselves.
        let t = &self.threads[i];
        let research = t.meta.research;
        let orchestrate = !research && t.meta.orchestrate && t.delegated.is_none() && t.meta.lane.is_none() && t.meta.parent.is_none();
        // Python mode follows the room (helpers follow the room that asked for them).
        let py = !research && self.python_of(i) && crate::kernel::available();
        let t = &self.threads[i];
        let mut instructions = if orchestrate {
            crate::drive::orchestrate(t.meta.kind.name(), matches!(t.meta.kind, Kind::Claude))
        } else if t.delegated.is_some() {
            crate::drive::WORKER.to_string()
        } else {
            (!research && t.meta.delegate).then(|| crate::drive::DELEGATE.to_string()).unwrap_or_default()
        };
        // The main agent of an orchestrator room never gets Python; its workers do.
        let py_here = py && !(orchestrate && !matches!(t.meta.kind, Kind::Claude));
        if py && !orchestrate {
            instructions.push('\n');
            instructions.push_str(crate::drive::PYTHON);
        }
        let oct = !research && t.meta.octopus.on && t.delegated.is_none() && t.meta.lane.is_none() && t.meta.parent.is_none();
        if oct {
            instructions.push('\n');
            instructions.push_str(&crate::octopus::prompt(&t.meta.octopus));
            instructions.push('\n');
            instructions.push_str(&crate::kern::grant_line(&self.kernel_dir(t.meta.id)));
        }
        if !research && t.meta.session.is_none() {
            if let Some(context) = t.handoff.clone().or_else(|| self.store.as_ref().and_then(|s| s.handoff(t.meta.id))) {
                instructions.push_str("\nContinue this conversation. Earlier messages are context, subject to current user instructions.\n");
                instructions.push_str(&context);
            }
        }
        let mut spec = Spec {
            kind: t.meta.kind.clone(),
            cwd: t.meta.cwd.clone(),
            model: t.meta.model.clone(),
            bili: !research && t.meta.bili,
            // `fork:<id>` (persisted) means: still a copy of <id> waiting for its own session.
            resume: t.meta.session.as_deref().map(|s| s.strip_prefix("fork:").unwrap_or(s).to_string()),
            effort: t.meta.effort.clone(),
            fork: t.meta.session.as_deref().is_some_and(|s| s.starts_with("fork:")),
            instructions: (!instructions.is_empty()).then_some(instructions),
            harness: None,
            link: Vec::new(),
            full: false,
            orchestrate,
            python: py,
            native: !research && t.meta.native,
            research,
            discover: false,
        };
        if research {
            return spec;
        }
        // Rooms can hand work to other agents through kiln; delegated rooms cannot (one level deep).
        let delegated = t.delegated.is_some();
        let room = t.meta.id;
        let project_id = self.project_for(&spec.cwd);
        spec.harness = crate::provider::build_harness_spec(self.store.as_ref(), &spec.kind, &project_id, &spec.cwd);
        spec.full = self.auto_of(i);
        self.threads[i].full_proc = spec.full;
        self.threads[i].orch_proc = spec.orchestrate;
        self.threads[i].py_proc = py;
        self.threads[i].oct_proc = oct;
        self.threads[i].oct_gen_proc = self.threads[i].octopus_gen;
        // kiln is the harness: its own tools replace the CLI's (python mode has just the kernel).
        let own_tools = !spec.native && !py && !orchestrate;
        if !delegated || py_here || own_tools {
            if let Some(sock) = self.socket() {
                spec.link = vec![("KILN_SOCK".into(), sock.display().to_string()), ("KILN_ROOM".into(), room.to_string())];
                if py_here {
                    spec.link.push(("KILN_PY".into(), "1".into()));
                }
                if own_tools {
                    spec.link.push(("KILN_TOOLS".into(), "1".into()));
                }
                if oct {
                    spec.link.push(("KILN_OCTOPUS".into(), "1".into()));
                }
                if !delegated {
                    spec.link.push(("KILN_AGENTS".into(), "1".into()));
                    let mut ins = spec.instructions.take().unwrap_or_default();
                    ins.insert_str(0, &format!("{}\n", crate::drive::KILN_HINT));
                    spec.instructions = Some(ins);
                }
            }
        }
        spec
    }

    fn ensure_running(&mut self, i: usize) {
        if self.threads[i].tx.is_some() {
            return;
        }
        let spec = self.prepare_spec(i);
        let t = &mut self.threads[i];
        t.starting = true;
        t.asleep = false;
        if !t.busy {
            t.since = Instant::now();
        }
        crate::perf::mark("spawn", t.meta.id);
        t.generation += 1;
        let (id, generation, out) = (t.meta.id, t.generation, self.out.clone());
        let (relay, mut events) = tokio::sync::mpsc::unbounded_channel();
        t.tx = Some(provider::spawn(id, spec, relay));
        tokio::spawn(async move {
            while let Some(Msg::Agent(_, event)) = events.recv().await {
                if out.send(Msg::Routed(id, generation, event)).is_err() { break; }
            }
        });
    }

    fn send_prompt(&mut self, i: usize, text: String, images: Vec<String>) {
        self.send_as(i, text, images, None);
    }

    /// A correction for the turn already running. The transcript shows it, and the
    /// turn clock, the scroll position and the queue stay as they are.
    fn send_steer(&mut self, i: usize, text: String, images: Vec<String>) {
        self.ensure_running(i);
        let said = text.split(ATTACHED).next().unwrap_or(&text).to_string();
        let t = &mut self.threads[i];
        t.push(Block::User(said));
        for p in &images {
            t.push(Block::Image(p.clone()));
        }
        if let Some(tx) = &t.tx {
            let _ = tx.send(Cmd::Steer { text, images });
        }
        self.say("steered; it lands at the next step");
        self.save(i);
    }

    /// A turn kiln starts on the agent's behalf (a helper's result coming back): the room
    /// shows `notice`, not a message from the person, and the title stays.
    fn send_kiln(&mut self, i: usize, notice: String, text: String) {
        self.send_as(i, text, Vec::new(), Some(notice));
    }

    fn send_as(&mut self, i: usize, mut text: String, images: Vec<String>, notice: Option<String>) {
        if notice.is_none() && !self.threads[i].meta.research {
            if let Some(extra) = self.take_message_triggers(i) {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&extra);
            }
        }
        // Orchestrator mode is fixed at spawn: a process started under the other mode
        // (for example before the room's first message) restarts first.
        let t = &mut self.threads[i];
        let want = t.meta.orchestrate && t.delegated.is_none() && t.meta.lane.is_none() && t.meta.parent.is_none();
        let py_want = self.python_of(i) && crate::kernel::available();
        let t = &mut self.threads[i];
        let oct_want = t.meta.octopus.on && t.delegated.is_none() && t.meta.lane.is_none() && t.meta.parent.is_none();
        if t.tx.is_some() && !t.busy && (t.orch_proc != want || t.py_proc != py_want || t.oct_proc != oct_want || t.oct_gen_proc != t.octopus_gen) {
            t.tx = None;
            t.starting = false;
            t.asleep = t.resumable;
        }
        self.ensure_running(i);
        let bucket = self.bucket();
        let t = &mut self.threads[i];
        // "hello" is a poor name: while the title is a short greeting and the room
        // is young, a longer message renames it.
        let users = t.blocks.iter().filter(|b| matches!(b, Block::User(_))).count();
        // What the person typed: the attached-file list is for the agent only.
        let said = text.split(ATTACHED).next().unwrap_or(&text).to_string();
        let weak = t.meta.title.split_whitespace().count() < 4 && users < 3 && !t.renamed;
        if notice.is_none() && t.meta.title.starts_with("new ")
            || notice.is_none() && (weak && said.split_whitespace().count() > t.meta.title.split_whitespace().count() && !said.trim_start().starts_with('/'))
        {
            t.meta.title = provider::one_line(&said, 40);
        }
        t.failed = false;
        t.interrupting = false;
        t.busy = true;
        t.since = Instant::now();
        t.updated = unix_now();
        t.sent_at = Some(t.since);
        t.first_at = None;
        t.out_bytes = 0;
        t.turn_tokens = t.meta.tokens;
        t.scroll = 0;
        t.heard = Instant::now();
        t.trail.add(bucket, 20.0);
        match &notice {
            Some(n) => t.push(Block::Notice(n.clone())),
            // The file list is for the agent; the room shows the files as chips.
            None => t.push(Block::User(said)),
        }
        for p in &images {
            t.push(Block::Image(p.clone()));
        }
        t.turn_from = t.blocks.len();
        // Baseline for this turn's diff: whatever is on disk now is not the agent's doing.
        if !t.meta.research && t.meta.parent.is_none() && crate::git::root(&t.meta.cwd).is_some() {
            t.live = None;
            if !self.rail_all {
                t.files.clear();
            }
            let (id, dir, out) = (t.meta.id, t.meta.cwd.clone(), self.out.clone());
            tokio::task::spawn_blocking(move || {
                if let Ok(tree) = git::snapshot(&dir) {
                    let _ = out.send(Msg::Base(id, tree));
                }
            });
        }
        if let Some(tx) = &t.tx {
            let _ = tx.send(Cmd::Prompt { text, images });
        }
        crate::perf::mark("send", t.meta.id);
        self.save(i);
        crate::perf::mark("saved", 0);
    }

    fn new_thread(&mut self, kind: Kind, model: Option<String>, worktree: bool, bili: bool, cwd: Option<PathBuf>) -> usize {
        self.new_thread_with(kind, model, None, worktree, bili, cwd, None)
    }

    fn new_thread_with(
        &mut self,
        kind: Kind,
        model: Option<String>,
        effort: Option<String>,
        worktree: bool,
        bili: bool,
        cwd: Option<PathBuf>,
        folder: Option<i64>,
    ) -> usize {
        let i = self.create_thread(kind, model, effort, worktree, bili, cwd, folder, None);
        self.ensure_running(i);
        self.save(i);
        i
    }

    fn create_thread(
        &mut self,
        kind: Kind,
        model: Option<String>,
        effort: Option<String>,
        worktree: bool,
        bili: bool,
        cwd: Option<PathBuf>,
        folder: Option<i64>,
        question: Option<&str>,
    ) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        let mut cwd = cwd.unwrap_or_else(|| self.cwd.clone());
        let mut branch = git::root(&cwd).and_then(|_| git::branch(&cwd));
        if worktree {
            match git::root(&cwd) {
                Some(root) => match git::add_worktree(&root, &format!("t{id}")) {
                    Ok((path, b)) => {
                        cwd = path;
                        branch = Some(b);
                    }
                    Err(e) => self.say(format!("worktree failed: {e}")),
                },
                None => self.say("not a git repo; worktree skipped"),
            }
        }
        let meta = ThreadMeta {
            id,
            title: question.map_or_else(|| format!("new {}", kind.name()), |q| format!("Research: {}", provider::one_line(q, 46))),
            kind,
            model,
            cwd,
            branch,
            session: None,
            bili,
            effort,
            spend: 0.0,
                prior: 0.0,
            tokens: 0,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: question.is_none(),
            auto: false,
            orchestrate: false, // new rooms are a plain single session; the person switches modes
            python: false,
            native: false,
            research: question.is_some(),
            drive: None,
            standing: None,
            helper: false,
            folder,
            octopus: Default::default(),
        };
        let mut t = Thread::new(meta, Vec::new(), true);
        if question.is_some() {
            t.renamed = true;
            t.push(Block::Notice(if crate::research::firecrawl_enabled() {
                "Research · public web only. Firecrawl is enabled; public queries and URLs you render can be sent there."
            } else {
                "Research · public web only. Search terms go to the search provider; no local project context is attached."
            }.into()));
        } else if bili && !provider::which("bili") {
            t.push(Block::Error("bili not found; install with: npm install -g billion-context --prefix=~/.local".into()));
        } else if bili && t.meta.kind == Kind::Claude {
            t.push(Block::Notice("routing through billion-context; Claude Remote Control is unavailable in this mode".into()));
        }
        self.threads.push(t);
        let i = self.threads.len() - 1;
        self.set_focus(i);
        self.focus
    }

    fn start_research(&mut self, raw: &str) {
        let (agent, question) = match crate::research::parse(raw) {
            Ok(parsed) => parsed,
            Err(help) => return self.say(help),
        };
        let current = self.focused();
        let supported = |kind: &Kind| matches!(kind, Kind::Claude | Kind::Codex) && provider::which(kind.name());
        let kind = agent.or_else(|| current.map(|t| t.meta.kind.clone()).filter(supported))
            .or_else(|| [Kind::Codex, Kind::Claude].into_iter().find(supported));
        let Some(kind) = kind.filter(supported) else {
            return self.say("Research needs an installed, signed-in Codex or Claude Code CLI");
        };
        let model = current.filter(|t| t.meta.kind == kind).and_then(|t| t.meta.model.clone());
        let effort = current.filter(|t| t.meta.kind == kind).and_then(|t| t.meta.effort.clone());
        let cwd = current.map(|t| t.meta.cwd.clone());
        let folder = self.threads.get(self.root_of(self.focus)).and_then(|t| t.meta.folder);
        self.welcome = false;
        let i = self.create_thread(kind, model, effort, false, false, cwd, folder, Some(question));
        self.select_workspace_tab(WorkspaceTab::Chat);
        self.send_prompt(i, question.to_owned(), Vec::new());
    }

    fn is_unused_room(&self, i: usize) -> bool {
        let Some(t) = self.threads.get(i) else { return false };
        if !t.loaded
            || t.meta.parent.is_some()
            || t.meta.lane.is_some()
            || t.meta.helper
            || t.delegated.is_some()
            || t.turns > 0
            || t.busy
            || !t.queue.is_empty()
            || !t.procs.is_empty()
            || !t.approvals.is_empty()
            || t.renamed
            || t.parked_file.is_some()
            || self.side_file.as_ref().is_some_and(|sf| sf.owner == Some(t.meta.id))
            || t.meta.drive.is_some()
            || t.meta.standing.is_some()
            || t.handoff.is_some()
            || self.comparisons.contains_key(&t.meta.id)
            || self.threads.iter().any(|c| c.meta.parent == Some(t.meta.id))
        {
            return false;
        }
        let live_draft = i == self.focus && (!self.input.trim().is_empty() || !self.attach.is_empty());
        if live_draft || !t.draft.trim().is_empty() || !t.draft_attach.is_empty() || self.attachment_room == Some(Some(t.meta.id)) {
            return false;
        }
        !t.blocks.iter().any(|b| !matches!(b, Block::Notice(_)))
    }

    fn drop_unused_room_at(&mut self, root: usize) {
        let id = self.threads[root].meta.id;
        self.cancel_comparison(root);
        let t = self.threads.remove(root);
        self.kernels.remove(&t.meta.id);
        self.cancel_bash_for(t.meta.id);
        if let Some((_, check)) = self.checks.remove(&t.meta.id) {
            check.abort();
        }
        if let Some((_, job)) = self.evolve_jobs.remove(&t.meta.id) {
            job.abort();
        }
        if let Some(s) = self.store.as_mut() {
            let _ = s.delete(id);
        }
        self.search_store_epoch = self.search_store_epoch.wrapping_add(1);
        if self.room_menu.as_ref().is_some_and(|m| m.room == id) {
            self.room_menu = None;
        }
        if self.focus > root {
            self.focus -= 1;
        } else if self.focus == root {
            self.focus = self.top().last().copied().unwrap_or(0);
            self.sync_file_tab();
        }
    }

    fn prune_focused_unused_room(&mut self) {
        if self.threads.is_empty() {
            return;
        }
        let root = self.root_of(self.focus);
        if !self.is_unused_room(root) {
            return;
        }
        self.drop_unused_room_at(root);
        let gone_panel = |x: Option<ThreadId>, threads: &[Thread]| x.is_some_and(|x| !threads.iter().any(|t| t.meta.id == x));
        if gone_panel(self.split, &self.threads) || gone_panel(self.left, &self.threads) || self.threads.len() < 2 {
            self.close_panel();
        }
        self.input.clear();
        self.cursor = 0;
        self.attach.clear();
        if !self.threads.is_empty() {
            self.ensure_loaded(self.focus);
            self.unstash(self.focus);
            self.sync_side_panel(None);
        }
    }

    fn set_focus(&mut self, i: usize) {
        if i < self.threads.len() {
            let changed = i != self.focus;
            let (old_root_id, old_cwd) = if changed {
                self.threads.get(self.focus).map_or((None, None), |t| {
                    let r = self.root_of(self.focus);
                    let _ = t;
                    (Some(self.threads[r].meta.id), Some(self.threads[r].meta.cwd.clone()))
                })
            } else {
                (None, None)
            };
            if changed {
                self.clear_selection();
                self.stash();
            }
            let id = self.threads[i].meta.id;
            let root = self.root_of(i);
            let new_root_id = self.threads[root].meta.id;
            if i != root {
                // A lane opens in the side panel, beside its room.
                self.left = Some(new_root_id);
                self.split = Some(id);
                self.launcher = false;
            } else if self.launcher {
                self.left = Some(id);
            } else if self.left != Some(id) && self.split != Some(id) && self.workspace_tab().is_some() {
                // Another room, and the panel was a chat beside the one we left.
                // A todo, diff or other view stays where it is.
                self.close_panel();
            }
            if changed {
                if let Some(old_id) = old_root_id.filter(|&oid| oid != new_root_id) {
                    if self.left != Some(old_id) && self.split != Some(old_id) {
                        if let Some(old_idx) = self.idx(old_id).filter(|&idx| self.is_unused_room(idx)) {
                            self.drop_unused_room_at(old_idx);
                        }
                    }
                }
            }
            let i = self.idx(id).unwrap_or(0);
            self.focus = i;
            self.sync_file_tab();
            if changed {
                self.side_scroll = None;
                self.unstash(i);
            }
            self.ensure_loaded(i);
            if changed {
                self.refresh_prompts();
            }
            self.threads[i].unread = false;
            self.deferred = false;
            let root_now = self.root_of(i);
            if !(i == root_now && !matches!(self.view, View::Chat)) {
                if self.workspace_view_open() {
                    self.select_workspace_tab(WorkspaceTab::Chat);
                } else {
                    self.view = View::Chat;
                }
            } else if changed && (self.workspace_view_open() || old_root_id != Some(self.threads[root_now].meta.id)) {
                self.sync_side_panel(old_cwd.as_deref());
            }
            if i != root_now {
                let lane = self.threads[i].meta.id;
                self.note_dock(DockTab::Lane(lane));
            }
        }
    }

    fn sync_side_panel(&mut self, old_cwd: Option<&Path>) {
        let r = self.root_of(self.focus);
        let Some(t) = self.threads.get(r) else { return };
        let new_id = t.meta.id;
        let new_cwd = t.meta.cwd.clone();
        let dir_changed = old_cwd != Some(new_cwd.as_path());
        let proj_changed = if dir_changed {
            let new_proj = self.project_for(&new_cwd);
            old_cwd.map(|d| self.project_for(d)).as_deref() != Some(new_proj.as_str())
        } else {
            false
        };
        enum Action {
            None,
            Files,
            Diff,
            Docs,
            Todo,
            Worktrees,
            GitGraph,
        }
        let action = match &mut self.view {
            View::Chat => Action::None,
            View::Files => {
                if self.explorer.root != new_cwd {
                    Action::Files
                } else {
                    Action::None
                }
            }
            View::Diff { tid, text, scroll, cache, mode, sel, preview, confirm, nav } => {
                if *tid != new_id {
                    let has_turn = self.threads[r].base.is_some() && !self.rail_all;
                    if *mode == DiffMode::Turn && !has_turn {
                        *mode = DiffMode::All;
                    }
                    *tid = new_id;
                    *text = "looking at changes…".into();
                    *scroll = 0;
                    *cache = None;
                    *sel = 0;
                    *preview = false;
                    *confirm = false;
                    *nav = false;
                    Action::Diff
                } else {
                    Action::None
                }
            }
            View::Docs { sel, scroll } => {
                if self.docs.root != new_cwd {
                    *sel = 0;
                    *scroll = 0;
                    Action::Docs
                } else {
                    Action::None
                }
            }
            View::Todo { all, sel, scroll } => {
                if !*all && proj_changed {
                    *sel = 0;
                    *scroll = 0;
                }
                Action::Todo
            }
            View::Worktrees { repo, .. } => {
                let next_repo = git::root(&new_cwd);
                if *repo != next_repo {
                    Action::Worktrees
                } else {
                    Action::None
                }
            }
            View::GitGraph(st) => {
                let next_repo = git::root(&new_cwd);
                if st.repo != next_repo {
                    Action::GitGraph
                } else {
                    Action::None
                }
            }
            View::Usage { all, scroll, .. } => {
                if !*all && proj_changed {
                    *scroll = 0;
                }
                Action::None
            }
            View::File => Action::None,
        };
        match action {
            Action::None => {}
            Action::Files => {
                self.explorer.close_preview();
                self.explorer.load(new_cwd, &self.out);
            }
            Action::Diff => {
                self.diff_list_top = None;
                self.diff_jump = None;
                self.refresh_live(new_id);
            }
            Action::Docs => self.open_docs(),
            Action::Todo => self.reload_todos(),
            Action::Worktrees => self.open_worktrees(),
            Action::GitGraph => self.open_git_graph(),
        }
    }

    /// Park the composer's contents on the thread that has the keyboard.
    fn stash(&mut self) {
        if let Some(t) = self.threads.get_mut(self.focus) {
            t.draft = std::mem::take(&mut self.input);
            t.draft_cur = self.cursor;
            t.draft_attach = std::mem::take(&mut self.attach);
        }
        self.cursor = 0;
        self.hist = None;
    }

    fn unstash(&mut self, i: usize) {
        if let Some(t) = self.threads.get_mut(i) {
            self.input = std::mem::take(&mut t.draft);
            self.cursor = t.draft_cur.min(self.input.len());
            self.attach = std::mem::take(&mut t.draft_attach);
        }
    }

    pub fn close_panel(&mut self) {
        self.split = None;
        self.left = None;
        self.launcher = false;
    }

    /// The side panel: left room, and its thread (`None` = the Open launcher).
    pub fn panel(&self) -> Option<(usize, Option<usize>)> {
        let l = self.left.and_then(|id| self.idx(id))?;
        if self.launcher {
            return Some((l, None));
        }
        Some((l, Some(self.split.and_then(|id| self.idx(id))?)))
    }

    /// ctrl-\: close the panel, or open the launcher in it.
    fn toggle_panel(&mut self) {
        if self.split.is_some() || self.launcher {
            if let Some(l) = self.left.and_then(|id| self.idx(id)) {
                self.set_focus(l);
            }
            self.close_panel();
            return;
        }
        if self.threads.is_empty() {
            self.say("start a room first; type anything");
            return;
        }
        let root = self.root_of(self.focus);
        self.set_focus(root);
        self.left = Some(self.threads[root].meta.id);
        self.launcher = true;
    }

    /// Launcher keys; true if the key was the launcher's.
    fn launcher_key(&mut self, k: KeyEvent) -> bool {
        let KeyCode::Char(c) = k.code else {
            if k.code == KeyCode::Esc {
                self.launcher = false;
                self.left = None;
                return true;
            }
            return false;
        };
        // Plain letters are always typing. Shortcuts need alt (the panel's buttons
        // send alt+letter when clicked), so a message never turns into an action.
        if k.modifiers != KeyModifiers::ALT || !DOCK_ITEMS.iter().any(|item| item.2 == c) {
            return false;
        }
        self.launcher = false;
        match c {
            's' => self.open_lane(false, None, None),
            'k' => self.open_lane(true, None, None),
            'c' => self.open_changes(),
            'g' => self.open_git_graph(),
            'f' => self.open_files(),
            'u' => self.open_usage(),
            'h' => self.find_imports(),
            'r' => self.pair_room(),
            't' => self.open_todo(),
            'd' => self.open_docs(),
            // Details is a page of the panel itself.
            _ => {
                self.dock_details = !self.dock_details;
                self.launcher = true;
                return true;
            }
        }
        if !self.launcher && self.split.is_none() {
            self.left = None;
        }
        true
    }

    /// Jump to the lane that most needs the user, else cycle.
    /// Next or previous top-level room (lanes are reached from their room).
    fn focus_step(&mut self, dir: isize) {
        let rooms = self.top();
        if rooms.is_empty() {
            return;
        }
        let here = self.root_of(self.focus);
        let k = rooms.iter().position(|&r| r == here).unwrap_or(0) as isize;
        let i = rooms[(k + dir).rem_euclid(rooms.len() as isize) as usize];
        self.set_focus(i);
    }

    /// Top-level rooms, by index.
    pub fn top(&self) -> Vec<usize> {
        (0..self.threads.len()).filter(|&j| self.threads[j].meta.parent.is_none()).collect()
    }

    /// ctrl-l: through the focused room's lanes and back to the room.
    fn lane_step(&mut self) {
        let Some(t) = self.threads.get(self.focus) else { return };
        let root = self.root_of(self.focus);
        let mut ring = vec![root];
        ring.extend(self.lanes(self.threads[root].meta.id));
        if ring.len() == 1 {
            self.say(format!("no lanes yet: /side for a side chat, /fork to branch this {}", t.meta.kind.name()));
            return;
        }
        let k = ring.iter().position(|&r| r == self.focus).unwrap_or(0);
        self.set_focus(ring[(k + 1) % ring.len()]);
    }

    /// Take a room off the list, or just the side chat in focus.
    /// Archived keeps it for /archived; otherwise it is deleted for good.
    pub fn remove_room(&mut self, i: usize, archive: bool) {
        if self.threads.get(i).is_some_and(|t| t.meta.parent.is_some()) {
            self.remove_lane(i, archive);
            return;
        }
        let root = self.root_of(i);
        let archive = archive && !self.is_unused_room(root);
        let id = self.threads[root].meta.id;
        let title = self.threads[root].meta.title.clone();
        let keep = self.threads.get(self.focus).map(|t| t.meta.id).filter(|&f| f != id && self.threads[self.focus].meta.parent != Some(id));
        let mut gone: Vec<usize> = (0..self.threads.len()).filter(|&j| j == root || self.threads[j].meta.parent == Some(id)).collect();
        if archive {
            for &j in &gone {
                self.save(j);
            }
        }
        gone.sort_unstable_by(|a, b| b.cmp(a));
        for j in gone {
            self.cancel_comparison(j);
            let t = self.threads.remove(j);
            self.kernels.remove(&t.meta.id);
            self.cancel_bash_for(t.meta.id);
            if let Some((_, check)) = self.checks.remove(&t.meta.id) {
                check.abort();
            }
            if let Some((_, job)) = self.evolve_jobs.remove(&t.meta.id) {
                job.abort();
            }
        }
        if let Some(s) = self.store.as_mut() {
            let _ = if archive { s.set_archived(id, true) } else { s.delete(id) };
        }
        self.search_store_epoch = self.search_store_epoch.wrapping_add(1);
        if self.room_menu.as_ref().is_some_and(|m| m.room == id) {
            self.room_menu = None;
        }
        let gone_panel = |x: Option<ThreadId>, threads: &[Thread]| x.is_some_and(|x| !threads.iter().any(|t| t.meta.id == x));
        if gone_panel(self.split, &self.threads) || gone_panel(self.left, &self.threads) || self.threads.len() < 2 {
            self.close_panel();
        }
        // Stay where you were; if that was the room that went, land on the next newest.
        self.focus = keep.and_then(|k| self.idx(k)).or_else(|| self.top().last().copied()).unwrap_or(0);
        self.sync_file_tab();
        self.view = View::Chat;
        if self.threads.is_empty() {
            self.welcome = true;
            self.connection = None;
            self.welcome_at = Instant::now();
        } else {
            self.ensure_loaded(self.focus);
            self.unstash(self.focus);
        }
        self.say(if archive { format!("archived {title} · /archived brings it back") } else { format!("deleted {title}") });
    }

    /// Archive or delete one side chat. The room it hangs off stays open.
    fn remove_lane(&mut self, i: usize, archive: bool) {
        let Some(t) = self.threads.get(i) else { return };
        let id = t.meta.id;
        let parent = t.meta.parent;
        let title = t.meta.title.clone();
        if archive {
            self.save(i);
        }
        self.cancel_comparison(i);
        let t = self.threads.remove(i);
        self.kernels.remove(&t.meta.id);
        self.cancel_bash_for(t.meta.id);
        if let Some((_, check)) = self.checks.remove(&t.meta.id) {
            check.abort();
        }
        if let Some((_, job)) = self.evolve_jobs.remove(&t.meta.id) {
            job.abort();
        }
        if let Some(s) = self.store.as_mut() {
            let _ = if archive { s.set_archived(id, true) } else { s.delete(id) };
        }
        self.search_store_epoch = self.search_store_epoch.wrapping_add(1);
        if self.room_menu.as_ref().is_some_and(|m| m.room == id) {
            self.room_menu = None;
        }
        if self.split == Some(id) || self.left == Some(id) {
            self.close_panel();
        }
        self.focus = parent.and_then(|p| self.idx(p)).or_else(|| self.top().last().copied()).unwrap_or(0);
        self.sync_file_tab();
        self.view = View::Chat;
        if self.threads.is_empty() {
            self.welcome = true;
            self.connection = None;
            self.welcome_at = Instant::now();
        } else {
            self.ensure_loaded(self.focus);
            self.unstash(self.focus);
        }
        self.say(if archive { format!("archived {title} \u{00b7} /archived brings it back") } else { format!("deleted {title}") });
    }

    /// Bring an archived room or side chat back and open it.
    pub fn restore_room(&mut self, id: ThreadId) {
        let parent = self.store.as_ref().and_then(|s| s.parent_of(id));
        let Some(s) = self.store.as_ref() else { return };
        let _ = s.set_archived(id, false);
        self.search_store_epoch = self.search_store_epoch.wrapping_add(1);
        self.load_room_into_memory(parent.unwrap_or(id));
        if let Some(i) = self.idx(id) {
            self.welcome = false;
            self.view = View::Chat;
            self.set_focus(i);
            self.threads[i].since = Instant::now();
            self.threads[i].updated = unix_now();
            self.save(i);
            let title = self.threads[i].meta.title.clone();
            self.say(format!("restored {title}"));
        }
    }

    fn load_room_into_memory(&mut self, id: ThreadId) {
        let Some(s) = self.store.as_ref() else { return };
        let Ok(saved) = s.load_room(id) else { return };
        let now = unix_now();
        for (m, updated) in saved {
            self.next_id = self.next_id.max(m.id + 1);
            if self.idx(m.id).is_none() {
                let stopped = m.stopped;
                let mut t = Thread::new(m, Vec::new(), false);
                t.stopped = stopped;
                t.updated = updated;
                let ago = Duration::from_secs(now.saturating_sub(updated));
                t.since = Instant::now().checked_sub(ago).unwrap_or(t.since);
                self.threads.push(t);
            }
        }
    }

    /// Fork room `i` into a chat of its own: same conversation so far, its own
    /// row in the list (not a lane beside the room).
    pub fn fork_room(&mut self, i: usize) {
        self.ensure_loaded(i);
        let root = &self.threads[self.root_of(i)].meta;
        let title = root.title.clone();
        let folder = root.folder;
        match self.open_lane_at(i, true, None, None, true) {
            Ok(j) => {
                let t = &mut self.threads[j];
                t.meta.parent = None;
                t.meta.folder = folder;
                t.meta.title = format!("{title} · fork");
                self.split = None;
                self.left = None;
                self.launcher = false;
                self.set_focus(j);
                self.save(j);
            }
            Err(e) => self.say(e),
        }
    }

    /// Run a room-menu action on the room it was opened on.
    pub fn room_act(&mut self, k: usize) {
        let Some(m) = self.room_menu.as_mut() else { return };
        let Some(i) = self.threads.iter().position(|t| t.meta.id == m.room) else {
            self.room_menu = None;
            return;
        };
        let what = ROOM_ACTIONS[k.min(ROOM_ACTIONS.len() - 1)].2;
        if what == "delete" && !m.confirm {
            m.confirm = true;
            m.sel = k;
            return;
        }
        self.room_menu = None;
        match what {
            "beside" => {
                let root = self.root_of(self.focus);
                if root == i {
                    return self.say("that's the room you're in");
                }
                self.view = View::Chat;
                self.left = Some(self.threads[root].meta.id);
                self.split = Some(self.threads[i].meta.id);
                self.launcher = false;
                self.ensure_loaded(i);
                self.set_focus(root);
            }
            "rename" => {
                if self.workspace_view_open() {
                    self.select_workspace_tab(WorkspaceTab::Chat);
                }
                self.set_focus(i);
                self.input = format!("/rename {}", self.threads[i].meta.title);
                self.cursor = self.input.len();
            }
            "fork" => self.fork_room(i),
            "copy" => {
                self.set_focus(i);
                self.ensure_loaded(i);
                self.copy_last();
            }
            "folder" => self.open_folders(Folders::Move(self.threads[i].meta.id)),
            "archive" => self.remove_room(i, true),
            "delete" => self.remove_room(i, false),
            _ => {}
        }
    }

    fn room_menu_key(&mut self, k: KeyEvent) {
        let n = ROOM_ACTIONS.len();
        let Some(m) = self.room_menu.as_mut() else { return };
        match k.code {
            KeyCode::Esc => self.room_menu = None,
            KeyCode::Up | KeyCode::BackTab => { m.sel = (m.sel + n - 1) % n; m.confirm = false; }
            KeyCode::Down | KeyCode::Tab => { m.sel = (m.sel + 1) % n; m.confirm = false; }
            KeyCode::Enter => { let s = m.sel; self.room_act(s); }
            KeyCode::Char(c) => {
                if let Some(p) = ROOM_ACTIONS.iter().position(|a| a.1 == c) {
                    self.room_act(p);
                }
            }
            _ => {}
        }
    }

    fn open_external_path(&mut self, path: &Path) {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let ok = std::process::Command::new(opener)
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        self.say(if ok { format!("opened {name} in its app") } else { format!("couldn't open {name}: no {opener}") });
    }

    fn paste_dir(&self, target: Option<&Path>) -> PathBuf {
        let tree = &self.explorer;
        let Some(path) = target else { return tree.root.clone() };
        if path == tree.root || tree.rows().iter().any(|(e, _)| e.path == path && e.kind == crate::explorer::Kind::Folder) {
            path.to_owned()
        } else {
            path.parent().unwrap_or(&tree.root).to_owned()
        }
    }

    fn file_transfer(&mut self, request: crate::file_transfer::Request) {
        let tx = self.file_transfers.get_or_insert_with(|| crate::file_transfer::start(self.out.clone()));
        if tx.send(request).is_err() {
            self.file_transfers = None;
            self.say("File transfer worker stopped · try again");
        }
    }

    fn paste_files(&mut self, dir: PathBuf, paths: Option<Vec<PathBuf>>) {
        self.file_transfer(crate::file_transfer::Request::Paste { root: self.explorer.root.clone(), dir, paths });
    }

    fn copy_file_contents(&mut self, path: PathBuf) {
        let out = self.out.clone();
        std::thread::spawn(move || {
            let result = crate::explorer::contents_to_copy(&path);
            let _ = out.send(Msg::FileContents(result));
        });
    }

    pub fn reveal_in_finder(&mut self, path: &Path) {
        let (prog, args) = reveal_command(path);
        let ok = std::process::Command::new(prog)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
        self.say(if ok { format!("revealed {name} in Finder") } else { format!("couldn't reveal {name}: no {prog}") });
    }

    fn file_target_at(&self, col: u16, row: u16) -> Option<(PathBuf, Option<usize>)> {
        let hit = |r: &Rect| col >= r.x && col < r.right() && row >= r.y && row < r.bottom();
        for (r, h) in self.hits.iter().rev() {
            if !hit(r) {
                continue;
            }
            match h {
                Hit::FileEntry(p) | Hit::FileSideOpen(p) | Hit::FileSideOpenFull(p) | Hit::FileOptions(p) | Hit::FileCopyContents(p) => {
                    return Some((p.clone(), None));
                }
                Hit::ChatFile { room, text } => {
                    if let Some(res) = self.resolve_file_ref(*room, text) {
                        return Some(res);
                    }
                }
                Hit::ChatLink { room, block, line, width, col: span_col } => {
                    let url = self.threads.get(*room).and_then(|t| match t.blocks.get(*block) {
                        Some(Block::Assistant(s)) | Some(Block::User(s)) | Some(Block::Notice(s)) => {
                            crate::md::link_at(s, *width as usize, &self.pal, *line, *span_col)
                        }
                        _ => None,
                    });
                    if let Some(url) = url.filter(|u| !u.starts_with("http://") && !u.starts_with("https://"))
                        && let Some(res) = self.resolve_file_ref(*room, &url)
                    {
                        return Some(res);
                    }
                }
                Hit::Run(cmd) if cmd.starts_with("file ") => {
                    let rel = cmd.trim_start_matches("file ");
                    let cand = self.workspace_dir().join(rel);
                    if cand.exists() {
                        return Some((cand, None));
                    }
                }
                Hit::DiffFile(k) => {
                    if let View::Diff { text, .. } = &self.view {
                        let targets = diff_targets(text);
                        if let Some(f) = targets.get(*k).filter(|t| t.kind == DiffKind::File) {
                            return Some((self.workspace_dir().join(&f.path), None));
                        }
                    }
                }
                Hit::GraphFile(idx) => {
                    if let View::GitGraph(st) = &self.view
                        && let Some(f) = st.detail.as_ref().and_then(|d| d.files.get(*idx))
                        && let Some(repo) = &st.repo
                    {
                        return Some((repo.join(&f.path), None));
                    }
                }
                Hit::Doc(k) => {
                    if let Some(e) = self.docs.entries.as_ref().and_then(|e| e.get(*k)) {
                        return Some((e.path.clone(), None));
                    }
                }
                Hit::PreviewImage(p) => {
                    let path = PathBuf::from(p);
                    if path.exists() {
                        return Some((path, None));
                    }
                }
                Hit::WorkspaceTab(WorkspaceTab::File)
                | Hit::FileSideFocus
                | Hit::FileSideCsvCell { .. }
                | Hit::FileSideTextClick { .. }
                | Hit::FilePdfPage(_)
                | Hit::FilePdfZoom(_)
                | Hit::FileSideExternal => {
                    if let Some(sf) = &self.side_file {
                        return Some((sf.path.clone(), None));
                    }
                }
                Hit::DockTab(i) => {
                    if self.dock_tabs.get(*i).is_some_and(|t| matches!(t, DockTab::File))
                        && let Some(sf) = &self.side_file
                    {
                        return Some((sf.path.clone(), None));
                    }
                }
                _ => {}
            }
        }
        if matches!(self.view, View::Files)
            && self.explorer.preview_area.is_some_and(|r| hit(&r))
            && let Some(p) = &self.explorer.preview_path
        {
            return Some((p.clone(), None));
        }
        None
    }

    pub fn file_act(&mut self, k: usize) {
        let Some(m) = self.file_menu.take() else { return };
        let acts = file_menu_actions(m.path.is_dir(), m.paste_dir.is_some());
        let Some(&(_, _, what)) = acts.get(k) else { return };
        if matches!(what, "side" | "full")
            && let Some(i) = m.room.and_then(|id| self.idx(id)).filter(|&i| i != self.focus)
        {
            self.set_focus(i);
        }
        match what {
            "reveal" => self.reveal_in_finder(&m.path),
            "contents" => self.copy_file_contents(m.path),
            "file" => self.file_transfer(crate::file_transfer::Request::Copy(m.path)),
            "paste" => { if let Some(dir) = m.paste_dir { self.paste_files(dir, None); } }
            "side" => self.open_file_side(m.path, m.line),
            "full" => self.open_file_mode(m.path, m.line, true),
            "open" => self.open_external_path(&m.path),
            "copy" => {
                copy_text(&m.path.display().to_string());
                let name = m.path.file_name().and_then(|n| n.to_str()).unwrap_or("path");
                self.say(format!("copied path ({name})"));
            }
            _ => {}
        }
    }

    fn file_menu_key(&mut self, k: KeyEvent) {
        let Some(m) = self.file_menu.as_ref() else { return };
        let acts = file_menu_actions(m.path.is_dir(), m.paste_dir.is_some());
        let n = acts.len();
        let Some(m) = self.file_menu.as_mut() else { return };
        match k.code {
            KeyCode::Esc => self.file_menu = None,
            KeyCode::Up | KeyCode::BackTab => m.sel = (m.sel + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => m.sel = (m.sel + 1) % n,
            KeyCode::Enter => {
                let s = m.sel;
                self.file_act(s);
            }
            KeyCode::Char(c) => {
                let c = c.to_ascii_lowercase();
                if let Some(p) = acts.iter().position(|a| a.1 == c) {
                    self.file_act(p);
                }
            }
            _ => {}
        }
    }

    pub fn open_archived(&mut self) {
        self.archived = self.store.as_ref().and_then(|s| s.archived().ok()).unwrap_or_default();
        self.welcome = false;
        self.open_menu(MenuKind::Archived);
    }

    /// Open the side panel's Open list with the keyboard on it.
    pub fn open_dock(&mut self) {
        if self.threads.is_empty() {
            return self.say("start a room first; type anything");
        }
        let root = self.root_of(self.focus);
        self.set_focus(root);
        self.view = View::Chat;
        self.split = None;
        self.left = Some(self.threads[root].meta.id);
        self.launcher = true;
        self.dock_keys = true;
        self.dock_sel = 0;
    }

    /// Is anything open in the side panel?
    pub fn dock_open(&self) -> bool {
        self.panel().is_some() || !matches!(self.view, View::Chat)
    }

    /// ⌘\: close whatever is in the side panel, or open its list.
    pub fn toggle_dock(&mut self) {
        if self.workspace_view_open() {
            self.select_workspace_tab(WorkspaceTab::Chat);
            return;
        }
        if self.dock_tabs.len() > 1 {
            if let Some(i) = self.dock_tabs.iter().position(|t| self.tab_live(t)) {
                self.close_dock_tab(i);
                return;
            }
        }
        if self.dock_tabs.len() == 1 && self.dock_tabs.first().is_some_and(|t| self.tab_live(t)) {
            self.dock_tabs.clear();
            self.dock_at = 0;
        }
        if !matches!(self.view, View::Chat) {
            self.view = View::Chat;
        } else if self.panel().is_some() {
            self.toggle_panel();
        } else {
            self.open_dock();
        }
        self.dock_keys = self.launcher;
    }

    pub fn tab_live(&self, tab: &DockTab) -> bool {
        match tab {
            DockTab::Lane(id) => matches!(self.view, View::Chat) && self.split == Some(*id),
            DockTab::Todo => matches!(self.view, View::Todo { .. }),
            DockTab::Docs => matches!(self.view, View::Docs { .. }),
            DockTab::File => matches!(self.view, View::File),
            DockTab::Usage => matches!(self.view, View::Usage { .. }),
            DockTab::Worktrees => matches!(self.view, View::Worktrees { .. }),
        }
    }

    fn note_dock(&mut self, tab: DockTab) {
        if let Some(i) = self.dock_tabs.iter().position(|t| *t == tab) {
            self.dock_at = i;
        } else {
            self.dock_tabs.push(tab);
            self.dock_at = self.dock_tabs.len() - 1;
        }
    }

    fn apply_dock(&mut self, tab: DockTab) {
        match tab {
            DockTab::Lane(id) => {
                if let Some(i) = self.idx(id) {
                    self.set_focus(i);
                }
            }
            DockTab::Todo => self.open_todo(),
            DockTab::Docs => self.open_docs(),
            DockTab::File => {
                self.launcher = false;
                if self.side_file.is_some() {
                    self.view = View::File;
                } else {
                    self.open_files();
                }
            }
            DockTab::Usage => self.open_usage(),
            DockTab::Worktrees => self.open_worktrees(),
        }
    }

    fn close_dock_tab(&mut self, i: usize) {
        if i >= self.dock_tabs.len() {
            return;
        }
        self.dock_tabs.remove(i);
        if self.dock_tabs.is_empty() {
            self.dock_at = 0;
            self.close_panel();
            self.view = View::Chat;
            self.dock_keys = false;
            return;
        }
        let next = i.min(self.dock_tabs.len() - 1);
        self.dock_at = next;
        let tab = self.dock_tabs[next];
        self.apply_dock(tab);
        self.dock_keys = self.launcher;
    }

    /// Pick an item of the Open list.
    pub fn dock_pick(&mut self, key: char) {
        self.dock_keys = false;
        self.launcher_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::ALT));
    }

    /// ⌘ shortcuts (and their ctrl twins): true when the key was one.
    fn app_key(&mut self, k: KeyEvent) -> bool {
        let cmd = k.modifiers.contains(KeyModifiers::SUPER);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let KeyCode::Char(c) = k.code else { return false };
        let c = c.to_ascii_lowercase();
        match c {
            // A new room on the agent you're with.
            'n' if cmd => match self.focused().map(|t| t.meta.kind.name().to_string()) {
                Some(agent) => self.slash(&format!("new {agent}")),
                None => self.slash("new"),
            },
            'w' if cmd => {
                if self.dock_open() && self.dock_keys {
                    self.toggle_dock();
                } else if self.workspace_view_open() {
                    self.select_workspace_tab(WorkspaceTab::Chat);
                } else if !self.threads.is_empty() {
                    self.remove_room(self.focus, true);
                }
            }
            'b' if cmd || ctrl => self.side_hidden = !self.side_hidden,
            '\\' if cmd => self.toggle_dock(),
            'd' if cmd => match self.view {
                View::Diff { .. } => self.select_workspace_tab(WorkspaceTab::Chat),
                _ => self.open_diff(),
            },
            'k' if cmd => self.open_menu(MenuKind::Palette),
            'f' if cmd => self.open_search(None),
            'e' if cmd => self.open_archived(),
            '[' if cmd => self.focus_step(-1),
            ']' if cmd => self.focus_step(1),
            '1'..='9' if cmd => {
                let tops = self.top();
                let rooms: Vec<usize> = if self.side_order.iter().all(|i| tops.contains(i)) && self.side_order.len() == tops.len() { self.side_order.clone() } else { tops };
                let n = c as usize - '1' as usize;
                // ⌘9 is always the last room, as in browsers.
                let pick = if c == '9' { rooms.last() } else { rooms.get(n) };
                if let Some(&i) = pick {
                    self.view = View::Chat;
                    self.set_focus(i);
                }
            }
            _ => return false,
        }
        true
    }

    fn dock_key(&mut self, k: KeyEvent) -> bool {
        if !(self.launcher && self.dock_keys) || !k.modifiers.difference(KeyModifiers::SHIFT).is_empty() {
            return false;
        }
        let n = DOCK_ITEMS.len();
        match k.code {
            KeyCode::Up => self.dock_sel = (self.dock_sel + n - 1) % n,
            KeyCode::Down => self.dock_sel = (self.dock_sel + 1) % n,
            KeyCode::Enter => self.dock_pick(DOCK_ITEMS[self.dock_sel].2),
            KeyCode::Esc => {
                self.dock_keys = false;
                self.launcher_key(k);
            }
            KeyCode::Tab => self.dock_keys = false,
            KeyCode::Char(c) => match DOCK_ITEMS.iter().find(|d| d.2 == c.to_ascii_lowercase()) {
                Some(d) => self.dock_pick(d.2),
                // Anything else is typing: the keyboard goes back to the composer.
                None => {
                    self.dock_keys = false;
                    return false;
                }
            },
            _ => return false,
        }
        true
    }

    fn open_lane(&mut self, fork: bool, with: Option<Kind>, title: Option<String>) {
        if self.threads.get(self.focus).is_none() {
            return self.say("start a room first");
        }
        match self.open_lane_at(self.focus, fork, with, None, true) {
            Ok(j) => {
                if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
                    self.rename_lane(j, &title);
                }
            }
            Err(e) => self.say(e),
        }
    }

    fn rename_lane(&mut self, j: usize, title: &str) {
        let title = provider::one_line(title, 48);
        if title.is_empty() {
            return;
        }
        self.threads[j].meta.title = title;
        self.threads[j].renamed = true;
        self.save(j);
    }

    /// First word is an agent when it names one; everything else is the tab's name.
    fn side_args(&self, args: &[&str]) -> (Option<Kind>, String) {
        match args.first() {
            Some(a) => match self.parse_kind(a) {
                Some(k) => (Some(k), args[1..].join(" ")),
                None => (None, args.join(" ")),
            },
            None => (None, String::new()),
        }
    }

    /// A side chat (or fork) beside room `at`. Without `take_focus` (an agent asked for it
    /// mid-turn) it only takes the keyboard if the user is on that room with nothing typed.
    fn open_lane_at(&mut self, at: usize, fork: bool, with: Option<Kind>, draft: Option<String>, take_focus: bool) -> Result<usize, String> {
        let t = &self.threads[at];
        let root = self.root_of(at);
        let src = if t.meta.lane.is_some() { root } else { at };
        let s = &self.threads[src];
        if fork && s.blocks.is_empty() {
            return Err("nothing to fork yet; send a message first".into());
        }
        // Mid-turn the session can't be forked natively; the conversation so far goes over as a file.
        let midturn = s.busy;
        if fork && s.meta.research {
            return Err("Research sessions can't be forked into coding chats".into());
        }
        if fork && !midturn && s.meta.session.is_none() {
            return Err("nothing to fork yet; send a message first".into());
        }
        let (kind, model, effort, bili, cwd, parent, session) = (
            s.meta.kind.clone(),
            s.meta.model.clone(),
            s.meta.effort.clone(),
            s.meta.bili,
            s.meta.cwd.clone(),
            self.threads[root].meta.id,
            s.meta.session.clone(),
        );
        // Another agent can't resume this one's session: start it fresh, and for a
        // fork hand the conversation over as a file, as /handoff does.
        let other = with.filter(|k| k.name() != kind.name());
        let (kind, model, effort) = match other.clone() {
            Some(k) => (k, None, None),
            None => (kind, model, effort),
        };
        let native = other.is_none() && !midturn && matches!(kind, Kind::Claude | Kind::Codex);
        let mut blocks = if fork { s.blocks.clone() } else { Vec::new() };
        // A fork taken mid-turn copies tools that are still running there; here they are history.
        for b in &mut blocks {
            if let Block::Tool { state: st @ ToolState::Running, .. } = b {
                *st = ToolState::Ok;
            }
        }
        let n = self.lanes(parent).iter().filter(|&&j| self.threads[j].meta.lane.is_none()).count() + 1;
        let id = self.next_id;
        self.next_id += 1;
        let mut t = Thread::new(
            ThreadMeta {
                id,
                title: match (&other, fork) {
                    (Some(k), true) => format!("{} fork {n}", k.name()),
                    (Some(k), false) => format!("{} side {n}", k.name()),
                    (None, true) => format!("fork {n}"),
                    (None, false) => format!("side {n}"),
                },
                kind,
                model,
                cwd,
                branch: None,
                session: None,
                bili,
                effort,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: Some(parent),
                lane: None,
                done: None,
            stopped: false,
                delegate: true,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            },
            Vec::new(),
            true,
        );
        t.meta.branch = self.threads[root].meta.branch.clone();
        if fork {
            t.set_blocks(blocks);
            t.dirty_from = 0;
            if native {
                // Persisted, so a quit or reap before the first message still forks on wake
                // rather than resuming the parent's session itself.
                t.meta.session = session.map(|s| if s.starts_with("fork:") { s } else { format!("fork:{s}") });
            }
            t.push(Block::Notice("forked here; the room above is untouched".into()));
        }
        t.push(Block::Notice("shares the room's folder: edits here land in the same files".into()));
        self.threads.push(t);
        let i = self.threads.len() - 1;
        if let Some(d) = draft.filter(|d| !d.trim().is_empty()) {
            self.threads[i].draft_cur = d.len();
            self.threads[i].draft = d;
        }
        let user_here = self.focus == root || self.focus == src;
        if take_focus || (user_here && self.input.trim().is_empty()) {
            self.set_focus(i);
        } else if user_here {
            // Show it beside the room, but leave the keyboard where the user is typing.
            self.left = Some(self.threads[root].meta.id);
            self.split = Some(id);
            self.launcher = false;
            self.threads[i].unread = true;
            self.note_dock(DockTab::Lane(id));
        } else {
            self.threads[i].unread = true;
        }
        if fork && !native {
            // No native fork here (another agent, ACP, or mid-turn): hand the transcript over as a file.
            if let Some(p) = self.export_of(src) {
                self.threads[i].pending_note = Some(p.display().to_string());
            }
        }
        self.ensure_running(i);
        self.save(i);
        Ok(i)
    }

    /// The room socket path, binding it the first time a room needs it.
    /// If our socket file vanished (something cleaned the temp folder), bind it
    /// again at the same path: running agents already have that path and reconnect.
    /// Checked at most every two seconds.
    pub fn heal_socket(&mut self) {
        if self.sock_checked.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.sock_checked = Instant::now();
        if self.sock.as_ref().is_some_and(|p| !p.exists()) {
            self.sock = None;
            if self.socket().is_some() {
                self.say("kiln's room socket went missing; it's back, agents can reach kiln again");
            }
        }
    }

    fn socket(&mut self) -> Option<PathBuf> {
        if self.sock.is_none() {
            let path = std::env::temp_dir().join(format!("kiln-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            // A kiln that was killed outright leaves its socket behind; clear those.
            if let Ok(dir) = std::fs::read_dir(std::env::temp_dir()) {
                for e in dir.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let Some(pid) = name.strip_prefix("kiln-").and_then(|n| n.strip_suffix(".sock")).and_then(|n| n.parse::<i32>().ok()) else { continue };
                    // Dead only if nothing answers on it. (`kill -0` can't tell: from a sandbox,
                    // or another user's view, a live kiln looks gone, and its socket was deleted.)
                    let _ = pid;
                    let refused = matches!(std::os::unix::net::UnixStream::connect(e.path()), Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused);
                    if refused {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            let listener = tokio::net::UnixListener::bind(&path).ok()?;
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            let out = self.out.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(serve_link(stream, out.clone()));
                }
            });
            self.sock = Some(path);
        }
        self.sock.clone()
    }

    /// One request from an agent's `kiln mcp`: start a helper, or report on one.
    fn delegate(&mut self, req: &serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        let room: ThreadId = req["room"].as_str().and_then(|s| s.parse().ok()).or_else(|| req["room"].as_u64()).unwrap_or(0);
        let Some(i) = self.threads.iter().position(|t| t.meta.id == room) else {
            return json!({"error": "this room is gone"});
        };
        let a = req; // tool arguments arrive flat, beside op and room
        match req["op"].as_str().unwrap_or("") {
            "agent_start" => {
                let root = self.root_of(i);
                let worker = a["worker"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_string());
                if self.threads[root].meta.octopus.on {
                    let home = self.kernel_dir(self.threads[root].meta.id);
                    if let Err(e) = crate::kern::check_handoff(&home, worker.as_deref()) {
                        return json!({"error": e});
                    }
                }
                let name = a["agent"].as_str().unwrap_or("").trim().to_lowercase();
                let task = a["task"].as_str().unwrap_or("").trim().to_string();
                if task.is_empty() {
                    return json!({"error": "task is empty"});
                }
                let Some(kind) = self.parse_kind(&name) else {
                    let ready: Vec<&str> = self.installed.iter().filter(|(_, ok)| *ok).map(|(n, _)| n.as_str()).collect();
                    return json!({"error": format!("no agent called {name:?}; signed in here: {}", ready.join(", "))});
                };
                let live = self.delegs.values().filter(|d| d.room == room && matches!(d.state, DState::Asking | DState::Running)).count();
                let orch = self.threads[i].meta.orchestrate;
                let cap = if orch { 6 } else { 3 };
                if live >= cap {
                    return json!({"error": format!("{cap} helpers are already running for this room; wait for one to finish")});
                }
                let wanted = a["model"].as_str().map(str::trim).filter(|m| !m.is_empty());
                let model = match wanted.map(|w| self.resolve_model(&kind, w)) {
                    None => None,
                    Some(Ok(m)) => Some(m),
                    Some(Err(e)) => return json!({"error": e}),
                };
                let effort = match a["effort"].as_str().map(str::trim).filter(|e| !e.is_empty()) {
                    Some(raw) => match self.canon_effort(&kind, model.as_deref(), raw) {
                        Ok(e) => Some(e),
                        Err(e) => return json!({"error": e}),
                    },
                    None => None,
                };
                let n = self.next_deleg;
                self.next_deleg += 1;
                let asker = self.threads[i].meta.kind.name().to_string();
                // "claude on claude-sonnet-5-5": who, and on what, everywhere it's shown.
                let who = match &model {
                    Some(m) => format!("{} on {m}", kind.name()),
                    None => kind.name().to_string(),
                };
                self.delegs.insert(n, Deleg { room, kind: kind.clone(), task: task.clone(), model: model.clone(), effort: effort.clone(), title: a["title"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_string()), state: DState::Asking, thread: None, text: String::new(), delivered: false, worker: worker.clone() });
                // Choosing orchestrator mode is the person's consent to delegation.
                if orch || self.trusted.contains(&(room, kind.name().to_string())) {
                    self.threads[i].push(Block::Notice(format!("{asker} handed this to {who}: {}", provider::one_line(&task, 80))));
                    self.delegate_answer(n, true);
                    return json!({"text": format!("Request {n} started ({} is allowed in this room). kiln sends you its reply when it finishes, so you can end your turn; or call agent_wait with id {n} to wait for it now.", kind.name())});
                }
                let t = &mut self.threads[i];
                t.approvals.push_back(ApprovalReq {
                    token: json!({"kiln_delegate": n}),
                    title: format!("{asker} wants {who} to help"),
                    detail: provider::one_line(&task, 400),
                    choices: vec![
                        Choice { key: 'y', label: format!("let {who} do it"), value: json!(true) },
                        Choice { key: 'a', label: format!("always let {} help here", kind.name()), value: json!("always") },
                        Choice { key: 'n', label: "deny".into(), value: json!(false) },
                    ],
                    allow: Some(json!(true)),
                });
                if self.auto_of(i) {
                    let req = self.threads[i].approvals.pop_back().unwrap();
                    self.auto_answer(i, req);
                    return json!({"text": format!("Request {n}: {who} is starting (this room has full access). kiln sends you its reply when it finishes, so you can end your turn; or call agent_wait with id {n} to wait for it now.")});
                }
                if self.on_screen(i) {
                    self.deferred = false;
                } else {
                    self.threads[i].unread = true;
                }
                json!({"text": format!("Request {n} sent: kiln is asking the user to let {who} do this. kiln sends you its reply when it finishes, so you can end your turn; or call agent_wait with id {n} to wait for it now.")})
            }
            "doc_open" => {
                let p = a["path"].as_str().unwrap_or("").trim();
                if p.is_empty() {
                    return json!({"error": "path is required"});
                }
                let root = self.threads[i].meta.cwd.clone();
                let path = crate::doc::resolve(&root, p);
                if crate::doc::kind_of(&path).is_none() {
                    return json!({"error": format!("{p} isn't a document the panel reads (pdf, epub, docx, pptx, xlsx, html, md, txt)")});
                }
                if !path.is_file() {
                    return json!({"error": format!("no file at {}", path.display())});
                }
                let page = a["page"].as_u64().map(|n| n as usize);
                if self.docs.root != root {
                    self.docs.root = root;
                    self.docs.entries = None;
                }
                self.open_doc(path.clone(), page);
                json!({"text": format!("Opened {} in kiln's Docs panel beside the conversation{}. Read it yourself with doc_read.", path.display(), page.map(|n| format!(" at page {n}")).unwrap_or_default())})
            }
            "doc_viewing" => {
                let open = self.docs.open.as_ref().filter(|_| matches!(self.view, View::Docs { .. }));
                json!({"text": open.map(|o| o.path.display().to_string()).unwrap_or_default()})
            }
            "side_chat" => {
                if self.threads[i].delegated.is_some() {
                    return json!({"error": "helpers can't open side chats"});
                }
                let name = a["agent"].as_str().unwrap_or("").trim().to_lowercase();
                let with = if name.is_empty() {
                    None
                } else {
                    match self.parse_kind(&name) {
                        Some(k) => Some(k),
                        None => return json!({"error": format!("no agent called {name:?}")}),
                    }
                };
                let fork = a["fork"].as_bool().unwrap_or(false);
                let draft = a["message"].as_str().map(str::to_string);
                // Check the model before opening anything, against the agent it will run on.
                let lane_kind = with.clone().unwrap_or_else(|| self.threads[self.root_of(i)].meta.kind.clone());
                let model = match a["model"].as_str().map(str::trim).filter(|m| !m.is_empty()) {
                    Some(w) => match self.resolve_model(&lane_kind, w) {
                        Ok(m) => Some(m),
                        Err(e) => return json!({"error": e}),
                    },
                    None => None,
                };
                match self.open_lane_at(i, fork, with, draft.clone(), false) {
                    Ok(j) => {
                        if let Some(title) = a["title"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            self.rename_lane(j, title);
                        }
                        if let Some(m) = model {
                            // The lane's agent started on its default: restart it on this model.
                            let t = &mut self.threads[j];
                            t.meta.model = Some(m.clone());
                            t.generation += 1;
                            t.tx = None;
                            t.starting = false;
                            t.push(Block::Notice(format!("on {m}")));
                            self.ensure_running(j);
                            self.save(j);
                        }
                        let t = &self.threads[j];
                        let what = if fork { "fork" } else { "side chat" };
                        let typed = if draft.is_some_and(|d| !d.trim().is_empty()) { " with the message typed in, ready for the user to send" } else { "" };
                        json!({"text": format!("Opened a {} {what} \"{}\" beside this room{typed}. The user talks to it directly; you don't get its replies.", t.meta.kind.name(), t.meta.title)})
                    }
                    Err(e) => json!({"error": e}),
                }
            }
            "agent_status" => {
                let n = a["id"].as_u64().or_else(|| a["id"].as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(0);
                let Some(d) = self.delegs.get(&n).filter(|d| d.room == room) else {
                    return json!({"error": format!("no request {n} from this room")});
                };
                let name = d.kind.name().to_string();
                // A helper stuck on a question or approval is waiting on the person, not hung.
                let asking = d.thread.and_then(|h| self.threads.iter().find(|t| t.meta.id == h)).and_then(|t| t.approvals.front()).map(|q| q.title.clone());
                if matches!(d.state, DState::Declined | DState::Done | DState::Failed) {
                    if let Some(d) = self.delegs.get_mut(&n) {
                        d.delivered = true;
                    }
                }
                let Some(d) = self.delegs.get(&n) else { return json!({"error": "gone"}) };
                let text = match d.state {
                    DState::Asking => format!("waiting for the user to approve {name}"),
                    DState::Running => match asking {
                        Some(q) => format!("{name} is waiting on the user: {}", provider::one_line(&q, 120)),
                        None => format!("{name} is still working"),
                    },
                    DState::Declined => return json!({"done": true, "text": format!("The user declined: {name} was not started.")}),
                    DState::Done | DState::Failed => {
                        let how = if d.state == DState::Done { "finished" } else { "stopped before finishing" };
                        return json!({"done": true, "text": format!("{name} {how}. Its reply:\n\n{}", d.text)});
                    }
                };
                json!({"done": false, "text": text})
            }
            "connect" => {
                let action = a["action"].as_str().unwrap_or("status").trim().to_lowercase();
                let service = a["service"].as_str().unwrap_or("").trim().to_lowercase();
                let field = |k: &str| a[k].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                if action != "status" && (self.threads[i].delegated.is_some() || self.threads[i].meta.lane.is_some()) {
                    return json!({"error": "only a room's own agent can change connections"});
                }
                let fresh = self.linked.clone().unwrap_or_else(|| crate::integrations::linked(&self.cwd));
                self.refresh_linked();
                match (action.as_str(), service.as_str()) {
                    ("status", _) => json!({"text": fresh.describe()}),
                    ("connect", "mcp") | ("set", "mcp") => match field("server") {
                        Some(name) if fresh.mcp.iter().any(|(k, _)| *k == name) => {
                            self.connect_cmd(&["mcp", &name]);
                            let on = crate::integrations::config().mcp_on.contains(&name);
                            json!({"text": format!("{name} is now {} for agent rooms, from each room's next start.", if on { "on" } else { "off" })})
                        }
                        Some(name) => json!({"error": format!("no MCP server called {name}; the user's servers are: {}", fresh.mcp.iter().map(|m| m.0.as_str()).collect::<Vec<_>>().join(", "))}),
                        None => json!({"error": "say which server"}),
                    },
                    ("connect", s) => match self.start_link(s) {
                        Ok(m) => {
                            if !self.on_screen(i) { self.threads[i].unread = true; }
                            json!({"text": format!("{m}. End your turn; kiln tells the user when it's connected.")})
                        }
                        Err(e) => json!({"error": e}),
                    },
                    ("set", "linear") => match field("team") {
                        Some(t) => { self.connect_cmd(&["linear", "team", &t]); json!({"text": format!("Checking team {t}; kiln tells the user the result.")}) }
                        None => json!({"error": "say which team key"}),
                    },
                    ("set", "slack") => match field("channel") {
                        Some(c) => { self.connect_cmd(&["slack", "channel", &c]); json!({"text": format!("Slack posts now go to {c}.")}) }
                        None => json!({"error": "say which channel"}),
                    },
                    ("disconnect", s @ ("linear" | "slack")) => {
                        self.connect_cmd(&[s, "off"]);
                        json!({"text": format!("{s} disconnected; its key is gone from the keychain.")})
                    }
                    ("disconnect", "github") => json!({"text": "kiln doesn't own the GitHub sign-in; the user can run `gh auth logout` to end it."}),
                    _ => json!({"error": "action is status, connect, disconnect or set; service is github, linear, slack or mcp"}),
                }
            }
            "card" => {
                if self.threads[i].delegated.is_some() || self.threads[i].meta.lane.is_some() {
                    return json!({"error": "only a room's own agent can bring the user a card"});
                }
                let q = a["question"].as_str().unwrap_or("").trim().to_string();
                if q.is_empty() {
                    return json!({"error": "question is empty"});
                }
                let bullets: Vec<String> = a["facts"]
                    .as_array()
                    .or_else(|| a["bullets"].as_array())
                    .map(|v| v.iter().filter_map(|x| x.as_str()).map(|x| provider::one_line(x, 160)).filter(|x| !x.is_empty()).take(4).collect())
                    .unwrap_or_default();
                let mut c = crate::standing::Card {
                    id: 0,
                    room,
                    question: provider::one_line(&q, 240),
                    bullets,
                    recommend: provider::one_line(a["recommend"].as_str().unwrap_or(""), 160),
                    at: crate::todo::now(),
                    answer: None,
                    snooze: None,
                    delivered: false,
                };
                c.id = self.store.as_ref().and_then(|st| st.save_card(&c).ok()).unwrap_or_else(|| self.cards.iter().map(|c| c.id).max().unwrap_or(0) + 1);
                let n = c.id;
                // One open question per agent: a newer card replaces the one still waiting.
                for old in self.cards.iter_mut().filter(|o| o.room == room && o.answer.is_none()) {
                    old.answer = Some("(replaced by a newer card)".into());
                    old.delivered = true;
                    if let Some(st) = &self.store {
                        let _ = st.save_card(old);
                    }
                }
                self.cards.retain(|o| !o.delivered);
                self.cards.push(c);
                self.threads[i].unread = true;
                self.notify.push(format!("{}: {}", self.threads[i].meta.title, provider::one_line(&q, 80)));
                self.dirty = true;
                json!({"text": format!("Card {n} is in front of the user. End your turn now; their answer (yes, no, or their own words) comes back to you as a message.")})
            }
            other => json!({"error": format!("unknown request {other}")}),
        }
    }

    /// Turn a model as a person or agent named it ("sonnet 5.5", "Opus", an exact id)
    /// into the id `kind` runs with. Matches the agent's own model list when kiln has
    /// one; otherwise passes a plausible id through (the CLI rejects a wrong one loudly).
    fn resolve_model(&self, kind: &Kind, wanted: &str) -> Result<String, String> {
        let norm = |s: &str| s.to_lowercase().replace(['.', '_', ' ', '/'], "-").split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
        let w = norm(wanted);
        let tokens: Vec<&str> = w.split('-').filter(|t| *t != "claude").collect();
        let list = self.catalog.get(kind.name()).cloned().unwrap_or_default();
        if !list.is_empty() {
            // Exact id or label first, then every word of the request in the id or label.
            if let Some(m) = list.iter().find(|m| norm(&m.id) == w || norm(&m.label) == w) {
                return Ok(m.id.clone());
            }
            let hits: Vec<&ModelInfo> = list.iter().filter(|m| {
                let hay = format!("{}-{}", norm(&m.id), norm(&m.label));
                tokens.iter().all(|t| hay.split('-').any(|h| h == *t || (t.len() > 3 && h.starts_with(t))))
            }).collect();
            // Several fit ("opus"): the list is newest first, take the first.
            if let Some(m) = hits.first() {
                return Ok(m.id.clone());
            }
            let names: Vec<String> = list.iter().map(|m| if m.label.is_empty() || m.label == m.id { m.id.clone() } else { format!("{} ({})", m.id, m.label) }).collect();
            return Err(format!("{} has no model matching {wanted:?}. Pick one of: {}", kind.name(), names.join(", ")));
        }
        // No list yet: Claude names follow claude-<family>-<major>-<minor>.
        if matches!(kind, Kind::Claude) && tokens.first().is_some_and(|f| ["opus", "sonnet", "haiku", "fable"].contains(f)) && tokens.len() > 1 {
            return Ok(format!("claude-{}", tokens.join("-")));
        }
        Ok(if matches!(kind, Kind::Claude) && tokens.len() == 1 { tokens[0].to_string() } else { wanted.trim().to_string() })
    }

    fn delegate_answer(&mut self, n: u64, yes: bool) {
        let Some(d) = self.delegs.get_mut(&n) else { return };
        if d.state != DState::Asking {
            return;
        }
        if !yes {
            d.state = DState::Declined;
            let room = d.room;
            self.wake(room);
            return;
        }
        let (room, kind, task, model, effort, title, worker) = (d.room, d.kind.clone(), d.task.clone(), d.model.clone(), d.effort.clone(), d.title.clone(), d.worker.clone());
        let Some(src) = self.threads.iter().position(|t| t.meta.id == room) else { return };
        let root = self.root_of(src);
        let root_id = self.threads[root].meta.id;
        let octopus_on = self.threads[root].meta.octopus.on;
        let s = &self.threads[root];
        let asker = self.threads[src].meta.kind.name().to_string();
        let id = self.next_id;
        self.next_id += 1;
        let mut t = Thread::new(
            ThreadMeta {
                id,
                title: title.filter(|s| !s.is_empty()).map(|s| provider::one_line(&s, 48)).unwrap_or_else(|| format!("{} for {asker}", kind.name())),
                kind,
                model: model.clone(),
                cwd: s.meta.cwd.clone(),
                branch: s.meta.branch.clone(),
                session: None,
                bili: s.meta.bili,
                effort,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: Some(s.meta.id),
                lane: None,
                done: None,
            stopped: false,
                delegate: false,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: true,
                folder: None,
                octopus: Default::default(),
            },
            Vec::new(),
            true,
        );
        t.delegated = Some(n);
        t.renamed = true;
        let on = model.as_ref().map(|m| format!(" · on {m}")).unwrap_or_default();
        t.push(Block::Notice(format!("{asker} asked for this{on} · shares the room's folder")));
        self.threads.push(t);
        let i = self.threads.len() - 1;
        if let Some(d) = self.delegs.get_mut(&n) {
            d.state = DState::Running;
            d.thread = Some(id);
        }
        if octopus_on {
            if let Some(w) = &worker {
                let _ = crate::kern::bind(&self.kernel_dir(root_id), id, w);
            }
        }
        let ceiling = worker
            .as_ref()
            .map(|w| format!("\n\nYou are worker {w}. kiln's kernel refuses any tool outside that worker's policy."))
            .unwrap_or_default();
        let prompt = format!("{task}\n\n(Another agent, {asker}, asked you for this. End with a short, complete answer it can use.){ceiling}");
        self.send_prompt(i, prompt, Vec::new());
        self.threads[i].unread = true;
        self.save(i);
    }

    /// A helper room finished a turn or died: its last reply becomes the result.
    fn delegate_done(&mut self, i: usize, how: &str) {
        let Some(n) = self.threads[i].delegated else { return };
        let Some(d) = self.delegs.get_mut(&n) else { return };
        if d.state != DState::Running {
            return;
        }
        let t = &self.threads[i];
        let from = t.blocks.iter().rposition(|b| matches!(b, Block::User(_))).map_or(0, |k| k + 1);
        let mut text = String::new();
        for b in &t.blocks[from..] {
            if let Block::Assistant(s) = b {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(s);
            }
        }
        if text.trim().is_empty() {
            text = "(no reply text)".into();
        }
        // Long replies: the first part inline, all of it in a file the asker can read.
        const CAP: usize = 20_000;
        if text.len() > CAP {
            let dir = crate::store::data_dir().join("helpers");
            let path = dir.join(format!("{}-{n}.md", t.meta.id));
            let saved = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, &text)).is_ok();
            let mut cut = CAP;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            if saved {
                text.push_str(&format!("\n\n… cut here; the whole reply is in {}", path.display()));
            }
        }
        let worker = d.worker.clone();
        let room = d.room;
        d.text = text.clone();
        d.state = if how == "done" { DState::Done } else { DState::Failed };
        self.threads[i].meta.done = None;
        if how == "done" {
            if let Some(w) = worker {
                if let Some(ai) = self.idx(room) {
                    let root = self.root_of(ai);
                    if self.threads[root].meta.octopus.on {
                        let home = self.kernel_dir(self.threads[root].meta.id);
                        let body = format!("worker {w}\n{text}");
                        let _ = crate::kern::mark_delivery(&home, "worker", body.as_bytes());
                    }
                }
            }
        }
        self.wake(room);
    }

    /// Results the asking agent hasn't seen go back to it as one new turn, once its room
    /// is free. While it's busy they wait for its TurnDone, so several arrive together.
    fn wake(&mut self, room: ThreadId) -> bool {
        let Some(i) = self.threads.iter().position(|t| t.meta.id == room) else { return false };
        let t = &self.threads[i];
        if t.busy || t.starting || !t.approvals.is_empty() || !t.queue.is_empty() {
            return false;
        }
        let mut ready: Vec<u64> = self
            .delegs
            .iter()
            .filter(|(_, d)| d.room == room && !d.delivered && matches!(d.state, DState::Declined | DState::Done | DState::Failed))
            .map(|(n, _)| *n)
            .collect();
        let answers: Vec<usize> = (0..self.cards.len()).filter(|&k| self.cards[k].room == room && self.cards[k].answer.is_some() && !self.cards[k].delivered).collect();
        if ready.is_empty() && answers.is_empty() {
            return false;
        }
        if ready.is_empty() {
            let mut text = String::from("(kiln) The user answered your card");
            text.push_str(if answers.len() > 1 { "s:\n" } else { ":\n" });
            for &k in &answers {
                let c = &mut self.cards[k];
                c.delivered = true;
                let a = c.answer.clone().unwrap_or_default();
                text.push_str(&format!("\nQ: {}\nA: {}\n", c.question, a));
            }
            for &k in &answers {
                if let Some(st) = &self.store {
                    let _ = st.save_card(&self.cards[k]);
                }
            }
            self.cards.retain(|c| !c.delivered);
            text.push_str("\nAct on the answer now (yes means do what you recommended).");
            let n = answers.len();
            self.send_kiln(i, format!("{n} answer{} sent", if n > 1 { "s" } else { "" }), text);
            return true;
        }
        ready.sort();
        let mut text = String::from("(kiln) Results from the agents you handed work to:\n");
        let mut names = Vec::new();
        for n in &ready {
            let d = self.delegs.get_mut(n).unwrap();
            d.delivered = true;
            let name = d.kind.name();
            names.push(name.to_string());
            let body = match d.state {
                DState::Declined => format!("The user declined; {name} was not started."),
                DState::Done => format!("{name} finished. Its reply:\n\n{}", d.text),
                _ => format!("{name} stopped before finishing. What it said:\n\n{}", d.text),
            };
            text.push_str(&format!("\n## Request {n} ({name})\n{body}\n"));
        }
        text.push_str("\nCarry on with the user's task using these.");
        let asker = self.threads[i].meta.kind.name().to_string();
        names.dedup();
        let notice = format!("{} replied · sent to {asker}", names.join(", "));
        self.send_kiln(i, notice, text);
        true
    }

    fn answer(&mut self, key: char) -> bool {
        let Some(t) = self.threads.get_mut(self.focus) else { return false };
        let Some(req) = t.approvals.front() else { return false };
        let Some(choice) = req.choices.iter().find(|c| c.key == key).cloned() else { return false };
        let req = t.approvals.pop_front().unwrap();
        if choice.value.as_str() == Some("kiln_full") {
            let i = self.focus;
            self.set_auto(i, true);
            self.auto_answer(i, req);
            return true;
        }
        if let Some(n) = req.token.get("kiln_python").and_then(|v| v.as_u64()) {
            self.python_answer(n, choice.value.as_bool() == Some(true));
            return true;
        }
        if let Some(n) = req.token.get("kiln_tool").and_then(|v| v.as_u64()) {
            self.tool_answer(n, &choice.value);
            return true;
        }
        let t = &mut self.threads[self.focus];
        // kiln's own question (another agent asked to help): answered here, not by the agent.
        if let Some(n) = req.token.get("kiln_delegate").and_then(|v| v.as_u64()) {
            let always = choice.value.as_str() == Some("always");
            let yes = always || choice.value.as_bool() == Some(true);
            t.push(Block::Notice(format!("{}; {}", req.title, choice.label)));
            if always {
                if let Some(d) = self.delegs.get(&n) {
                    self.trusted.insert((d.room, d.kind.name().to_string()));
                }
            }
            self.delegate_answer(n, yes);
            return true;
        }
        if let Some(tx) = &t.tx {
            let _ = tx.send(Cmd::Answer { token: req.token, value: choice.value });
        }
        // Allowing is the tool row. A refusal has nothing else to show it.
        if choice.key != 'y' && choice.key != 'a' {
            t.push(Block::Notice(format!("{}; {}", req.title, choice.label)));
        }
        true
    }

    fn open_changes(&mut self) {
        if let View::Diff { tid, .. } = self.view {
            self.diff_close_preview();
            self.refresh_live(tid);
            return;
        }
        let (id, keep_turn) = {
            let Some(room) = self.threads.get(self.root_of(self.focus)) else { return };
            (room.meta.id, room.base.is_some() && !self.rail_all)
        };
        if let Some(pos) = self.parked_diff.iter().position(|view| matches!(view,
            View::Diff { tid, mode, .. } if *tid == id && (*mode != DiffMode::Turn || keep_turn)
        )) {
            let view = self.parked_diff.remove(pos);
            self.replace_workspace_view(view);
            self.refresh_live(id);
        } else {
            self.show_diff(Some(DiffMode::Unstaged));
        }
    }

    pub(crate) fn resolve_diff_jump(&mut self) {
        let View::Diff { text, sel, scroll, cache, preview, .. } = &mut self.view else { return };
        if text == "looking at changes…" {
            return;
        }
        let Some(path) = self.diff_jump.take() else { return };
        if let Some((idx, file)) = diff_targets(text).iter().enumerate().find(|(_, t)| {
            t.kind == DiffKind::File && (t.path == path || t.rename_from.as_deref() == Some(path.as_str()))
        }) {
            *sel = idx;
            *scroll = cache.as_ref().map_or(0, |(_, lines)| lines.partition_point(|(r, _)| *r < file.line));
            *preview = true;
        }
    }

    /// Open or cycle `View::Diff`: this turn → unstaged → staged → all uncommitted → chat.
    fn open_diff(&mut self) {
        let r = self.root_of(self.focus);
        let has_turn = self.threads.get(r).is_some_and(|t| t.base.is_some() && !self.rail_all);
        let next = match &self.view {
            View::Diff { mode: DiffMode::Turn, .. } => Some(DiffMode::Unstaged),
            View::Diff { mode: DiffMode::Unstaged, .. } => Some(DiffMode::Staged),
            View::Diff { mode: DiffMode::Staged, .. } => Some(DiffMode::All),
            View::Diff { .. } => None,
            _ => Some(if has_turn { DiffMode::Turn } else { DiffMode::All }),
        };
        self.show_diff(next);
    }

    fn show_diff(&mut self, mode: Option<DiffMode>) {
        let Some(mode) = mode else {
            self.select_workspace_tab(WorkspaceTab::Chat);
            return;
        };
        let r = self.root_of(self.focus);
        let Some(t) = self.threads.get(r) else { return };
        let id = t.meta.id;
        self.diff_list_top = None;
        self.replace_workspace_view(View::Diff {
            tid: id,
            text: "looking at changes…".into(),
            scroll: 0,
            cache: None,
            mode,
            sel: 0,
            preview: false,
            confirm: false,
            nav: false,
        });
        self.refresh_live(id);
    }

    fn diff_set_mode(&mut self, next: DiffMode) {
        let tid = match &mut self.view {
            View::Diff { tid, mode, text, scroll, cache, sel, preview, confirm, .. } => {
                if *mode == next {
                    return;
                }
                *mode = next;
                *text = "looking at changes…".into();
                *scroll = 0;
                *cache = None;
                *sel = 0;
                *preview = false;
                *confirm = false;
                *tid
            }
            _ => return,
        };
        self.diff_list_top = None;
        self.refresh_live(tid);
    }

    fn diff_cycle_mode(&mut self) {
        let has_turn = self.diff_has_turn();
        let current = match &self.view {
            View::Diff { mode, .. } => *mode,
            _ => return,
        };
        self.diff_set_mode(current.cycle(has_turn));
    }

    fn diff_step_mode(&mut self, delta: isize) {
        let has_turn = self.diff_has_turn();
        let modes: &[DiffMode] = if has_turn {
            &[DiffMode::Turn, DiffMode::Unstaged, DiffMode::Staged, DiffMode::All]
        } else {
            &[DiffMode::Unstaged, DiffMode::Staged, DiffMode::All]
        };
        let current = match &self.view {
            View::Diff { mode, .. } => *mode,
            _ => return,
        };
        let pos = modes.iter().position(|&m| m == current).unwrap_or(0);
        let next = modes[(pos as isize + delta).rem_euclid(modes.len() as isize) as usize];
        self.diff_set_mode(next);
    }

    pub fn diff_has_turn(&self) -> bool {
        let View::Diff { tid, .. } = &self.view else { return false };
        self.idx(*tid)
            .is_some_and(|i| self.threads[self.root_of(i)].base.is_some())
    }

    fn selected_diff_target(&self) -> Option<(ThreadId, DiffTarget, bool)> {
        let View::Diff { tid, text, sel, confirm, .. } = &self.view else { return None };
        let targets = diff_targets(text);
        if targets.is_empty() {
            return None;
        }
        let target = targets[(*sel).min(targets.len() - 1)].clone();
        Some((*tid, target, *confirm))
    }

    fn diff_job(&mut self, tid: ThreadId, f: impl FnOnce(&std::path::Path) -> Result<String, String> + Send + 'static) {
        let Some(i) = self.idx(tid) else { return };
        let dir = self.threads[i].meta.cwd.clone();
        let out = self.out.clone();
        let queue = self.diff_write.clone();
        tokio::spawn(async move {
            let guard = queue.lock_owned().await;
            let result = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                f(&dir)
            }).await.unwrap_or_else(|e| Err(format!("Git job failed: {e}")));
            let _ = out.send(Msg::GitDone(tid, result));
        });
    }

    fn diff_stage(&mut self) {
        let Some((tid, target, _)) = self.selected_diff_target() else {
            return self.say("nothing selected");
        };
        self.stage_diff_target(tid, target);
    }

    fn stage_diff_target(&mut self, tid: ThreadId, target: DiffTarget) {
        let (mode, text) = match &mut self.view {
            View::Diff { mode, confirm, text, .. } => {
                *confirm = false;
                (*mode, text.clone())
            }
            _ => return,
        };
        if mode == DiffMode::Staged {
            return self.say("already staged · press U to unstage");
        }
        let base = self.idx(tid).and_then(|i| self.threads[self.root_of(i)].base.clone());
        match target.kind {
            DiffKind::File => {
                let path = target.path.clone();
                let rename_from = target.rename_from.clone();
                if mode == DiffMode::Turn {
                    let patch = target.slice(&text);
                    self.diff_job(tid, move |dir| {
                        git::stage_turn_file(dir, base.as_deref(), &patch, &path, rename_from.as_deref())
                    });
                } else {
                    self.diff_job(tid, move |dir| {
                        git::stage_file_with_rename(dir, &path, rename_from.as_deref())
                    });
                }
            }
            DiffKind::Hunk => {
                let hunk = target.slice(&text);
                let patch = git::hunk_patch(&target.old_header, &target.new_header, &hunk);
                if mode == DiffMode::Turn {
                    let path = target.path.clone();
                    self.diff_job(tid, move |dir| git::stage_turn_hunk(dir, base.as_deref(), &path, &patch));
                } else {
                    self.diff_job(tid, move |dir| git::stage_hunk(dir, &patch));
                }
            }
        }
    }

    fn diff_unstage(&mut self) {
        let Some((tid, target, _)) = self.selected_diff_target() else {
            return self.say("nothing selected");
        };
        self.unstage_diff_target(tid, target);
    }

    fn unstage_diff_target(&mut self, tid: ThreadId, target: DiffTarget) {
        let (mode, text) = match &mut self.view {
            View::Diff { mode, confirm, text, .. } => {
                *confirm = false;
                (*mode, text.clone())
            }
            _ => return,
        };
        match target.kind {
            DiffKind::File => {
                let path = target.path;
                let rename_from = target.rename_from;
                self.diff_job(tid, move |dir| git::unstage_file_with_rename(dir, &path, rename_from.as_deref()));
            }
            DiffKind::Hunk => {
                if mode == DiffMode::Staged || mode == DiffMode::All {
                    let hunk = target.slice(&text);
                    let patch = git::hunk_patch(&target.old_header, &target.new_header, &hunk);
                    self.diff_job(tid, move |dir| git::unstage_hunk(dir, &patch));
                } else {
                    self.say("switch to staged view (or select file) to unstage a hunk");
                }
            }
        }
    }

    fn diff_discard(&mut self) {
        let Some((tid, target, confirm)) = self.selected_diff_target() else {
            return self.say("nothing selected");
        };
        let (mode, nav) = match &self.view {
            View::Diff { mode, nav, .. } => (*mode, *nav),
            _ => return,
        };
        if mode == DiffMode::Staged {
            return self.say("cannot discard from staged view · unstage first or switch to unstaged/all");
        }
        if !confirm {
            if let View::Diff { confirm, .. } = &mut self.view {
                *confirm = true;
            }
            let what = match target.kind {
                DiffKind::File => format!("file {}", target.path),
                DiffKind::Hunk => format!("hunk in {}", target.path),
            };
            let hint = if nav {
                format!("discard {what}? press x/y/del again to confirm · esc/n cancels")
            } else {
                format!("discard {what}? click confirm or press alt-x/del · esc cancels")
            };
            self.say(hint);
            return;
        }
        let text = match &mut self.view {
            View::Diff { confirm, text, .. } => {
                *confirm = false;
                text.clone()
            }
            _ => return,
        };
        let base = self.idx(tid).and_then(|i| self.threads[self.root_of(i)].base.clone());
        match target.kind {
            DiffKind::File => {
                let path = target.path.clone();
                let rename_from = target.rename_from.clone();
                match mode {
                    DiffMode::Turn => {
                        let patch = target.slice(&text);
                        self.diff_job(tid, move |dir| {
                            git::discard_turn_file(dir, base.as_deref(), &patch, &path, rename_from.as_deref())
                        });
                    }
                    DiffMode::Unstaged => {
                        self.diff_job(tid, move |dir| {
                            git::discard_unstaged_file(dir, &path, rename_from.as_deref())
                        });
                    }
                    DiffMode::All => {
                        self.diff_job(tid, move |dir| {
                            git::discard_uncommitted_file(dir, &path, rename_from.as_deref())
                        });
                    }
                    DiffMode::Staged => {}
                }
            }
            DiffKind::Hunk => {
                let hunk = target.slice(&text);
                let patch = git::hunk_patch(&target.old_header, &target.new_header, &hunk);
                self.diff_job(tid, move |dir| git::discard_hunk(dir, &patch));
            }
        }
    }

    fn diff_quote(&mut self) {
        let Some((_, target, _)) = self.selected_diff_target() else {
            return self.say("nothing selected");
        };
        let text = match &self.view {
            View::Diff { text, .. } => text.clone(),
            _ => return,
        };
        let snippet = target.slice(&text);
        let quote = format_diff_quote(&target.path, &snippet);
        if !self.input.is_empty() && !self.input.ends_with('\n') {
            self.input.push('\n');
        }
        self.input.push_str(&quote);
        self.cursor = self.input.len();
        self.select_workspace_tab(WorkspaceTab::Chat);
        self.say(format!("quoted {}", target.path));
    }

    fn diff_file_preview(&mut self, k: usize) {
        if let View::Diff { text, sel, scroll, cache, preview, confirm, .. } = &mut self.view {
            let targets = diff_targets(text);
            if let Some(file) = targets.get(k).filter(|t| t.kind == DiffKind::File) {
                *preview = !(*preview && targets.get(*sel).is_some_and(|t| t.path == file.path));
                *sel = k;
                *scroll = cache.as_ref().map_or(0, |(_, lines)| lines.partition_point(|(r, _)| *r < file.line));
                *confirm = false;
            }
        }
    }

    fn diff_close_preview(&mut self) {
        if let View::Diff { text, sel, preview, confirm, .. } = &mut self.view {
            let targets = diff_targets(text);
            if let Some(k) = (0..=(*sel).min(targets.len().saturating_sub(1))).rev()
                .find(|&k| targets.get(k).is_some_and(|t| t.kind == DiffKind::File))
            {
                *sel = k;
            }
            *preview = false;
            *confirm = false;
        }
    }

    fn diff_step(&mut self, delta: isize, targets: &[DiffTarget], view_h: usize) {
        if targets.is_empty() {
            self.scroll(if delta < 0 { 3 } else { -3 });
            return;
        }
        self.diff_list_top = None;
        if let View::Diff { sel, scroll, cache, preview, confirm, .. } = &mut self.view {
            *sel = (*sel).min(targets.len() - 1);
            if !*preview {
                let is_file = |k: &usize| targets[*k].kind == DiffKind::File;
                let next = if delta < 0 { (0..*sel).rev().find(is_file) } else { (*sel + 1..targets.len()).find(is_file) };
                if let Some(next) = next {
                    *sel = next;
                }
            } else if delta < 0 {
                *sel = sel.saturating_sub(1);
            } else {
                *sel = (*sel + 1).min(targets.len() - 1);
            }
            *confirm = false;
            let raw_line = targets[*sel].line;
            let line = cache.as_ref().map_or(raw_line, |(_, lines)| lines.partition_point(|(r, _)| *r < raw_line));
            if view_h > 0 {
                if line < *scroll {
                    *scroll = line;
                } else if line >= *scroll + view_h {
                    *scroll = line + 1 - view_h;
                }
            }
        }
    }

    fn diff_key(&mut self, k: KeyEvent) -> bool {
        let (targets, sel, preview, confirm, nav) = match &self.view {
            View::Diff { text, sel, preview, confirm, nav, .. } => (diff_targets(text), *sel, *preview, *confirm, *nav),
            _ => return false,
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if ctrl {
            return false;
        }
        // Alt shortcuts work even when single-letter shortcuts are off.
        if alt {
            match k.code {
                KeyCode::Char('s') | KeyCode::Char('S') => self.diff_stage(),
                KeyCode::Char('u') | KeyCode::Char('U') => self.diff_unstage(),
                KeyCode::Char('x') | KeyCode::Char('X') => self.diff_discard(),
                KeyCode::Char('q') | KeyCode::Char('Q') => self.diff_quote(),
                KeyCode::Char('m') | KeyCode::Char('M') => self.diff_cycle_mode(),
                KeyCode::Char('n') | KeyCode::Char('N') if confirm => {
                    if let View::Diff { confirm, .. } = &mut self.view {
                        *confirm = false;
                    }
                    self.say("discard cancelled");
                }
                _ => return false,
            }
            return true;
        }
        if k.code == KeyCode::Tab {
            if let View::Diff { nav, confirm, .. } = &mut self.view {
                *nav = !*nav;
                *confirm = false;
                let on = *nav;
                self.say(if on {
                    "diff shortcuts on · j/k move · s stage · U unstage · x discard · enter quote"
                } else {
                    "diff shortcuts off · Tab to enable"
                });
            }
            return true;
        }
        let view_h = self.body_h.saturating_sub(1) as usize;
        match k.code {
            KeyCode::Enter | KeyCode::Right if !preview && !targets.is_empty() => {
                self.diff_file_preview(sel);
                return true;
            }
            KeyCode::Left if preview => {
                self.diff_close_preview();
                return true;
            }
            KeyCode::Up => {
                self.diff_step(-1, &targets, view_h);
                return true;
            }
            KeyCode::Down => {
                self.diff_step(1, &targets, view_h);
                return true;
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let d = if k.code == KeyCode::PageUp { -(view_h.max(1) as isize) } else { view_h.max(1) as isize };
                if preview {
                    self.scroll(-d);
                } else if let Some((_, top)) = self.diff_list {
                    self.diff_list_top = Some(top.saturating_add_signed(d));
                }
                return true;
            }
            KeyCode::Delete => {
                self.diff_discard();
                return true;
            }
            KeyCode::Esc => {
                if confirm {
                    if let View::Diff { confirm, .. } = &mut self.view {
                        *confirm = false;
                    }
                    self.say("discard cancelled");
                    return true;
                }
                if preview {
                    self.diff_close_preview();
                    return true;
                }
                if nav {
                    if let View::Diff { nav, .. } = &mut self.view {
                        *nav = false;
                    }
                    self.say("diff shortcuts off");
                    return true;
                }
                self.select_workspace_tab(WorkspaceTab::Chat);
                return true;
            }
            _ => {}
        }
        // Single-letter actions only run in explicit nav mode.
        if !nav {
            return false;
        }
        match k.code {
            KeyCode::Char('k') => self.diff_step(-1, &targets, view_h),
            KeyCode::Char('j') => self.diff_step(1, &targets, view_h),
            KeyCode::Char('s') => self.diff_stage(),
            KeyCode::Char('U') => self.diff_unstage(),
            KeyCode::Char('x') => self.diff_discard(),
            KeyCode::Char('y') if confirm => self.diff_discard(),
            KeyCode::Char('n') if confirm => {
                if let View::Diff { confirm, .. } = &mut self.view {
                    *confirm = false;
                }
                self.say("discard cancelled");
            }
            KeyCode::Char('m') => self.diff_cycle_mode(),
            KeyCode::Left => self.diff_step_mode(-1),
            KeyCode::Right => self.diff_step_mode(1),
            KeyCode::Char('q') | KeyCode::Enter => {
                if targets.is_empty() {
                    return true;
                }
                self.diff_quote();
            }
            KeyCode::Char(_) => {}
            _ => return false,
        }
        true
    }

    /// Recompute a room's diff off the UI thread. Called on edits, turn ends and git
    /// actions, never on a timer; at most one git run per room, the rest coalesced.
    pub fn refresh_live(&mut self, id: ThreadId) {
        let Some(i) = self.idx(id) else { return };
        let r = self.root_of(i);
        let mode = match &self.view {
            View::Diff { tid, mode, .. } if *tid == self.threads[r].meta.id => *mode,
            _ if self.threads[r].base.is_some() && !self.rail_all => DiffMode::Turn,
            _ => DiffMode::All,
        };
        let t = &mut self.threads[r];
        if crate::git::root(&t.meta.cwd).is_none() {
            if let View::Diff { tid, text, cache, .. } = &mut self.view
                && *tid == t.meta.id
            {
                *text = "This workspace is not a Git repository.".into();
                *cache = None;
            }
            return;
        }
        if t.diffing {
            t.diff_again = true;
            return;
        }
        t.diffing = true;
        let (id, dir, out) = (t.meta.id, t.meta.cwd.clone(), self.out.clone());
        let base = if mode == DiffMode::Turn { t.base.clone() } else { None };
        tokio::task::spawn_blocking(move || {
            let text = match mode {
                DiffMode::Turn => git::diff_from(&dir, base.as_deref()),
                DiffMode::Unstaged => git::diff_unstaged(&dir),
                DiffMode::Staged => git::diff_staged(&dir),
                DiffMode::All => git::diff_from(&dir, None),
            };
            let _ = out.send(Msg::Live(id, mode, text));
        });
    }

    fn find_imports(&mut self) {
        let dir = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        let out = self.out.clone();
        self.say("looking for sessions…");
        tokio::task::spawn_blocking(move || {
            let root = crate::git::root(&dir).unwrap_or(dir);
            let root = std::fs::canonicalize(&root).unwrap_or(root);
            let _ = out.send(Msg::Imports(crate::import::list(&root)));
        });
    }

    fn archived_data(&self, m: &Menu) -> MenuData {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let items = self.archived.iter().map(|(id, title, agent, when)| {
            let kind = Kind::parse(agent);
            let mut it = Item::new(title.clone(), agent.clone(), Act::Restore(*id));
            if let Some(k) = kind {
                it = it.dot(self.pal.hue(&k));
            }
            it.hint = ago(now - *when as i64);
            it
        }).collect();
        MenuData {
            items: menu::filter(items, &m.query),
            placeholder: if self.archived.is_empty() { "nothing archived · ⌘W archives a room".into() } else { "search archived rooms · ↵ restore".into() },
            ..Default::default()
        }
    }

    fn import_data(&self, m: &Menu) -> MenuData {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let items = self.imports.iter().enumerate().map(|(i, f)| {
            let open = self.threads.iter().any(|t| t.meta.session.as_deref() == Some(&f.id));
            let mut it = Item::new(f.title.clone(), f.kind.name().to_string(), Act::Import(i))
                .dot(self.pal.hue(&f.kind));
            it.hint = if open { "open".into() } else { ago(now - f.when) };
            it
        }).collect();
        MenuData {
            items: menu::filter(items, &m.query),
            placeholder: "search sessions · ↵ resume as a room".into(),
            ..Default::default()
        }
    }

    /// Resume a native session as a room, history filled from its log.
    fn open_import(&mut self, i: usize) {
        let Some(f) = self.imports.get(i).cloned() else { return };
        if let Some(j) = self.threads.iter().position(|t| t.meta.session.as_deref() == Some(&f.id)) {
            self.set_focus(j);
            return;
        }
        let blocks = crate::import::blocks(&f);
        let id = self.next_id;
        self.next_id += 1;
        let branch = git::root(&f.cwd).and_then(|_| git::branch(&f.cwd));
        let meta = ThreadMeta {
            id,
            title: f.title.clone(),
            kind: f.kind.clone(),
            model: None,
            cwd: f.cwd.clone(),
            branch,
            session: Some(f.id.clone()),
            bili: false,
            effort: None,
            spend: 0.0,
                prior: 0.0,
            tokens: 0,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        };
        let mut t = Thread::new(meta, blocks, true);
        if f.when > 0 {
            let when = f.when as u64;
            t.updated = when;
            let ago = Duration::from_secs(unix_now().saturating_sub(when));
            t.since = Instant::now().checked_sub(ago).unwrap_or(t.since);
        }
        t.push(Block::Notice(format!("resumed {} session {}; the agent keeps its own context", f.kind.name(), short_id(&f.id))));
        self.threads.push(t);
        let i = self.threads.len() - 1;
        self.set_focus(i);
        self.ensure_running(i);
        self.save(i);
    }

    /// Write the focused room to data_dir/exports; returns the path.
    fn export(&mut self, json: bool) -> Option<PathBuf> {
        self.export_at(self.focus, json)
    }

    fn export_of(&mut self, i: usize) -> Option<PathBuf> {
        self.export_at(i, false)
    }

    fn export_at(&mut self, i: usize, json: bool) -> Option<PathBuf> {
        let t = self.threads.get(i)?;
        let dir = crate::store::data_dir().join("exports");
        let _ = std::fs::create_dir_all(&dir);
        let slug: String = t.meta.title.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).take(40).collect();
        let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let path = dir.join(format!("{}-{ts}.{}", slug.trim_matches('-'), if json { "json" } else { "md" }));
        let kind = t.meta.kind.name();
        let body = if json {
            crate::import::json(&t.meta.title, kind, t.meta.session.as_deref(), &t.meta.cwd, &t.blocks)
        } else {
            crate::import::markdown(&t.meta.title, kind, &t.blocks)
        };
        match std::fs::write(&path, body) {
            Ok(()) => Some(path),
            Err(e) => {
                self.say(format!("export failed: {e}"));
                None
            }
        }
    }

    pub fn open_usage(&mut self) {
        self.view = View::Usage { rows: None, range: 2, all: self.focused().is_none(), scroll: 0 };
        self.note_dock(DockTab::Usage);
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let (rows, off) = crate::usage::scan(&crate::store::data_dir());
            let _ = out.send(Msg::Usage(rows, off));
        });
    }

    pub fn open_worktrees(&mut self) {
        self.welcome = false;
        self.launcher = false;
        self.menu = None;
        let repo = self.focused().and_then(|t| git::root(&t.meta.cwd)).or_else(|| git::root(&self.cwd));
        self.view = View::Worktrees {
            repo: repo.clone(),
            items: repo.is_none().then(Vec::new),
            sel: 0,
            scroll: 0,
            main_dirty: false,
            confirm_merge: None,
            confirm_remove: None,
            busy: repo.is_some(),
            error: repo.is_none().then(|| "Not in a git repository".to_string()),
        };
        self.note_dock(DockTab::Worktrees);
        self.refresh_worktrees();
    }

    pub fn refresh_worktrees(&mut self) {
        let View::Worktrees { repo: Some(repo), busy, error, .. } = &mut self.view else { return };
        *busy = true;
        *error = None;
        let repo = repo.clone();
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let _ = out.send(Msg::Worktrees(git::list_worktrees(&repo)));
        });
    }

    /// Match raw git worktrees against active rooms, archived rooms, and orphaned entries,
    /// filtering to kiln-managed or room-owned worktrees.
    pub fn build_worktree_items(&self, raw: Vec<git::Worktree>) -> Vec<WorktreeItem> {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let wt_base = canon(&crate::store::data_dir().join("worktrees"));
        let archived = self.store.as_ref().and_then(|s| s.archived_worktrees().ok()).unwrap_or_default();

        let mut out = Vec::new();
        for wt in raw {
            if wt.is_main {
                continue;
            }
            let wt_canon = canon(&wt.path);
            let owner = if let Some(t) = self
                .threads
                .iter()
                .filter(|t| t.meta.parent.is_none())
                .find(|t| canon(&t.meta.cwd) == wt_canon || (wt.branch.is_some() && t.meta.branch.as_deref() == wt.branch.as_deref()))
                .or_else(|| {
                    self.threads
                        .iter()
                        .find(|t| canon(&t.meta.cwd) == wt_canon || (wt.branch.is_some() && t.meta.branch.as_deref() == wt.branch.as_deref()))
                }) {
                let root = self.idx(t.meta.id).map(|i| self.root_of(i));
                let busy = root.is_some_and(|r| self.threads[r].busy);
                WorktreeOwner::Active {
                    id: t.meta.id,
                    title: t.meta.title.clone(),
                    agent: t.meta.kind.name().to_string(),
                    busy,
                }
            } else if let Some((id, title, agent, _, _)) = archived
                .iter()
                .find(|(_, _, _, cwd, branch)| canon(cwd) == wt_canon || (wt.branch.is_some() && branch.as_deref() == wt.branch.as_deref()))
            {
                WorktreeOwner::Archived {
                    id: *id,
                    title: title.clone(),
                    agent: agent.clone(),
                }
            } else {
                WorktreeOwner::Orphaned
            };

            let is_kiln = wt_canon.starts_with(&wt_base)
                || wt.branch.as_deref().is_some_and(|b| b.starts_with("kiln/"))
                || !matches!(owner, WorktreeOwner::Orphaned);
            if is_kiln {
                out.push(WorktreeItem { wt, owner });
            }
        }
        out.sort_by_key(|item| {
            let rank = match item.owner {
                WorktreeOwner::Active { .. } => 0u8,
                WorktreeOwner::Archived { .. } => 1,
                WorktreeOwner::Orphaned => 2,
            };
            (rank, item.wt.branch.clone().unwrap_or_default(), item.wt.path.clone())
        });
        out
    }

    fn worktree_focus(&mut self, idx: usize) {
        let item = match &self.view {
            View::Worktrees { items: Some(list), .. } => list.get(idx).cloned(),
            _ => None,
        };
        let Some(item) = item else { return };
        match item.owner {
            WorktreeOwner::Active { id, .. } => {
                if let Some(i) = self.idx(id) {
                    self.view = View::Chat;
                    self.set_focus(i);
                }
            }
            WorktreeOwner::Archived { id, .. } => {
                if item.wt.prunable || !item.wt.path.exists() {
                    self.say("worktree directory is missing on disk; remove/prune it instead");
                } else {
                    self.restore_room(id);
                }
            }
            WorktreeOwner::Orphaned => self.say("no room belongs to this worktree"),
        }
    }

    fn worktree_thread_state(&self, item: &WorktreeItem) -> (bool, bool) {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let wt_canon = canon(&item.wt.path);
        let mut busy = matches!(item.owner, WorktreeOwner::Active { busy: true, .. });
        let mut live = false;
        for (i, t) in self.threads.iter().enumerate() {
            let in_wt = canon(&t.meta.cwd) == wt_canon
                || matches!(item.owner, WorktreeOwner::Active { id, .. } if t.meta.id == id || t.meta.parent == Some(id));
            if in_wt {
                let r = self.root_of(i);
                if t.busy || t.starting || self.threads[r].busy || self.threads[r].starting {
                    busy = true;
                }
                if t.tx.is_some() {
                    live = true;
                }
            }
        }
        (busy, live)
    }

    fn worktree_merge(&mut self, idx: usize, confirmed: bool) {
        let (repo, item, main_dirty, already_confirmed) = match &self.view {
            View::Worktrees { repo: Some(repo), items: Some(list), main_dirty, confirm_merge, busy, .. } => {
                if *busy {
                    return;
                }
                let Some(item) = list.get(idx).cloned() else { return };
                let already = confirm_merge.as_ref().is_some_and(|p| p == &item.wt.path);
                (repo.clone(), item, *main_dirty, already)
            }
            _ => return,
        };
        let Some(branch) = item.wt.branch.clone() else {
            self.say("worktree has detached HEAD; cannot merge");
            return;
        };
        let (owner_busy, _) = self.worktree_thread_state(&item);
        if owner_busy {
            let msg = "room is currently running; stop it before merging its worktree";
            if let View::Worktrees { error, confirm_merge, .. } = &mut self.view {
                *error = Some(msg.into());
                *confirm_merge = None;
            }
            self.say(msg);
            return;
        }
        if main_dirty {
            let msg = "cannot merge: main checkout has uncommitted changes; commit or stash them first (press r to refresh)";
            if let View::Worktrees { error, confirm_merge, .. } = &mut self.view {
                *error = Some(msg.into());
                *confirm_merge = None;
            }
            self.say(msg);
            return;
        }
        if !confirmed && !already_confirmed {
            if let View::Worktrees { confirm_merge, confirm_remove, error, .. } = &mut self.view {
                *confirm_merge = Some(item.wt.path.clone());
                *confirm_remove = None;
                *error = None;
            }
            return;
        }
        if let View::Worktrees { confirm_merge, confirm_remove, error, busy, .. } = &mut self.view {
            *confirm_merge = None;
            *confirm_remove = None;
            *error = None;
            *busy = true;
        }
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let res = git::merge_worktree(&repo, &branch);
            let _ = out.send(Msg::WorktreeDone { removed: None, res });
        });
    }

    fn worktree_remove(&mut self, idx: usize, force_confirmed: bool) {
        let (repo, item, already_confirmed) = match &self.view {
            View::Worktrees { repo: Some(repo), items: Some(list), confirm_remove, busy, .. } => {
                if *busy {
                    return;
                }
                let Some(item) = list.get(idx).cloned() else { return };
                let already = confirm_remove.as_ref().is_some_and(|p| p == &item.wt.path);
                (repo.clone(), item, already)
            }
            _ => return,
        };
        let (owner_busy, has_live_proc) = self.worktree_thread_state(&item);
        if owner_busy {
            let msg = "room is currently running; stop it before removing its worktree";
            if let View::Worktrees { error, confirm_remove, .. } = &mut self.view {
                *error = Some(msg.into());
                *confirm_remove = None;
            }
            self.say(msg);
            return;
        }
        let needs_confirm = item.wt.dirty || item.wt.ahead > 0 || has_live_proc;
        if needs_confirm && !force_confirmed && !already_confirmed {
            if let View::Worktrees { confirm_remove, confirm_merge, error, .. } = &mut self.view {
                *confirm_remove = Some(item.wt.path.clone());
                *confirm_merge = None;
                *error = None;
            }
            return;
        }
        if let View::Worktrees { confirm_remove, confirm_merge, error, busy, .. } = &mut self.view {
            *confirm_remove = None;
            *confirm_merge = None;
            *error = None;
            *busy = true;
        }
        if has_live_proc {
            let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let wt_canon = canon(&item.wt.path);
            for t in &mut self.threads {
                let in_wt = canon(&t.meta.cwd) == wt_canon
                    || matches!(item.owner, WorktreeOwner::Active { id, .. } if t.meta.id == id || t.meta.parent == Some(id));
                if in_wt && t.tx.is_some() {
                    t.tx = None;
                    t.starting = false;
                    t.asleep = true;
                }
            }
        }
        let path = item.wt.path;
        let branch = item.wt.branch;
        let force = item.wt.dirty;
        let delete_branch = item.wt.ahead == 0;
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let res = git::remove_worktree(&repo, &path, branch.as_deref(), force, delete_branch);
            let _ = out.send(Msg::WorktreeDone { removed: Some(path), res });
        });
    }

    fn worktree_prune_orphaned(&mut self) {
        let (repo, targets, skipped) = match &mut self.view {
            View::Worktrees { repo: Some(repo), items: Some(list), confirm_merge, confirm_remove, busy, error, .. } => {
                if *busy {
                    return;
                }
                let mut targets = Vec::new();
                let mut skipped = 0usize;
                for item in list.iter() {
                    if matches!(item.owner, WorktreeOwner::Orphaned) {
                        if !item.wt.dirty && item.wt.ahead == 0 {
                            targets.push((item.wt.path.clone(), item.wt.branch.clone()));
                        } else {
                            skipped += 1;
                        }
                    }
                }
                *confirm_merge = None;
                *confirm_remove = None;
                *error = None;
                *busy = true;
                (repo.clone(), targets, skipped)
            }
            _ => return,
        };
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let res = (|| -> Result<String, String> {
                git::prune_worktrees(&repo)?;
                let mut count = 0usize;
                for (path, branch) in targets {
                    git::remove_worktree(&repo, &path, branch.as_deref(), false, true)?;
                    count += 1;
                }
                if count == 0 && skipped == 0 {
                    Ok("no clean orphaned worktrees to prune".into())
                } else if skipped > 0 {
                    Ok(format!("pruned {count} clean orphaned worktree(s); {skipped} dirty/unmerged kept for confirmation"))
                } else {
                    Ok(format!("pruned {count} orphaned worktree(s)"))
                }
            })();
            let _ = out.send(Msg::WorktreeDone { removed: None, res });
        });
    }

    fn worktrees_key(&mut self, k: KeyEvent) -> bool {
        if !matches!(self.view, View::Worktrees { .. }) || !self.input.is_empty() || k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        let (sel, len, has_confirm_remove, has_confirm_merge) = match &self.view {
            View::Worktrees { items, sel, confirm_remove, confirm_merge, .. } => {
                (*sel, items.as_ref().map_or(0, Vec::len), confirm_remove.is_some(), confirm_merge.is_some())
            }
            _ => return false,
        };
        if has_confirm_remove {
            match k.code {
                KeyCode::Char('y') | KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => {
                    self.worktree_remove(sel, true);
                    return true;
                }
                KeyCode::Esc | KeyCode::Char('n') => {
                    if let View::Worktrees { confirm_remove, .. } = &mut self.view {
                        *confirm_remove = None;
                    }
                    return true;
                }
                _ => {}
            }
        }
        if has_confirm_merge {
            match k.code {
                KeyCode::Char('y') | KeyCode::Char('m') => {
                    self.worktree_merge(sel, true);
                    return true;
                }
                KeyCode::Esc | KeyCode::Char('n') => {
                    if let View::Worktrees { confirm_merge, .. } = &mut self.view {
                        *confirm_merge = None;
                    }
                    return true;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if let View::Worktrees { sel, confirm_merge, confirm_remove, .. } = &mut self.view {
                    *sel = sel.saturating_sub(1);
                    *confirm_merge = None;
                    *confirm_remove = None;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let View::Worktrees { sel, confirm_merge, confirm_remove, .. } = &mut self.view {
                    *sel = (*sel + 1).min(len.saturating_sub(1));
                    *confirm_merge = None;
                    *confirm_remove = None;
                }
            }
            KeyCode::Enter | KeyCode::Char('f') => self.worktree_focus(sel),
            KeyCode::Char('m') => self.worktree_merge(sel, false),
            KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => self.worktree_remove(sel, false),
            KeyCode::Char('p') => self.worktree_prune_orphaned(),
            KeyCode::Char('r') => self.refresh_worktrees(),
            KeyCode::Esc => self.view = View::Chat,
            _ => return false,
        }
        true
    }

    pub fn open_git_graph(&mut self) {
        self.welcome = false;
        let repo = git::root(self.workspace_dir());
        if matches!(&self.view, View::GitGraph(st) if st.repo == repo) {
            return;
        }
        let mut state = if let Some(pos) = self.parked_graph.iter().position(|st| st.repo == repo) {
            self.parked_graph.remove(pos)
        } else if let View::GitGraph(current) = &self.view {
            let mut state = GitGraphState::new(repo);
            state.all_branches = current.all_branches;
            Box::new(state)
        } else {
            Box::new(GitGraphState::new(repo))
        };
        let refresh = state.busy || state.repo.is_none();
        let load_detail = state.detail_loading.take().is_some();
        self.replace_workspace_view(View::GitGraph(state));
        if refresh {
            self.refresh_git_graph();
        } else if load_detail {
            self.load_graph_detail();
        }
    }

    pub fn refresh_git_graph(&mut self) {
        let View::GitGraph(st) = &mut self.view else { return };
        let Some(repo) = st.repo.clone() else {
            st.busy = false;
            st.error = Some("Not in a git repository".into());
            return;
        };
        st.busy = true;
        st.error = None;
        let all_branches = st.all_branches;
        let hidden = st.hidden_branches.clone();
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let res = git::graph_log_filtered(&repo, all_branches, &hidden, 200).map(|(_, commits, refs)| {
                let rows = git::build_graph_rows(&commits);
                (commits, rows, refs)
            });
            let _ = out.send(Msg::GitGraph { repo, all_branches, hidden, res });
        });
    }

    pub fn load_graph_detail(&mut self) {
        let View::GitGraph(st) = &mut self.view else { return };
        let Some(repo) = st.repo.clone() else { return };
        let filtered = st.filtered_commits();
        let Some(&idx) = filtered.get(st.sel) else {
            st.detail = None;
            st.detail_loading = None;
            return;
        };
        let hash = st.commits[idx].hash.clone();
        if st.detail.as_ref().is_some_and(|d| d.hash == hash) && st.detail_loading.is_none() {
            return;
        }
        st.detail_loading = Some(hash.clone());
        let out = self.out.clone();
        tokio::task::spawn_blocking(move || {
            let res = git::commit_detail(&repo, &hash);
            let _ = out.send(Msg::GitGraphDetail { repo, hash, res });
        });
    }

    fn select_graph_commit(&mut self, filtered_idx: usize, open_detail: bool) {
        let changed = if let View::GitGraph(st) = &mut self.view {
            let len = st.filtered_commits().len();
            if len == 0 {
                return;
            }
            let next = filtered_idx.min(len - 1);
            let changed = st.sel != next || (open_detail && !st.detail_open);
            st.sel = next;
            st.snap_sel = true;
            if open_detail {
                st.detail_open = true;
            }
            changed
        } else {
            false
        };
        if changed {
            self.load_graph_detail();
        }
    }

    fn graph_key(&mut self, k: KeyEvent) -> bool {
        if !matches!(self.view, View::GitGraph(_)) || k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        let mut need_detail = false;
        let mut need_refresh = false;
        let mut close_view = false;
        let mut jump_sel: Option<usize> = None;
        {
            let View::GitGraph(st) = &mut self.view else { return false };
            if st.searching {
                match k.code {
                    KeyCode::Esc | KeyCode::Enter => st.searching = false,
                    KeyCode::Backspace => {
                        st.query.pop();
                        st.sel = 0;
                        st.list_scroll = 0;
                        need_detail = true;
                    }
                    KeyCode::Char(c) => {
                        st.query.push(c);
                        st.sel = 0;
                        st.list_scroll = 0;
                        need_detail = true;
                    }
                    _ => return false,
                }
                if need_detail {
                    self.load_graph_detail();
                }
                return true;
            }
            let filtered_len = st.filtered_commits().len();
            let file_len = st.detail.as_ref().map_or(0, |d| d.files.len());
            match k.code {
                KeyCode::Esc => {
                    if !st.query.is_empty() {
                        st.query.clear();
                        st.sel = 0;
                        st.list_scroll = 0;
                        need_detail = true;
                    } else if st.detail_open {
                        st.detail_open = false;
                    } else {
                        close_view = true;
                    }
                }
                KeyCode::Char('/') => st.searching = true,
                KeyCode::Char('b') => {
                    st.all_branches = !st.all_branches;
                    st.sel = 0;
                    st.list_scroll = 0;
                    need_refresh = true;
                }
                KeyCode::Char('r') => need_refresh = true,
                KeyCode::Tab => {
                    if st.detail_open {
                        st.focus = match st.focus {
                            GraphFocus::Commits => GraphFocus::Files,
                            GraphFocus::Files => GraphFocus::Diff,
                            GraphFocus::Diff => GraphFocus::Commits,
                        };
                    }
                }
                KeyCode::Enter => {
                    if !st.detail_open {
                        st.detail_open = true;
                        need_detail = true;
                    } else if st.focus == GraphFocus::Commits {
                        st.focus = GraphFocus::Files;
                    } else if st.focus == GraphFocus::Files && file_len > 0 {
                        st.diff_scroll = 0;
                        st.focus = GraphFocus::Diff;
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => match st.focus {
                    GraphFocus::Commits => jump_sel = Some(st.sel.saturating_sub(1)),
                    GraphFocus::Files => {
                        st.file_sel = st.file_sel.saturating_sub(1);
                        st.diff_scroll = 0;
                    }
                    GraphFocus::Diff => st.diff_scroll = st.diff_scroll.saturating_sub(1),
                },
                KeyCode::Down | KeyCode::Char('j') => match st.focus {
                    GraphFocus::Commits => jump_sel = Some((st.sel + 1).min(filtered_len.saturating_sub(1))),
                    GraphFocus::Files => {
                        st.file_sel = (st.file_sel + 1).min(file_len.saturating_sub(1));
                        st.diff_scroll = 0;
                    }
                    GraphFocus::Diff => st.diff_scroll = st.diff_scroll.saturating_add(1),
                },
                KeyCode::PageUp => match st.focus {
                    GraphFocus::Commits => jump_sel = Some(st.sel.saturating_sub(10)),
                    GraphFocus::Files => {
                        st.file_sel = st.file_sel.saturating_sub(8);
                        st.diff_scroll = 0;
                    }
                    GraphFocus::Diff => {
                        let page = st.diff_area.map_or(10, |r| r.height.max(1) as usize);
                        st.diff_scroll = st.diff_scroll.saturating_sub(page);
                    }
                },
                KeyCode::PageDown => match st.focus {
                    GraphFocus::Commits => jump_sel = Some((st.sel + 10).min(filtered_len.saturating_sub(1))),
                    GraphFocus::Files => {
                        st.file_sel = (st.file_sel + 8).min(file_len.saturating_sub(1));
                        st.diff_scroll = 0;
                    }
                    GraphFocus::Diff => {
                        let page = st.diff_area.map_or(10, |r| r.height.max(1) as usize);
                        st.diff_scroll = st.diff_scroll.saturating_add(page);
                    }
                },
                KeyCode::Home => match st.focus {
                    GraphFocus::Commits => jump_sel = Some(0),
                    GraphFocus::Files => {
                        st.file_sel = 0;
                        st.diff_scroll = 0;
                    }
                    GraphFocus::Diff => st.diff_scroll = 0,
                },
                KeyCode::End => match st.focus {
                    GraphFocus::Commits => jump_sel = Some(filtered_len.saturating_sub(1)),
                    GraphFocus::Files => {
                        st.file_sel = file_len.saturating_sub(1);
                        st.diff_scroll = 0;
                    }
                    GraphFocus::Diff => st.diff_scroll = usize::MAX,
                },
                _ => return false,
            }
        }
        if close_view {
            self.select_workspace_tab(WorkspaceTab::Chat);
        } else if need_refresh {
            self.refresh_git_graph();
        } else if let Some(next) = jump_sel {
            self.select_graph_commit(next, false);
        } else if need_detail {
            self.load_graph_detail();
        }
        true
    }

    pub fn open_branch_menu(&mut self, target: crate::git::GraphRef, x: u16, y: u16) {
        let View::GitGraph(st) = &self.view else { return };
        let Some(repo) = st.repo.clone() else { return };
        self.room_menu = None;
        self.branches_dropdown = None;
        self.branch_menu = Some(BranchMenu {
            repo,
            target,
            x,
            y,
            sel: 0,
            mode: BranchMenuMode::Menu,
        });
    }

    pub fn branch_menu_act(&mut self, k: usize) {
        let Some(m) = self.branch_menu.as_mut() else { return };
        let acts = branch_menu_actions(&m.target);
        let Some(&act) = acts.get(k) else { return };
        match act {
            BranchAction::Rename => {
                let name = m.target.name.clone();
                let cursor = name.len();
                m.mode = BranchMenuMode::Rename { input: name, cursor };
            }
            BranchAction::Push => {
                let (remotes, remote_idx) = git::list_remotes_for_branch(&m.repo, &m.target.name);
                let sel = if remotes.is_empty() { 0 } else { 2 };
                m.mode = BranchMenuMode::Push {
                    remotes,
                    remote_idx,
                    force: false,
                    sel,
                };
            }
            BranchAction::Archive => {
                let p = git::default_archive_path(&m.repo, &m.target.name, "zip");
                let input = p.display().to_string();
                let cursor = input.len();
                m.mode = BranchMenuMode::Archive {
                    input,
                    cursor,
                    format_idx: 0,
                    sel: 0,
                };
            }
            BranchAction::ToggleFilter => {
                let name = m.target.name.clone();
                self.branch_menu = None;
                self.toggle_branch_filter(&name);
            }
            BranchAction::CopyName => {
                let name = m.target.name.clone();
                self.branch_menu = None;
                copy_text(&name);
                self.say(format!("copied {name}"));
            }
        }
    }

    fn toggle_branch_filter(&mut self, name: &str) {
        let changed = if let View::GitGraph(st) = &mut self.view {
            st.all_branches = true;
            if !st.hidden_branches.remove(name) {
                st.hidden_branches.insert(name.to_string());
            }
            st.sel = 0;
            st.list_scroll = 0;
            true
        } else {
            false
        };
        if changed {
            self.refresh_git_graph();
        }
    }

    fn branch_menu_confirm(&mut self) {
        let Some(m) = self.branch_menu.as_ref() else { return };
        let repo = m.repo.clone();
        let target = m.target.clone();
        match &m.mode {
            BranchMenuMode::Menu => {
                let s = m.sel;
                self.branch_menu_act(s);
            }
            BranchMenuMode::Rename { input, .. } => {
                let new_name = input.trim().to_string();
                if new_name.is_empty() {
                    return self.say("enter a new branch name");
                }
                if new_name == target.name {
                    self.branch_menu = None;
                    return self.say("branch name unchanged");
                }
                let old_name = target.name;
                self.branch_menu = None;
                let out = self.out.clone();
                tokio::task::spawn_blocking(move || {
                    let res = git::rename_branch(&repo, &old_name, &new_name);
                    let renamed = res.is_ok().then_some((old_name, new_name));
                    let _ = out.send(Msg::GitBranchDone { repo, renamed, res });
                });
            }
            BranchMenuMode::Push { remotes, remote_idx, force, .. } => {
                if remotes.is_empty() {
                    self.branch_menu = None;
                    return;
                }
                let remote = remotes[*remote_idx].clone();
                let branch = target.name;
                let force = *force;
                self.branch_menu = None;
                self.say(format!("pushing {branch} → {remote}…"));
                let out = self.out.clone();
                tokio::task::spawn_blocking(move || {
                    let res = git::push_branch(&repo, &remote, &branch, force);
                    let _ = out.send(Msg::GitBranchDone { repo, renamed: None, res });
                });
            }
            BranchMenuMode::Archive { input, .. } => {
                let raw = input.trim();
                if raw.is_empty() {
                    return self.say("enter an archive file path");
                }
                let path = if let Some(rest) = raw.strip_prefix("~/") {
                    dirs::home_dir().unwrap_or_default().join(rest)
                } else {
                    PathBuf::from(raw)
                };
                self.branch_menu = None;
                self.say("creating archive…");
                let out = self.out.clone();
                tokio::task::spawn_blocking(move || {
                    let res = git::create_archive(&repo, &target, &path);
                    let _ = out.send(Msg::GitBranchDone { repo, renamed: None, res });
                });
            }
        }
    }

    fn branch_menu_modal_opt(&mut self, opt: usize) {
        let Some(m) = self.branch_menu.as_mut() else { return };
        match &mut m.mode {
            BranchMenuMode::Push { remotes, remote_idx, force, sel } => match opt {
                0 => {
                    *sel = 0;
                    if remotes.len() > 1 {
                        *remote_idx = (*remote_idx + 1) % remotes.len();
                    }
                }
                1 => {
                    *sel = 1;
                    *force = !*force;
                }
                _ => {}
            },
            BranchMenuMode::Archive { input, cursor, format_idx, sel } => match opt {
                0 => *sel = 0,
                1 | 2 => {
                    *format_idx = if opt == 1 { 0 } else { 1 };
                    *sel = 1;
                    set_archive_extension(input, cursor, *format_idx);
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn branch_menu_key(&mut self, k: KeyEvent) {
        enum Step {
            Stay,
            Close,
            Confirm,
            Act(usize),
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let step = {
            let Some(m) = self.branch_menu.as_mut() else { return };
            match &mut m.mode {
                BranchMenuMode::Menu => {
                    let acts = branch_menu_actions(&m.target);
                    let n = acts.len();
                    match k.code {
                        KeyCode::Esc => Step::Close,
                        KeyCode::Up | KeyCode::BackTab => {
                            m.sel = (m.sel + n - 1) % n;
                            Step::Stay
                        }
                        KeyCode::Down | KeyCode::Tab => {
                            m.sel = (m.sel + 1) % n;
                            Step::Stay
                        }
                        KeyCode::Enter => Step::Act(m.sel),
                        KeyCode::Char(c) if !ctrl && !alt => {
                            let ch = c.to_ascii_lowercase();
                            let pos = acts.iter().position(|a| match a {
                                BranchAction::Rename => ch == 'r',
                                BranchAction::Push => ch == 'p',
                                BranchAction::Archive => ch == 'a',
                                BranchAction::ToggleFilter => ch == 'u',
                                BranchAction::CopyName => ch == 'c',
                            });
                            pos.map_or(Step::Stay, Step::Act)
                        }
                        _ => Step::Stay,
                    }
                }
                BranchMenuMode::Rename { input, cursor } => match k.code {
                    KeyCode::Esc => Step::Close,
                    KeyCode::Enter => Step::Confirm,
                    KeyCode::Left => {
                        *cursor = prev_char_idx(input, *cursor);
                        Step::Stay
                    }
                    KeyCode::Right => {
                        *cursor = next_char_idx(input, *cursor);
                        Step::Stay
                    }
                    KeyCode::Home => {
                        *cursor = 0;
                        Step::Stay
                    }
                    KeyCode::End => {
                        *cursor = input.len();
                        Step::Stay
                    }
                    KeyCode::Char('a') if ctrl => {
                        *cursor = 0;
                        Step::Stay
                    }
                    KeyCode::Char('e') if ctrl => {
                        *cursor = input.len();
                        Step::Stay
                    }
                    KeyCode::Char('u') if ctrl => {
                        input.drain(..*cursor);
                        *cursor = 0;
                        Step::Stay
                    }
                    KeyCode::Backspace => {
                        if *cursor > 0 {
                            let prev = prev_char_idx(input, *cursor);
                            input.drain(prev..*cursor);
                            *cursor = prev;
                        }
                        Step::Stay
                    }
                    KeyCode::Delete => {
                        if *cursor < input.len() {
                            let next = next_char_idx(input, *cursor);
                            input.drain(*cursor..next);
                        }
                        Step::Stay
                    }
                    KeyCode::Char(c) if !ctrl && !alt => {
                        input.insert(*cursor, c);
                        *cursor += c.len_utf8();
                        Step::Stay
                    }
                    _ => Step::Stay,
                },
                BranchMenuMode::Push { remotes, remote_idx, force, sel } => {
                    if remotes.is_empty() {
                        if matches!(k.code, KeyCode::Esc | KeyCode::Enter) {
                            Step::Close
                        } else {
                            Step::Stay
                        }
                    } else {
                        match k.code {
                            KeyCode::Esc => Step::Close,
                            KeyCode::Up | KeyCode::BackTab => {
                                *sel = (*sel + 3) % 4;
                                Step::Stay
                            }
                            KeyCode::Down | KeyCode::Tab => {
                                *sel = (*sel + 1) % 4;
                                Step::Stay
                            }
                            KeyCode::Left if *sel == 0 && !remotes.is_empty() => {
                                *remote_idx = (*remote_idx + remotes.len() - 1) % remotes.len();
                                Step::Stay
                            }
                            KeyCode::Right if *sel == 0 && !remotes.is_empty() => {
                                *remote_idx = (*remote_idx + 1) % remotes.len();
                                Step::Stay
                            }
                            KeyCode::Char(' ') if *sel == 1 => {
                                *force = !*force;
                                Step::Stay
                            }
                            KeyCode::Enter => match *sel {
                                0 if remotes.len() > 1 => {
                                    *remote_idx = (*remote_idx + 1) % remotes.len();
                                    Step::Stay
                                }
                                0 => {
                                    *sel = 2;
                                    Step::Stay
                                }
                                1 => {
                                    *force = !*force;
                                    Step::Stay
                                }
                                2 => Step::Confirm,
                                _ => Step::Close,
                            },
                            _ => Step::Stay,
                        }
                    }
                }
                BranchMenuMode::Archive { input, cursor, format_idx, sel } => match k.code {
                    KeyCode::Esc => Step::Close,
                    KeyCode::Tab => {
                        *sel = (*sel + 1) % 4;
                        Step::Stay
                    }
                    KeyCode::BackTab => {
                        *sel = (*sel + 3) % 4;
                        Step::Stay
                    }
                    KeyCode::Up if *sel > 0 => {
                        *sel -= 1;
                        Step::Stay
                    }
                    KeyCode::Down if *sel < 3 => {
                        *sel += 1;
                        Step::Stay
                    }
                    KeyCode::Enter => match *sel {
                        0 | 2 => Step::Confirm,
                        1 => {
                            *format_idx = 1 - *format_idx;
                            set_archive_extension(input, cursor, *format_idx);
                            Step::Stay
                        }
                        _ => Step::Close,
                    },
                    KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if *sel == 1 => {
                        *format_idx = 1 - *format_idx;
                        set_archive_extension(input, cursor, *format_idx);
                        Step::Stay
                    }
                    KeyCode::Left if *sel == 0 => {
                        *cursor = prev_char_idx(input, *cursor);
                        Step::Stay
                    }
                    KeyCode::Right if *sel == 0 => {
                        *cursor = next_char_idx(input, *cursor);
                        Step::Stay
                    }
                    KeyCode::Home if *sel == 0 => {
                        *cursor = 0;
                        Step::Stay
                    }
                    KeyCode::End if *sel == 0 => {
                        *cursor = input.len();
                        Step::Stay
                    }
                    KeyCode::Char('a') if ctrl && *sel == 0 => {
                        *cursor = 0;
                        Step::Stay
                    }
                    KeyCode::Char('e') if ctrl && *sel == 0 => {
                        *cursor = input.len();
                        Step::Stay
                    }
                    KeyCode::Char('u') if ctrl && *sel == 0 => {
                        input.drain(..*cursor);
                        *cursor = 0;
                        Step::Stay
                    }
                    KeyCode::Backspace if *sel == 0 => {
                        if *cursor > 0 {
                            let prev = prev_char_idx(input, *cursor);
                            input.drain(prev..*cursor);
                            *cursor = prev;
                        }
                        Step::Stay
                    }
                    KeyCode::Delete if *sel == 0 => {
                        if *cursor < input.len() {
                            let next = next_char_idx(input, *cursor);
                            input.drain(*cursor..next);
                        }
                        Step::Stay
                    }
                    KeyCode::Char(c) if *sel == 0 && !ctrl && !alt => {
                        input.insert(*cursor, c);
                        *cursor += c.len_utf8();
                        Step::Stay
                    }
                    _ => Step::Stay,
                },
            }
        };
        match step {
            Step::Stay => {}
            Step::Close => self.branch_menu = None,
            Step::Confirm => self.branch_menu_confirm(),
            Step::Act(idx) => self.branch_menu_act(idx),
        }
    }

    fn branches_dropdown_key(&mut self, k: KeyEvent) {
        enum DropAct {
            None,
            Close,
            All,
            Current,
            Toggle(String),
        }
        let act = {
            let Some(dd) = self.branches_dropdown.as_mut() else { return };
            let View::GitGraph(st) = &self.view else {
                self.branches_dropdown = None;
                return;
            };
            let total = 2 + st.available_refs.len();
            match k.code {
                KeyCode::Esc => DropAct::Close,
                KeyCode::Up | KeyCode::BackTab => {
                    dd.sel = (dd.sel + total - 1) % total;
                    dd.snap = true;
                    DropAct::None
                }
                KeyCode::Down | KeyCode::Tab => {
                    dd.sel = (dd.sel + 1) % total;
                    dd.snap = true;
                    DropAct::None
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if dd.sel == 0 {
                        DropAct::All
                    } else if dd.sel == 1 {
                        DropAct::Current
                    } else if let Some(r) = st.available_refs.get(dd.sel - 2) {
                        DropAct::Toggle(r.name.clone())
                    } else {
                        DropAct::None
                    }
                }
                _ => DropAct::None,
            }
        };
        match act {
            DropAct::None => {}
            DropAct::Close => self.branches_dropdown = None,
            DropAct::All => self.click(Hit::GraphBranchFilterAll, 0, 0),
            DropAct::Current => self.click(Hit::GraphBranchFilterCurrent, 0, 0),
            DropAct::Toggle(name) => self.toggle_branch_filter(&name),
        }
    }

    /// Project the usage view scopes to: the focused room's repo, else cwd's.
    pub fn usage_project(&self) -> String {
        let dir = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        crate::git::root(&dir).unwrap_or(dir).to_string_lossy().into_owned()
    }

    fn git_job(&mut self, f: impl FnOnce(&std::path::Path) -> Result<String, String> + Send + 'static) {
        let Some(t) = self.focused() else { return };
        let (id, dir, out) = (t.meta.id, t.meta.cwd.clone(), self.out.clone());
        tokio::task::spawn_blocking(move || {
            let _ = out.send(Msg::GitDone(id, f(&dir)));
        });
    }

    // ----------------------------------------------------------------- input

    /// Follow the same stacking order as a click. Only single-line controls
    /// take the underline, keeping the transcript steady under the pointer.
    pub fn hovered_control(&self) -> Option<Rect> {
        let (x, y) = self.pointer?;
        let inside = |r: &Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        if let Some((r, _)) = self.menu_rows.iter().find(|(r, _)| inside(r)) {
            return Some(*r);
        }
        if self.image_popup.is_some() {
            return self.hits.iter().rev().find(|(r, h)| inside(r) && matches!(h, Hit::CloseImagePopup)).map(|(r, _)| *r);
        }
        if self.video.is_some() {
            return self.hits.iter().rev().find(|(r, h)| inside(r) && matches!(h, Hit::CloseVideo | Hit::PopupVideoToggle | Hit::PopupVideoLoop)).map(|(r, _)| *r);
        }
        if self.menu.is_some() { return None; }
        let (r, action) = self.hits.iter().rev().find(|(r, _)| inside(r))?;
        (r.height <= 3 && !matches!(action, Hit::Composer { .. } | Hit::Focus(_) | Hit::Code { .. } | Hit::DiffSel(_) | Hit::GraphSelect(_) | Hit::GraphFile(_) | Hit::GraphBranchModalCard)).then_some(*r)
    }

    pub fn on_event(&mut self, ev: Event) {
        let input = matches!(ev, Event::Key(_) | Event::Paste(_) | Event::Mouse(crossterm::event::MouseEvent { kind: crossterm::event::MouseEventKind::Down(_) | crossterm::event::MouseEventKind::ScrollUp | crossterm::event::MouseEventKind::ScrollDown | crossterm::event::MouseEventKind::ScrollLeft | crossterm::event::MouseEventKind::ScrollRight, .. }));
        if input {
            // Any key or click lands the entrance at once; nothing waits on art.
            if self.entering() {
                self.entrance_at = None;
            }
            self.rekindle_at = None;
            self.last_input = Instant::now();
            self.dirty = true;
        }
        match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k),
            Event::Paste(s) if self.secret_for.is_some() => {
                self.secret_buf.push_str(s.trim());
                self.dirty = true;
            }
            Event::Paste(s) if self.menu.as_ref().is_some_and(|m| matches!(m.kind, MenuKind::Folders(_))) => {
                let m = self.menu.as_mut().unwrap();
                m.query.push_str(&s.trim().replace(['\r', '\n'], " "));
                m.sel = 0;
                m.top = 0;
            }
            Event::Paste(s) if self.todo_box && matches!(self.view, View::Todo { .. }) => {
                self.todo_insert(&s);
            }
            Event::Paste(s) if matches!(self.view, View::File) && self.side_file.as_ref().is_some_and(SideFile::is_editing) => {
                self.side_file_paste(&s);
            }
            Event::Paste(s) if self.branch_menu.as_ref().is_some_and(|m| matches!(m.mode, BranchMenuMode::Rename { .. } | BranchMenuMode::Archive { .. })) => {
                let clean = s.trim().replace(['\r', '\n'], "");
                if let Some(m) = self.branch_menu.as_mut() {
                    match &mut m.mode {
                        BranchMenuMode::Rename { input, cursor } => {
                            input.insert_str(*cursor, &clean);
                            *cursor += clean.len();
                        }
                        BranchMenuMode::Archive { input, cursor, sel, .. } => {
                            *sel = 0;
                            input.insert_str(*cursor, &clean);
                            *cursor += clean.len();
                        }
                        _ => {}
                    }
                }
            }
            Event::Paste(s) if self.workspace_view_open() => {
                if matches!(self.view, View::Files) && self.menu.is_none() && self.file_menu.is_none() {
                    let dir = self.paste_dir(self.explorer.selected.as_deref());
                    if s.is_empty() {
                        self.paste_files(dir, None);
                    } else if let Some(paths) = dropped_paths(&s) {
                        self.paste_files(dir, Some(paths.into_iter().map(PathBuf::from).collect()));
                    }
                } else if let View::GitGraph(st) = &mut self.view && st.searching {
                    st.query.push_str(&s.replace(['\r', '\n'], " "));
                    st.sel = 0;
                    st.list_scroll = 0;
                    self.load_graph_detail();
                }
            }
            Event::Paste(s) if s.is_empty() && crate::attachment::NATIVE => self.request_attachment(true),
            Event::Paste(s) => self.paste_text(&s),
            Event::Mouse(m) => {
                if self.welcome && matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
                    let code = if m.kind == MouseEventKind::ScrollUp { KeyCode::Up } else { KeyCode::Down };
                    self.on_key(KeyEvent::new(code, KeyModifiers::NONE)); self.dirty = true; return;
                }
                if m.kind == MouseEventKind::Moved {
                    let old = self.hovered_control();
                    self.pointer = Some((m.column, m.row));
                    if self.menu.as_ref().is_some_and(|menu| menu.kind == MenuKind::Model) {
                        if let Some((_, row)) = self.menu_rows.iter().find(|(r,k)| *k < menu::TAB && r.contains(ratatui::layout::Position::new(m.column,m.row))) {
                            let row = *row;
                            if self.menu.as_ref().is_some_and(|m| m.sel != row) {
                                self.menu.as_mut().unwrap().sel = row;
                                self.fix_effort();
                                self.dirty = true;
                            }
                        }
                    }
                    if old != self.hovered_control() { self.hover_since = Instant::now(); self.dirty = true; }
                    return;
                }
                let hit = |r: &Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
                if self.image_popup.is_some() {
                    match m.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            let on_close = self.hits.iter().rev().any(|(r, h)| matches!(h, Hit::CloseImagePopup) && hit(r));
                            let outside = self.image_popup.as_ref().and_then(|p| p.area).is_some_and(|r| !hit(&r));
                            if on_close || outside {
                                self.image_popup = None;
                            }
                        }
                        MouseEventKind::Down(MouseButton::Right) => {
                            if self.image_popup.as_ref().and_then(|p| p.area).is_some_and(|r| !hit(&r)) {
                                self.image_popup = None;
                            }
                        }
                        _ => {}
                    }
                    self.dirty = true;
                    return;
                }
                if self.video.is_some() {
                    match m.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            let target = self.hits.iter().rev().find(|(r, h)| {
                                hit(r) && matches!(h, Hit::CloseVideo | Hit::PopupVideoToggle | Hit::PopupVideoLoop | Hit::PopupVideoSeek { .. })
                            }).map(|p| p.1.clone());
                            if let Some(h) = target {
                                self.click(h, m.column, m.row);
                            } else if self.video_area.is_some_and(|r| !hit(&r)) {
                                self.video = None;
                                self.video_area = None;
                            }
                        }
                        MouseEventKind::Down(MouseButton::Right) => {
                            if self.video_area.is_some_and(|r| !hit(&r)) {
                                self.video = None;
                                self.video_area = None;
                            }
                        }
                        _ => {}
                    }
                    self.dirty = true;
                    return;
                }
                let on_menu = self.menu_rows.iter().find(|(r, _)| hit(r)).map(|p| p.1);
                match (m.kind, on_menu) {
                    (MouseEventKind::Drag(MouseButton::Left), Some(k)) if k >= menu::EFFORT => {
                        self.menu_click(k);
                        self.dirty = true;
                        return;
                    }
                    (MouseEventKind::Down(MouseButton::Left), Some(k)) => {
                        self.menu_click(k);
                        self.dirty = true;
                        return;
                    }
                    (MouseEventKind::ScrollUp | MouseEventKind::ScrollDown, Some(_)) => {
                        let code = if m.kind == MouseEventKind::ScrollUp { KeyCode::Up } else { KeyCode::Down };
                        let key = KeyEvent::new(code, KeyModifiers::NONE);
                        if self.menu.is_some() {
                            self.menu_key(key);
                        } else {
                            self.slash_key(key);
                        }
                        self.dirty = true;
                        return;
                    }
                    (MouseEventKind::Down(MouseButton::Left), None) if self.menu.is_some() => {
                        self.menu = None;
                        self.dirty = true;
                        return;
                    }
                    _ => {}
                }
                match m.kind {
                    MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
                    | MouseEventKind::ScrollLeft
                    | MouseEventKind::ScrollRight => {
                        self.clear_selection();
                        if matches!(self.view, View::File)
                            && self.side_file.as_ref().is_some_and(|sf| sf.preview_is_pdf() && sf.area.is_some_and(|r| hit(&r)))
                        {
                            if m.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
                                && matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown)
                            {
                                self.side_file_zoom(if m.kind == MouseEventKind::ScrollUp { 1 } else { -1 });
                            } else if matches!(m.kind, MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight)
                                || m.modifiers.contains(KeyModifiers::SHIFT)
                            {
                                let dx = if matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft) { -4isize } else { 4 };
                                if let Some(sf) = self.side_file.as_mut() {
                                    sf.pan_x = sf.pan_x.saturating_add_signed(dx).min(sf.pdf_max_pan.0);
                                }
                            } else if let Some(sf) = self.side_file.as_mut() {
                                let dy = if m.kind == MouseEventKind::ScrollUp { -2isize } else { 2 };
                                sf.scroll = sf.scroll.saturating_add_signed(dy).min(sf.pdf_max_pan.1);
                            }
                            self.spawn_side_file_pdf_prefetch();
                            return;
                        }
                        if matches!(m.kind, MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight) {
                            return;
                        }
                        let d = if m.kind == MouseEventKind::ScrollUp { 3 } else { -3 };
                        if let Some(dd) = self.branches_dropdown.as_mut()
                            && dd.area.as_ref().is_some_and(hit)
                        {
                            dd.scroll = dd.scroll.saturating_add_signed(-d);
                            return;
                        }
                        if self.menu.is_none() && self.side_list.as_ref().is_some_and(hit) {
                            self.scroll_sidebar(-d);
                            return;
                        }
                        if matches!(self.view, View::Diff { .. })
                            && let Some((_, top)) = self.diff_list.filter(|(r, _)| hit(r))
                        {
                            self.diff_list_top = Some(top.saturating_add_signed(-d));
                            return;
                        }
                        if matches!(self.view, View::Files) {
                            let files = &mut self.explorer;
                            if files.tree_area.as_ref().is_some_and(hit) {
                                files.top = files.top.saturating_add_signed(-d);
                                return;
                            }
                            if files.preview_area.as_ref().is_some_and(hit) {
                                files.preview_top = files.preview_top.saturating_add_signed(-d);
                                return;
                            }
                        }
                        if matches!(self.view, View::File)
                            && self.side_file.as_ref().and_then(|sf| sf.area).is_some_and(|r| hit(&r))
                        {
                            self.scroll(d);
                            return;
                        }
                        match self.panes.iter().find(|(r, _)| hit(r)).map(|p| p.1) {
                            Some(i) if matches!(self.view, View::Chat | View::Diff { .. } | View::Files | View::File)
                                || self.panel().is_some_and(|p| p.0 != i) => {
                                if let Some(t) = self.threads.get_mut(i) {
                                    t.scroll = (t.scroll as isize + d).max(0) as usize;
                                }
                                // The glide tick draws; a trackpad burst costs one frame per frame.
                                return;
                            }
                            _ => self.scroll(d),
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some((sx, sy, px0, py0)) = self.pdf_drag {
                            if let Some(sf) = self.side_file.as_mut() {
                                let dx = sx as isize - m.column as isize;
                                let dy = sy as isize - m.row as isize;
                                sf.pan_x = px0.saturating_add_signed(dx).min(sf.pdf_max_pan.0);
                                sf.scroll = py0.saturating_add_signed(dy).min(sf.pdf_max_pan.1);
                                sf.shown_pan_x = sf.pan_x as f32;
                                sf.shown_scroll = sf.scroll as f32;
                                self.dirty = true;
                            }
                            self.spawn_side_file_pdf_prefetch();
                            return;
                        }
                        if let Some(d) = self.doc_drag.as_mut() {
                            d.at = (m.column, m.row);
                            d.moved |= d.from.0.abs_diff(m.column) + d.from.1.abs_diff(m.row) * 2 >= 3;
                            self.dirty = true;
                            return;
                        }
                        if let Some((y, h, max)) = self.doc_bar {
                            self.doc_bar_to(y, h, max, m.row);
                            self.dirty = true;
                            return;
                        }
                        if let Some((x, width)) = self.resizing {
                            let left = m.column.saturating_sub(x);
                            self.split_percent = ((left as u32 * 100 / width.max(1) as u32) as u16).clamp(30, 70);
                            self.dirty = true;
                            return;
                        }
                        let Some((room, y, h, max)) = self.drag else {
                            if let Some(anchor) = self.sel_anchor {
                                self.sel_at = Some((m.column, m.row));
                                self.sel_moved |= selection_range(anchor, (m.column, m.row), self.sel_bounds).is_some();
                                if self.sel_moved {
                                    self.pending_click = None;
                                }
                                self.dirty = true;
                            }
                            return;
                        };
                        self.bar_to(room, y, h, max, m.row);
                        return;
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        self.drag = None;
                        self.resizing = None;
                        self.doc_bar = None;
                        self.pdf_drag = None;
                        if let Some(d) = self.doc_drag.take() {
                            let over = self.hits.iter().rev().find(|(r, _)| hit(r)).map(|p| p.1.clone());
                            if !d.moved {
                                // A click: read it.
                                self.open_doc(d.path, None);
                            } else if let Some(Hit::Composer { room, .. }) = over {
                                if let Some(r) = room.filter(|&r| r != self.focus) {
                                    self.set_focus(r);
                                }
                                self.attach_files(vec![d.path.to_string_lossy().into_owned()]);
                            } else {
                                self.say("drop it on the message box to attach it");
                            }
                            self.dirty = true;
                        }
                        let pending = self.pending_click.take();
                        if self.sel_moved {
                            self.copy_selection();
                            self.sel_moved = false;
                            self.dirty = true;
                        } else {
                            self.clear_selection();
                            if let Some((h, col, row)) = pending {
                                self.click(h, col, row);
                                self.dirty = true;
                            }
                        }
                        return;
                    }
                    MouseEventKind::Down(MouseButton::Right) => {
                        if self.menu.as_ref().is_some_and(|m| matches!(m.kind, MenuKind::Folders(_))) {
                            return;
                        }
                        let tree = matches!(self.view, View::Files) && self.explorer.tree_area.is_some_and(|r| hit(&r));
                        let target = self.file_target_at(m.column, m.row)
                            .or_else(|| tree.then(|| (self.explorer.root.clone(), None)));
                        if let Some((path, line)) = target {
                            self.room_menu = None;
                            self.branch_menu = None;
                            self.branches_dropdown = None;
                            let room = self.panes.iter().find(|(r, _)| hit(r))
                                .and_then(|(_, i)| self.threads.get(*i)).map(|t| t.meta.id);
                            let paste_dir = tree.then(|| self.paste_dir(Some(&path)));
                            if tree {
                                self.explorer.selected = (path != self.explorer.root).then(|| path.clone());
                            }
                            self.file_menu = Some(FileMenu { room, path, line, paste_dir, x: m.column, y: m.row, sel: 0 });
                            self.dirty = true;
                            return;
                        }
                        self.file_menu = None;
                        if matches!(self.view, View::GitGraph(_))
                            && let Some(gref) = self.hits.iter().rev().find_map(|(r, h)| match h {
                                Hit::GraphRef(gref) if hit(r) => Some(gref.clone()),
                                _ => None,
                            })
                        {
                            self.open_branch_menu(gref, m.column, m.row);
                            return;
                        }
                        self.branch_menu = None;
                        self.branches_dropdown = None;
                        let room = self.rooms.iter().find(|(r, _)| hit(r)).map(|p| p.1)
                            .or_else(|| self.hits.iter().rev().find_map(|(r, h)| match h {
                                Hit::Focus(i) if hit(r) => Some(*i),
                                _ => None,
                            }));
                        self.room_menu = match room {
                            Some(i) if i < self.threads.len() => {
                                let r = self.root_of(i);
                                Some(RoomMenu { room: self.threads[r].meta.id, x: m.column, y: m.row, sel: 0, confirm: false })
                            }
                            _ => None,
                        };
                    }
                    MouseEventKind::Down(MouseButton::Left) if self.file_menu.is_some() => {
                        match self.hits.iter().rev().find(|(r, _)| hit(r)).map(|p| p.1.clone()) {
                            Some(Hit::FileAct(k)) => {
                                self.file_act(k);
                                return;
                            }
                            _ => self.file_menu = None,
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) if self.branch_menu.is_some() => {
                        match self.hits.iter().rev().find(|(r, _)| hit(r)).map(|p| p.1.clone()) {
                            Some(h @ (Hit::GraphBranchAct(_)
                                | Hit::GraphBranchModalOpt(_)
                                | Hit::GraphBranchModalConfirm
                                | Hit::GraphBranchModalCancel
                                | Hit::GraphBranchModalCard)) => {
                                self.click(h, m.column, m.row);
                            }
                            _ => self.branch_menu = None,
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) if self.branches_dropdown.is_some() => {
                        match self.hits.iter().rev().find(|(r, _)| hit(r)).map(|p| p.1.clone()) {
                            Some(h @ (Hit::GraphBranchFilterAll
                                | Hit::GraphBranchFilterCurrent
                                | Hit::GraphBranchFilterToggle(_))) => {
                                self.click(h, m.column, m.row);
                            }
                            Some(Hit::GraphBranchesMenu) => self.branches_dropdown = None,
                            _ => self.branches_dropdown = None,
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) if self.room_menu.is_some() => {
                        match self.hits.iter().rev().find(|(r, _)| hit(r)).map(|p| p.1.clone()) {
                            Some(Hit::RoomAct(k)) => self.room_act(k),
                            _ => self.room_menu = None,
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let had_sel = self.sel_anchor.is_some();
                        let target = self.hits.iter().rev().find(|(r, _)| hit(r)).map(|p| p.1.clone());
                        if matches!(target, Some(Hit::Composer { .. })) {
                            self.dock_keys = false;
                            self.todo_box = false;
                        }
                        if matches!(target, Some(Hit::TodoBox)) {
                            self.todo_box = true;
                        }
                        if matches!(target, Some(Hit::FileSideFocus | Hit::FileSideCsvCell { .. } | Hit::FileSideTextClick { .. })) {
                            if let Some(sf) = &mut self.side_file {
                                sf.focus = true;
                            }
                        }
                        if matches!(target, Some(Hit::FileSideFocus))
                            && matches!(self.view, View::File)
                            && self.side_file.as_ref().is_some_and(|sf| sf.preview_is_pdf() && sf.area.is_some_and(|r| hit(&r)))
                        {
                            let sf = self.side_file.as_ref().unwrap();
                            self.pdf_drag = Some((m.column, m.row, sf.pan_x, sf.scroll));
                            self.clear_selection();
                            return;
                        }
                        let defer_click = matches!(target, Some(
                            Hit::Code { .. }
                            | Hit::Fold { .. }
                            | Hit::DiffSel(_)
                            | Hit::ChatLink { .. }
                            | Hit::ChatFile { .. }
                            | Hit::FileSideFocus
                            | Hit::FileSideCsvCell { .. }
                            | Hit::FileSideTextClick { .. }
                        ));
                        let selecting = target.is_none() || defer_click || matches!(target, Some(Hit::Composer { .. } | Hit::TodoBox));
                        if selecting {
                            let pos = ratatui::layout::Position::new(m.column, m.row);
                            self.sel_anchor = Some((m.column, m.row));
                            self.sel_at = Some((m.column, m.row));
                            self.sel_bounds = self.sel_regions.iter().rev().find(|r| r.contains(pos)).copied();
                            self.sel_moved = false;
                            self.pending_click = if defer_click { target.clone().map(|h| (h, m.column, m.row)) } else { None };
                        } else {
                            self.clear_selection();
                        }
                        // A click inside a pane focuses it first, so the action lands there.
                        let pane = self.rooms.iter().chain(self.panes.iter()).find(|(r, _)| hit(r)).map(|p| p.1);
                        if let Some(i) = pane {
                            if i != self.focus {
                                self.set_focus(i);
                            }
                        }
                        // A document in the list: picked up; a click (no drag) opens it on release.
                        if let Some(Hit::Doc(k)) = target {
                            if let View::Docs { sel, .. } = &mut self.view {
                                *sel = k;
                            }
                            if let Some(e) = self.docs.entries.as_ref().and_then(|l| l.get(k)) {
                                self.doc_drag = Some(DocDrag { path: e.path.clone(), from: (m.column, m.row), at: (m.column, m.row), moved: false });
                            }
                            self.dirty = true;
                            return;
                        }
                        match target {
                            Some(h) if !defer_click => self.click(h, m.column, m.row),
                            Some(_) => {}
                            None if pane.is_none() && !had_sel => return,
                            None => {}
                        }
                    }
                    _ => return,
                }
            }
            Event::Resize(..) => self.clear_selection(),
            _ => return,
        }
        self.dirty = true;
    }

    /// The reader's scroll track: top is the start of the document.
    fn doc_bar_to(&mut self, y: u16, h: u16, max: usize, row: u16) {
        let f = (row.saturating_sub(y) as f32 / h.saturating_sub(1).max(1) as f32).clamp(0.0, 1.0);
        if let Some(o) = self.docs.open.as_mut() {
            o.scroll = (f * max as f32).round() as usize;
        }
    }

    fn request_attachment(&mut self, paste: bool) {
        if self.focused().is_some_and(|t| t.meta.research) {
            return self.say("Research uses public sources; paste a public URL instead");
        }
        if self.welcome || self.launcher || self.menu.is_some() || self.room_menu.is_some()
            || self.secret_for.is_some() || self.replying.is_some() || self.update_stage.is_some()
            || self.focused().is_some_and(|t| t.meta.lane.is_some())
            || self.threads.is_empty() && !matches!(self.view, View::Chat)
        {
            return;
        }
        if !crate::attachment::NATIVE {
            return self.say("Drag an image into the terminal or use /image <path>");
        }
        if self.attachment_room.is_some() {
            return;
        }
        self.attachment_room = Some(self.focused().map(|t| t.meta.id));
        let out = self.out.clone();
        let number = self.clipboard_images.len() + 1;
        tokio::spawn(async move {
            let result = if paste { crate::attachment::paste(number).await } else { crate::attachment::choose().await };
            let _ = out.send(Msg::Attachment(result));
        });
        self.say(if paste { "Reading clipboard…" } else { "Choose images to attach…" });
    }

    fn finish_attachment(&mut self, result: anyhow::Result<crate::attachment::Input>) {
        use crate::attachment::Input;
        let Some(room) = self.attachment_room.take() else { return };
        self.flash = None;
        let other = match room {
            Some(id) => match self.idx(id) {
                Some(i) if i == self.focus => None,
                Some(i) => Some(i),
                None => return,
            },
            None if self.threads.is_empty() => None,
            None => return,
        };
        let files = match result {
            Ok(Input::ClipboardImage(dir, path)) => {
                self.clipboard_images.push(dir);
                vec![path]
            }
            Ok(Input::Files(files)) => files,
            Ok(Input::Text(text)) => {
                if let Some(i) = other {
                    let t = &mut self.threads[i];
                    let text = text.replace("\r\n", "\n").replace('\r', "\n");
                    t.draft.insert_str(t.draft_cur, &text);
                    t.draft_cur += text.len();
                } else {
                    self.paste_text(&text);
                }
                return;
            }
            Err(e) => return self.say(format!("{e} · drag an image here or use /image <path>")),
        };
        if let Some(i) = other {
            let t = &mut self.threads[i];
            for path in files {
                if !t.draft_attach.contains(&path) {
                    t.draft_attach.push(path);
                }
            }
        } else {
            self.attach_files(files);
        }
    }

    fn paste_text(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        if !self.drop_files(&s) {
            self.input.insert_str(self.cursor, &s);
            self.cursor += s.len();
        }
    }

    /// Files dropped on kiln (the terminal pastes their paths). True when the paste
    /// was all existing paths: files attach, a document also opens in the reader, a
    /// folder goes in as its path. Anything else is ordinary pasted text.
    fn drop_files(&mut self, s: &str) -> bool {
        let Some(paths) = dropped_paths(s) else { return false };
        let (dirs, files): (Vec<String>, Vec<String>) = paths.into_iter().partition(|p| Path::new(p).is_dir());
        for d in dirs {
            let q = if d.contains(' ') { format!("\"{d}\" ") } else { format!("{d} ") };
            self.input.insert_str(self.cursor, &q);
            self.cursor += q.len();
        }
        if !files.is_empty() {
            self.attach_files(files);
        }
        true
    }

    /// Attach files to the next message. The first document among them opens in the
    /// Docs reader too, so you can look at what you are asking about.
    pub fn open_image_popup(&mut self, path: &str) {
        let p = Path::new(path);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.focused().map(|t| t.meta.cwd.join(p)).unwrap_or_else(|| self.cwd.join(p))
        };
        let name = full.file_name().and_then(|n| n.to_str()).unwrap_or(path).to_string();
        let under = match self.pal.wall {
            ratatui::style::Color::Rgb(r, g, b) => [r, g, b],
            _ => [23, 24, 27],
        };
        let res = crate::explorer::load_picture(&full, under);
        self.image_popup = Some(ImagePopup {
            name,
            area: None,
            res,
        });
    }

    pub fn attach_files(&mut self, files: Vec<String>) {
        if self.focused().is_some_and(|t| t.meta.research) {
            return self.say("Research uses public sources; paste a public URL instead");
        }
        let files: Vec<String> = files.into_iter().filter(|f| !self.attach.contains(f)).collect();
        if files.is_empty() {
            return;
        }
        let doc = files.iter().find(|f| !is_image(f) && crate::doc::kind_of(Path::new(f)).is_some()).cloned();
        let n = files.len();
        self.attach.extend(files);
        let what = if n == 1 { "1 file".to_string() } else { format!("{n} files") };
        match doc {
            Some(d) => {
                let name = d.rsplit('/').next().unwrap_or(&d).to_string();
                self.open_doc(PathBuf::from(d), None);
                self.say(format!("{what} attached; {name} is open beside the chat · × or backspace removes"));
            }
            None => self.say(format!("{what} attached; × or backspace removes")),
        }
    }

    /// Scrollbar: top of the track is the oldest line, bottom the newest.
    fn bar_to(&mut self, room: usize, y: u16, h: u16, max: usize, row: u16) {
        let f = (row.saturating_sub(y) as f32 / h.saturating_sub(1).max(1) as f32).clamp(0.0, 1.0);
        if let Some(t) = self.threads.get_mut(room) {
            t.scroll = ((1.0 - f) * max as f32).round() as usize;
        }
    }

    fn scroll(&mut self, d: isize) {
        self.clear_selection();
        let ptr = self.pointer;
        match &mut self.view {
            View::Diff { scroll, .. } | View::Usage { scroll, .. } | View::Todo { scroll, .. } | View::Worktrees { scroll, .. } => *scroll = (*scroll as isize - d).max(0) as usize,
            View::GitGraph(st) => {
                let in_rect = |r: Option<Rect>| r.is_some_and(|r| ptr.is_some_and(|p| r.contains(p.into())));
                if in_rect(st.diff_area) {
                    st.diff_scroll = (st.diff_scroll as isize - d).max(0) as usize;
                } else if in_rect(st.files_area) {
                    st.file_scroll = (st.file_scroll as isize - d).max(0) as usize;
                } else {
                    st.list_scroll = (st.list_scroll as isize - d).max(0) as usize;
                }
            }
            View::Files => self.explorer.top = self.explorer.top.saturating_add_signed(-d),
            View::File => {
                if let Some(sf) = &mut self.side_file {
                    if let Some(edit) = &mut sf.edit {
                        edit.scroll = edit.scroll.saturating_add_signed(-d);
                    } else {
                        sf.scroll = sf.scroll.saturating_add_signed(-d);
                    }
                }
            }
            View::Docs { scroll, .. } => match &mut self.docs.open {
                Some(o) => o.scroll = (o.scroll as isize - d).max(0) as usize,
                None => *scroll = (*scroll as isize - d).max(0) as usize,
            },
            View::Chat => {
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.scroll = (t.scroll as isize + d).max(0) as usize;
                }
            }
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        if self.update_stage.is_some() {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') => self.close_update(),
                KeyCode::Enter | KeyCode::Char('r') => {
                    if self.update_preview {
                        self.start_update(true);
                    } else if matches!(self.update_stage, Some(crate::update::Stage::Done { already_latest: false, .. })) {
                        self.update_restart = true;
                        self.quit = true;
                    } else if self.update_stage.as_ref().is_some_and(|s| s.is_finished()) {
                        self.close_update();
                    }
                }
                _ => {}
            }
            return;
        }
        if self.secret_for.is_some() {
            return self.secret_key(k);
        }
        if self.image_popup.is_some() {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter | KeyCode::Char(' ') => {
                    self.image_popup = None;
                }
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.quit = true;
                }
                _ => {}
            }
            return;
        }
        if let Some(play) = self.video.as_mut() {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.video = None;
                    self.video_area = None;
                }
                KeyCode::Char(' ') => play.toggle_pause(),
                KeyCode::Char('r') => play.seek_to(0.0),
                KeyCode::Char('l') => play.toggle_loop(),
                KeyCode::Left => play.seek_by(-5.0),
                KeyCode::Right => play.seek_by(5.0),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.quit = true;
                }
                _ => {}
            }
            return;
        }
        if self.copy_key(k) {
            return;
        }
        if self.room_menu.is_some() {
            return self.room_menu_key(k);
        }
        if self.file_menu.is_some() {
            return self.file_menu_key(k);
        }
        if self.branch_menu.is_some() {
            return self.branch_menu_key(k);
        }
        if self.branches_dropdown.is_some() {
            return self.branches_dropdown_key(k);
        }
        if self.menu.as_ref().is_some_and(|m| matches!(m.kind, MenuKind::Folders(_))) {
            return self.menu_key(k);
        }
        if self.app_key(k) {
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if self.welcome && k.code == KeyCode::Char('/') && !ctrl && !alt {
            self.welcome = false;
            self.plain_key(k);
            return;
        }
        if self.welcome {
            match k.code {
                KeyCode::Char('c') if ctrl => self.quit = true,
                KeyCode::Esc => self.click(Hit::ConnectBack, 0, 0),
                KeyCode::Up | KeyCode::BackTab => {
                    if self.connection.is_some() { self.connection_action = (self.connection_action + 3) % 4; }
                    else { self.connection_cursor = (self.connection_cursor + self.installed.len().saturating_sub(1)) % self.installed.len().max(1); }
                }
                KeyCode::Down | KeyCode::Tab => {
                    if self.connection.is_some() { self.connection_action = (self.connection_action + 1) % 4; }
                    else { self.connection_cursor = (self.connection_cursor + 1) % self.installed.len().max(1); }
                }
                // Typing on the list starts the highlighted agent with that letter.
                KeyCode::Char(_) if !ctrl && !alt && self.connection.is_none() => {
                    self.click(Hit::ConnectCard(self.connection_cursor), 0, 0);
                    if !self.welcome { self.plain_key(k); }
                }
                KeyCode::Enter => {
                    let hit = if self.connection.is_none() { Hit::Connect(self.connection_cursor) }
                        else { match self.connection_action { 0 => Hit::ConnectStart, 1 => Hit::ConnectLogin, 2 => Hit::ConnectRefresh, _ => Hit::ConnectDocs } };
                    self.click(hit, 0, 0);
                }
                _ => {}
            }
            return;
        }

        if !(ctrl && k.code == KeyCode::Char('c')) {
            self.quit_armed = None;
        }

        if self.menu.is_none() && ctrl && matches!(k.code, KeyCode::Tab | KeyCode::BackTab)
            && !self.threads.is_empty()
        {
            let mut tabs = WorkspaceTab::ALL.to_vec();
            if self.side_file.is_some() {
                tabs.push(WorkspaceTab::File);
            }
            let current = self.workspace_tab().and_then(|tab| tabs.iter().position(|&t| t == tab));
            let back = k.code == KeyCode::BackTab || k.modifiers.contains(KeyModifiers::SHIFT);
            let next = current.map_or(0, |i| (i + if back { tabs.len() - 1 } else { 1 }) % tabs.len());
            self.select_workspace_tab(tabs[next]);
            return;
        }
        if self.workspace_view_open() {
            if self.menu.is_some() {
                self.menu_key(k);
            } else if !(self.files_key(k) || self.diff_key(k) || self.graph_key(k) || self.side_file_key(k)) && ctrl {
                match k.code {
                    KeyCode::Char('k') => self.open_menu(MenuKind::Palette),
                    KeyCode::Char('f') => self.open_search(None),
                    KeyCode::Char('d') if matches!(self.view, View::Diff { .. }) => self.select_workspace_tab(WorkspaceTab::Chat),
                    KeyCode::Char('d') => self.open_diff(),
                    KeyCode::Char('4' | '\\') => {
                        self.select_workspace_tab(WorkspaceTab::Chat);
                        self.open_dock();
                    }
                    KeyCode::Char('c') => self.select_workspace_tab(WorkspaceTab::Chat),
                    _ => {}
                }
            }
            return;
        }

        // Approval capture: plain keys answer the signal.
        let pending = self.focused().is_some_and(|t| t.needs_you());
        if !(pending && !self.deferred) {
            if self.menu.is_some() {
                self.menu_key(k);
                return;
            }
            if self.dock_key(k) {
                return;
            }
            if self.launcher && self.launcher_key(k) {
                return;
            }
            if self.todo_box_key(k) {
                return;
            }
            if self.todo_key(k) {
                return;
            }
            if self.docs_key(k) {
                return;
            }
            if self.side_file_key(k) {
                return;
            }
            if self.worktrees_key(k) {
                return;
            }
            let before = self.input.clone();
            if !self.slash_key(k) {
                self.plain_key(k);
            }
            if self.input != before {
                self.slash.sel = 0;
                self.slash.top = 0;
                if !self.input.starts_with('/') {
                    self.slash_off = false;
                } else if !before.starts_with('/') {
                    self.refresh_prompts();
                }
            }
            return;
        }
        if pending && !self.deferred && !ctrl && !alt {
            match k.code {
                KeyCode::Char(c) => {
                    self.answer(c);
                    return;
                }
                KeyCode::Esc => {
                    self.deferred = true;
                    return;
                }
                KeyCode::Tab | KeyCode::BackTab => {}
                _ => return,
            }
        }
        self.plain_key(k);
    }

    fn plain_key(&mut self, k: KeyEvent) {
        if k.code == KeyCode::Esc && self.replying.take().is_some() {
            return self.say("Card left open");
        }
        if k.code == KeyCode::Esc && self.video.take().is_some() {
            return self.say("stopped");
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Char('k') if ctrl => self.open_menu(MenuKind::Palette),
            KeyCode::Char('p') if ctrl => self.open_menu(MenuKind::Model),
            KeyCode::Char('f') if ctrl => self.open_search(None),
            KeyCode::Char('v' | 'V') if ctrl || k.modifiers.contains(KeyModifiers::SUPER) => self.request_attachment(true),
            KeyCode::Char('c') if ctrl => self.ctrl_c(),
            KeyCode::Char('d') if ctrl => match self.view {
                View::Diff { .. } => self.select_workspace_tab(WorkspaceTab::Chat),
                _ => self.open_diff(),
            },
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab
                if matches!(self.view, View::Usage { .. }) && self.input.is_empty() =>
            {
                if let View::Usage { range, all, scroll, .. } = &mut self.view {
                    match k.code {
                        KeyCode::Left => *range = range.saturating_sub(1),
                        KeyCode::Right => *range = (*range + 1).min(3),
                        _ => *all = !*all,
                    }
                    *scroll = 0;
                }
            }
            KeyCode::Char('g') if ctrl => self.deferred = false,
            KeyCode::Char('n') if ctrl => {
                self.input = "/new ".into();
                self.cursor = self.input.len();
            }
            KeyCode::Char('a') if ctrl => self.cursor = line_start(&self.input, self.cursor),
            KeyCode::Char('e') if ctrl => self.cursor = line_end(&self.input, self.cursor),
            KeyCode::Char('u') if ctrl => {
                let s = line_start(&self.input, self.cursor);
                self.input.replace_range(s..self.cursor, "");
                self.cursor = s;
            }
            KeyCode::Char('w') if ctrl => {
                let before = &self.input[..self.cursor];
                let trimmed = before.trim_end();
                let s = trimmed.rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
                self.input.replace_range(s..self.cursor, "");
                self.cursor = s;
            }
            KeyCode::Char('j') if ctrl => self.insert('\n'),
            KeyCode::Char('t') if ctrl => {
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.open_all = !t.open_all;
                    t.open.clear();
                    let msg = if t.open_all { "every step and thought open · ctrl-t folds them" } else { "steps and thoughts folded · click one to open it" };
                    self.say(msg);
                }
            }
            KeyCode::Char('l') if ctrl => self.lane_step(),
            KeyCode::Char('y') if ctrl => self.copy_last(),
            KeyCode::Char('\\') if ctrl => self.toggle_panel(),
            KeyCode::Char('4') if ctrl => self.toggle_panel(), // some terminals send ctrl-\\ as ctrl-4
            KeyCode::Char('o') if ctrl => {
                // Hop between the room and its side panel.
                if self.launcher {
                    self.launcher_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                } else if let Some((l, Some(r))) = self.panel() {
                    self.set_focus(if self.focus == r { l } else { r });
                }
            }
            KeyCode::Enter if alt || shift => self.insert('\n'),
            KeyCode::Enter if ctrl => self.steer(),
            KeyCode::Enter => self.submit(),
            KeyCode::Char(c) if !ctrl => self.insert(c),
            KeyCode::Backspace if self.input.is_empty() && !self.attach.is_empty() => {
                self.attach.pop();
            }
            KeyCode::Backspace => {
                if let Some((i, _)) = self.input[..self.cursor].char_indices().last() {
                    self.input.replace_range(i..self.cursor, "");
                    self.cursor = i;
                }
            }
            KeyCode::Delete => {
                if let Some(c) = self.input[self.cursor..].chars().next() {
                    self.input.replace_range(self.cursor..self.cursor + c.len_utf8(), "");
                }
            }
            KeyCode::Left => {
                if let Some((i, _)) = self.input[..self.cursor].char_indices().last() {
                    self.cursor = i;
                }
            }
            KeyCode::Right => {
                if let Some(c) = self.input[self.cursor..].chars().next() {
                    self.cursor += c.len_utf8();
                }
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Tab => self.focus_step(1),
            KeyCode::BackTab => self.focus_step(-1),
            KeyCode::Up if self.input.is_empty() || self.hist.is_some() => self.recall(1),
            KeyCode::Down if self.hist.is_some() => self.recall(-1),
            KeyCode::Up => self.scroll(3),
            KeyCode::Down => self.scroll(-3),
            KeyCode::PageUp => self.scroll(self.body_h.saturating_sub(2) as isize),
            KeyCode::PageDown => self.scroll(-(self.body_h.saturating_sub(2) as isize)),
            KeyCode::Esc => {
                if self.sel_anchor.is_some() && matches!(self.view, View::Chat) {
                    self.clear_selection();
                    return;
                }
                let at_bottom = self.threads.get(self.focus).is_some_and(|t| t.scroll == 0);
                if !matches!(self.view, View::Chat) {
                    self.view = View::Chat;
                } else if at_bottom && self.panel().is_some_and(|(_, r)| r == Some(self.focus)) {
                    // From the side panel, esc hands the keyboard back to the room; the panel stays.
                    if let Some((l, _)) = self.panel() {
                        self.set_focus(l);
                    }
                } else if at_bottom && self.focus != self.root_of(self.focus) {
                    let r = self.root_of(self.focus);
                    self.set_focus(r);
                } else if let Some(t) = self.threads.get_mut(self.focus) {
                    t.scroll = 0;
                }
            }
            _ => {}
        }
    }

    // ----------------------------------------------------------------- menus

    /// Agents that are installed, in tab order.
    fn ready_agents(&self) -> Vec<String> {
        self.installed.iter().filter(|(_, ok)| *ok).map(|(n, _)| n.clone()).collect()
    }

    fn agent_hue(&self, name: &str) -> ratatui::style::Color {
        match self.parse_kind(name) {
            Some(k) => self.pal.hue(&k),
            None => self.pal.dim,
        }
    }

    fn discover_models(&mut self) {
        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
        for agent in self.ready_agents() {
            if matches!(
                self.connection_status(&agent),
                crate::connect::Status::Missing | crate::connect::Status::SignedOut
            ) {
                continue;
            }
            if !self.discovering.insert(agent.clone()) { continue; }
            let Some(kind) = self.parse_kind(&agent) else { continue };
            let cwd = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or(self.cwd.clone());
            let out = self.out.clone();
            let limit = limit.clone();
            tokio::spawn(async move {
                let _permit = limit.acquire().await;
                let (events, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let spec = Spec { kind, cwd, model: None, effort: None, bili: false, resume: None, fork: false, instructions: None, harness: None, link: Vec::new(), full: false, orchestrate: false, python: false, native: false, research: false, discover: true };
                let sender = provider::spawn(0, spec, events);
                let models = tokio::time::timeout(Duration::from_secs(15), async {
                    while let Some(Msg::Agent(_, event)) = rx.recv().await {
                        match event {
                            AgentEvent::Models(models) => return models,
                            AgentEvent::Exited(_) => break,
                            _ => {}
                        }
                    }
                    Vec::new()
                }).await.unwrap_or_default();
                drop(sender);
                let _ = out.send(Msg::Catalog(agent, models));
            });
        }
    }

    fn scroll_sidebar(&mut self, d: isize) {
        self.clear_selection();
        let first = self.side_scroll.unwrap_or(self.side_first).min(self.side_max);
        self.side_scroll = Some(first.saturating_add_signed(d).min(self.side_max));
        self.dirty = true;
    }

    fn open_folders(&mut self, page: Folders) {
        self.open_folders_at(page, None);
    }

    fn open_folders_at(&mut self, page: Folders, anchor: Option<Rect>) {
        self.welcome = false;
        self.view = View::Chat;
        self.open_menu(MenuKind::Folders(page));
        if let Some(m) = self.menu.as_mut() {
            m.anchor = anchor;
        }
    }

    fn folder_data(&self, page: Folders, query: &str) -> MenuData {
        let open = |label: &str, detail: &str, page| Item::new(label, detail, Act::Folders(page));
        let folder = |id| self.folders.iter().find(|f| f.id == id);
        let detail = |f: &Folder| f.cwd.as_ref().map_or_else(|| "Chat folder".into(), |p| p.display().to_string());
        let new = || open("+ New folder…", "Create a chat folder or link a project directory", Folders::New);
        let mut items = Vec::new();
        let mut filter = true;
        let placeholder = match page {
            Folders::List => {
                items.push(new());
                if let Some(t) = self.threads.get(self.root_of(self.focus)) {
                    items.push(open("Move this chat…", "Choose a folder for the current chat", Folders::Move(t.meta.id)));
                }
                items.extend(self.folders.iter().map(|f| Item::new(&f.name, detail(f), Act::Folders(Folders::Open(f.id)))));
                "Find a folder…".into()
            }
            Folders::New => {
                items.push(open("Chat folder", "Group chats without linking a directory", Folders::Name(None)));
                items.push(open("Project folder", "Open new and existing chats for a directory", Folders::Path(None)));
                "Choose a folder type…".into()
            }
            Folders::Open(id) => {
                if let Some(f) = folder(id) {
                    items.push(open("+ New chat…", &detail(f), Folders::Agents(id)));
                    items.push(open("Rename folder…", "", Folders::Name(Some(id))));
                    if f.cwd.is_some() {
                        items.push(Item::new("Add existing Kiln chats", "Find ungrouped chats from this directory", Act::FolderCollect(id)));
                        items.push(open("Change project directory…", "Only new chats use the new directory", Folders::Path(Some(id))));
                    }
                    items.push(Item::new(if f.collapsed { "Expand in sidebar" } else { "Collapse in sidebar" }, "", Act::FolderToggle(id)));
                    items.push(open("Remove folder…", "Keep all chats", Folders::Remove(id)));
                    let mut rooms: Vec<_> = self.top().into_iter().filter(|&i| self.threads[i].meta.folder == Some(id)).collect();
                    rooms.sort_by_key(|&i| std::cmp::Reverse((self.threads[i].updated, self.threads[i].since)));
                    items.extend(rooms.into_iter().map(|i| {
                        let t = &self.threads[i];
                        Item::new(&t.meta.title, t.meta.kind.name(), Act::Focus(i)).dot(self.pal.hue(&t.meta.kind))
                    }));
                    format!("{} · find a chat or action…", f.name)
                } else {
                    "Folder not found".into()
                }
            }
            Folders::Agents(id) => {
                items.extend(self.ready_agents().into_iter().map(|a| {
                    Item::new(&a, "", Act::FolderStart(id, a.clone())).dot(self.agent_hue(&a))
                }));
                match (folder(id), items.is_empty()) {
                    (_, true) => "No agents installed".into(),
                    (Some(f), false) => format!("Choose an agent for {}…", f.name),
                    (None, false) => "Folder not found".into(),
                }
            }
            Folders::Move(room) => {
                let current = self.idx(room).and_then(|i| self.threads[i].meta.folder);
                if current.is_some() {
                    items.push(Item::new("No folder", "Take this chat out of its folder", Act::FolderMove(room, None)));
                }
                items.extend(self.folders.iter().map(|f| {
                    Item::new(&f.name, detail(f), Act::FolderMove(room, Some(f.id)))
                        .hint(if current == Some(f.id) { "current" } else { "" })
                }));
                if items.is_empty() {
                    items.push(new());
                }
                "Move chat · its working directory stays the same".into()
            }
            Folders::Name(id) => {
                filter = false;
                items.push(Item::new(if id.is_some() { "Save name" } else { "Create chat folder" }, "", Act::FolderName(id, query.into())));
                match id.and_then(folder) {
                    Some(f) => format!("New name for {}…", f.name),
                    None => "Type a folder name…".into(),
                }
            }
            Folders::Path(id) => {
                filter = false;
                items.push(Item::new(if id.is_some() { "Save directory" } else { "Create project folder" }, "", Act::FolderPath(id, query.into())));
                if id.is_none() {
                    let cwd = self.focused().map(|t| &t.meta.cwd).unwrap_or(&self.cwd).display().to_string();
                    items.push(Item::new("Use current directory", &cwd, Act::FolderPath(None, cwd.clone())));
                }
                "Paste or type a project directory (e.g. ~/projects/app)…".into()
            }
            Folders::Remove(id) => {
                items.push(Item::new("Remove folder only", "Chats become ungrouped; no files or messages are deleted", Act::FolderRemove(id)));
                folder(id).map_or_else(|| "Remove folder?".into(), |f| format!("Remove {}?", f.name))
            }
        };
        if filter {
            items = menu::filter(items, query);
        }
        MenuData {
            items,
            placeholder,
            keys: vec![("↵".into(), "select".into()), ("↑↓".into(), "move".into()), ("esc".into(), "close".into())],
            ..Default::default()
        }
    }

    fn folder_input_error(&mut self, page: Folders, query: &str, error: impl Into<String>) {
        self.open_folders(page);
        if let Some(m) = self.menu.as_mut() {
            m.query = query.to_string();
        }
        self.say(error);
    }

    fn save_folder_name(&mut self, id: Option<i64>, name: &str) {
        let name = name.trim();
        let res = if name.is_empty() || name.chars().any(char::is_control) {
            Err("enter a folder name".into())
        } else if self.folders.iter().any(|f| Some(f.id) != id && f.name.eq_ignore_ascii_case(name)) {
            Err("a folder with that name already exists".into())
        } else if let Some(id) = id {
            self.update_folder(id, |f| f.name = name.to_string())
        } else {
            self.add_folder(name.to_string(), None).map(|_| ())
        };
        match res {
            Ok(()) => self.say(format!("Folder: {name}")),
            Err(e) => self.folder_input_error(Folders::Name(id), name, e),
        }
    }

    fn save_folder_path(&mut self, id: Option<i64>, input: &str) {
        let resolve = || {
            let input = input.trim();
            if input.is_empty() {
                return None;
            }
            let path = if let Some(rel) = input.strip_prefix("~/") {
                dirs::home_dir()?.join(rel)
            } else if input == "~" {
                dirs::home_dir()?
            } else {
                self.cwd.join(input)
            };
            let p = path.canonicalize().ok().filter(|p| p.is_dir()).or_else(|| {
                let paths = dropped_paths(input)?;
                (paths.len() == 1).then(|| self.cwd.join(&paths[0]).canonicalize().ok()).flatten().filter(|p| p.is_dir())
            })?;
            p.to_str()?;
            Some(p)
        };
        let Some(cwd) = resolve() else {
            return self.folder_input_error(Folders::Path(id), input, "choose an existing directory");
        };
        let result = if let Some(id) = id {
            self.update_folder(id, |f| f.cwd = Some(cwd))
                .map(|()| self.say("Project directory saved · existing chats unchanged"))
        } else {
            let base = provider::one_line(cwd.file_name().and_then(|n| n.to_str()).unwrap_or("Project"), 60);
            let mut name = base.clone();
            let mut suffix = 2;
            while self.folders.iter().any(|f| f.name.eq_ignore_ascii_case(&name)) {
                name = format!("{base} ({suffix})");
                suffix += 1;
            }
            self.add_folder(name, Some(cwd)).map(|id| self.collect_project_chats(id))
        };
        if let Err(e) = result {
            self.folder_input_error(Folders::Path(id), input, e);
        }
    }

    fn add_folder(&mut self, name: String, cwd: Option<PathBuf>) -> Result<i64, String> {
        let id = match &self.store {
            Some(s) => s.add_folder(&name, cwd.as_deref()).map_err(|e| format!("couldn't create folder: {e}"))?,
            None => self.folders.last().map_or(1, |f| f.id + 1),
        };
        self.folders.push(Folder { id, name, cwd, collapsed: false });
        self.open_folders(Folders::Open(id));
        Ok(id)
    }

    fn collect_project_chats(&mut self, folder: i64) {
        let Some(dir) = self.folders.iter().find(|f| f.id == folder).and_then(|f| f.cwd.as_deref()) else { return };
        let ids = match &mut self.store {
            Some(s) => match s.collect_project_chats(folder) {
                Ok(ids) => ids,
                Err(e) => return self.say(format!("couldn't add existing chats: {e}")),
            },
            None => self.threads.iter().filter(|t| {
                t.meta.parent.is_none() && t.meta.folder.is_none() && crate::store::project_contains(dir, &t.meta.cwd)
            }).map(|t| t.meta.id).collect(),
        };
        for &id in &ids {
            if self.idx(id).is_none() {
                self.load_room_into_memory(id);
            }
            if let Some(i) = self.idx(id) {
                self.threads[i].meta.folder = Some(folder);
            }
        }
        self.side_scroll = None;
        self.open_folders(Folders::Open(folder));
        self.say(match ids.len() {
            0 => "No ungrouped Kiln chats for this directory".into(),
            1 => "Added 1 existing chat".into(),
            n => format!("Added {n} existing chats"),
        });
    }

    fn update_folder(&mut self, id: i64, update: impl FnOnce(&mut Folder)) -> Result<(), String> {
        let f = self.folders.iter_mut().find(|f| f.id == id).ok_or("folder no longer exists")?;
        let mut next = f.clone();
        update(&mut next);
        if let Some(s) = &self.store {
            s.update_folder(&next).map_err(|e| format!("couldn't update folder: {e}"))?;
        }
        *f = next;
        Ok(())
    }

    fn toggle_folder(&mut self, id: i64) {
        if let Err(e) = self.update_folder(id, |f| f.collapsed = !f.collapsed) {
            self.say(e);
        }
    }

    fn remove_folder(&mut self, id: i64) {
        if let Some(s) = &mut self.store {
            if let Err(e) = s.remove_folder(id) {
                return self.say(format!("couldn't remove folder: {e}"));
            }
        }
        self.folders.retain(|f| f.id != id);
        for t in &mut self.threads {
            if t.meta.folder == Some(id) {
                t.meta.folder = None;
            }
        }
        self.say("Folder removed · chats kept");
    }

    fn move_room_to_folder(&mut self, id: ThreadId, folder: Option<i64>) {
        let Some(i) = self.idx(id).filter(|&i| self.threads[i].meta.parent.is_none()) else {
            return self.say("chat no longer exists");
        };
        if let Some(folder) = folder {
            let Some(f) = self.folders.iter().find(|f| f.id == folder) else {
                return self.say("folder no longer exists");
            };
            if let Some(dir) = &f.cwd {
                let cwd = &self.threads[i].meta.cwd;
                let same_project = cwd.canonicalize().ok().is_some_and(|cwd| cwd.starts_with(dir))
                    || crate::todo::project_of(cwd) == crate::todo::project_of(dir);
                if !same_project {
                    return self.say("This chat works in another directory. Use a chat folder, or start a new chat in this project.");
                }
            }
        }
        if let Some(s) = &self.store {
            if let Err(e) = s.set_room_folder(id, folder) {
                return self.say(format!("couldn't move chat: {e}"));
            }
        }
        self.threads[i].meta.folder = folder;
        self.side_scroll = None;
        self.say(if folder.is_some() { "Chat moved · working directory unchanged" } else { "Chat moved out of folder" });
    }

    fn start_folder_room(&mut self, id: i64, agent: &str) {
        let Some(f) = self.folders.iter().find(|f| f.id == id) else {
            return self.say("folder no longer exists");
        };
        let cwd = f.cwd.clone();
        if let Some(path) = cwd.as_ref().filter(|p| !p.is_dir()) {
            return self.say(format!("Project directory not found: {} · use … to change it", path.display()));
        }
        let Some(kind) = self.parse_kind(agent) else {
            return self.say(format!("no agent called {agent}"));
        };
        if f.collapsed {
            self.toggle_folder(id);
        }
        self.welcome = false;
        self.new_thread_with(kind, None, None, false, false, cwd, Some(id));
        self.open_model_menu_for(agent);
    }

    fn open_menu(&mut self, kind: MenuKind) {
        let mut m = Menu::new(kind);
        if kind == MenuKind::Model {
            self.discover_models();
            m.tab = 0;
            m.effort = self.focused().and_then(|t| t.meta.effort.clone());
        } else if kind == MenuKind::Search {
            self.welcome = false;
        }
        self.menu = Some(m);
        if kind == MenuKind::Search {
            self.ensure_search_fresh("");
        }
        self.fix_effort();
    }

    fn open_model_menu_for(&mut self, agent: &str) {
        self.open_menu(MenuKind::Model);
        let tab = self.ready_agents().iter().position(|a| a == agent).map(|pos| pos + 1);
        let effort = self.focused().and_then(|t| t.meta.effort.clone());
        if let (Some(m), Some(tab)) = (self.menu.as_mut(), tab) {
            m.tab = tab;
            m.sel = 0;
            m.top = 0;
            m.effort = effort;
        }
        self.fix_effort();
    }

    pub fn open_search(&mut self, query: Option<&str>) {
        self.open_menu(MenuKind::Search);
        let q = query.map(str::trim).filter(|q| !q.is_empty());
        if let Some(q) = q {
            if let Some(m) = self.menu.as_mut() {
                m.query = q.to_string();
            }
            self.ensure_search_fresh(q);
        }
    }

    /// The model item under the cursor in the picker: (agent, model).
    fn picked(&self) -> Option<(String, ModelInfo)> {
        let m = self.menu.as_ref()?;
        if m.kind != MenuKind::Model {
            return None;
        }
        let data = self.menu_data(m);
        match &data.items.get(m.sel)?.act {
            Act::Model(a, id) => {
                let info = self.catalog.get(a).and_then(|l| l.iter().find(|x| x.id == *id)).cloned()
                    .unwrap_or_else(|| ModelInfo::bare(id));
                Some((a.clone(), info))
            }
            _ => None,
        }
    }

    /// Keep the chosen reasoning level valid for the selected model.
    fn fix_effort(&mut self) {
        if !self.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Model) {
            return;
        }
        let Some((agent, info)) = self.picked() else { return };
        let cur = self.focused().filter(|t| t.meta.kind.name() == agent).and_then(|t| t.meta.effort.clone());
        let levels = self.picker_efforts(&agent, &info.id);
        let Some(m) = self.menu.as_mut() else { return };
        if levels.is_empty() {
            m.effort = None;
        } else if !m.effort.as_ref().is_some_and(|e| levels.iter().any(|x| x == e)) {
            m.effort = cur.filter(|e| levels.iter().any(|x| x == e))
                .or(info.default_effort.clone())
                .or_else(|| levels.iter().find(|e| *e == "medium").cloned())
                .or_else(|| levels.first().cloned());
        }
    }

    /// Everything a menu shows, built fresh (a few dozen rows at most).
    pub fn menu_data(&self, m: &Menu) -> MenuData {
        match m.kind {
            MenuKind::Slash => self.slash_data(),
            MenuKind::Model => self.model_data(m),
            MenuKind::Palette => self.palette_data(m),
            MenuKind::Import => self.import_data(m),
            MenuKind::Archived => self.archived_data(m),
            MenuKind::Search => self.search_data(m),
            MenuKind::Video => self.video_data(m),
            MenuKind::Folders(page) => self.folder_data(page, &m.query),
        }
    }

    fn model_data(&self, m: &Menu) -> MenuData {
        let agents = self.ready_agents();
        let mut tabs = vec![("All".to_string(), self.pal.beacon)];
        tabs.extend(agents.iter().map(|a| (a.clone(), self.agent_hue(a))));
        let focus = self.focused();
        let cur_agent = focus.map(|t| t.meta.kind.name().to_string());
        let cur_model = focus.and_then(|t| t.meta.model.clone());
        let row = |agent: &str, x: &ModelInfo, show_agent: bool| {
            let star = self.stars.contains(&format!("{agent}/{}", x.id));
            let label = if x.label.is_empty() { x.id.clone() } else { x.label.clone() };
            let mut it = Item::new(label, x.desc.clone(), Act::Model(agent.to_string(), x.id.clone()));
            if cur_agent.as_deref() == Some(agent) && cur_model.as_deref() == Some(x.id.as_str()) {
                it.hint = "current".into();
            } else if show_agent {
                it.hint = agent.to_string();
            }
            if show_agent {
                it = it.dot(self.agent_hue(agent));
            }
            it.star = star;
            it
        };
        let (items, agent) = if m.tab == 0 {
            let items = agents.iter().flat_map(|agent| {
                match self.catalog.get(agent).filter(|models| !models.is_empty()) {
                    Some(models) => models.iter().map(|model| row(agent, model, true)).collect(),
                    None => vec![Item::new(format!("{agent} · provider default"),
                        if self.discovering.contains(agent) { "loading models…" } else { "provider has not supplied a model list" },
                        Act::Model(agent.clone(), String::new())).dot(self.agent_hue(agent))],
                }
            }).collect();
            (items, None)
        } else {
            let agent = agents.get(m.tab - 1).cloned().unwrap_or_default();
            let mut items: Vec<Item> = self.catalog.get(&agent).into_iter().flatten().map(|x| row(&agent, x, false)).collect();
            if items.is_empty() {
                items.push(Item::new("default model", "provider default · loading available models", Act::Model(agent.clone(), String::new())));
            }
            (items, Some(agent))
        };
        let mut items = menu::filter(items, &m.query);
        if items.is_empty() && !m.query.trim().is_empty() {
            if let Some(agent) = &agent {
                items.push(Item::new(format!("Use model ID {}", m.query.trim()), "provider validates this ID",
                    Act::Model(agent.clone(), m.query.trim().into())));
            }
        }
        let sel_agent = match items.get(m.sel).map(|i| &i.act) {
            Some(Act::Model(a, _)) => Some(a.clone()),
            _ => agent.clone(),
        };
        let efforts = match items.get(m.sel).map(|i| &i.act) {
            Some(Act::Model(a, id)) => self.picker_efforts(a, id),
            _ => Vec::new(),
        };
        let mut info = Vec::new();
        if let Some(a) = &sel_agent {
            let q = self.threads.iter().filter(|t| t.meta.kind.name() == a).find_map(|t| t.quota.clone());
            if let Some(q) = q {
                info.push(("Account".to_string(), q));
            }
            if let Some((used, size)) = focus.filter(|t| t.meta.kind.name() == a).and_then(|t| t.ctx) {
                info.push(("Context".to_string(), format!("{}% of {}k", used * 100 / size.max(1), size / 1000)));
            }
        }
        let same = sel_agent.is_some() && sel_agent == cur_agent;
        let enter = match &sel_agent {
            Some(a) if !same || focus.is_none() => format!("switch to {a}"),
            _ => "use".to_string(),
        };
        let mut keys = vec![("↵".to_string(), enter), ("⇥".to_string(), "agent".to_string())];
        if !efforts.is_empty() {
            keys.push(("←→".into(), "reasoning".into()));
        }
        keys.push(("^s".into(), "star".into()));
        keys.push(("esc".into(), "close".into()));
        let placeholder = match &agent {
            Some(a) => format!("Search {a} models…"),
            None => "Search all providers and models…".into(),
        };
        MenuData { items, tabs, placeholder, info, efforts, keys }
    }

    fn palette_data(&self, m: &Menu) -> MenuData {
        let mut items = Vec::new();
        for (i, t) in self.threads.iter().enumerate() {
            let state = if t.needs_you() { "needs you" } else if t.busy { "working" } else if t.failed { "failed" } else { "" };
            let detail = format!("{}{}{}", t.meta.kind.name(), if state.is_empty() { "" } else { " · " }, state);
            let mut it = Item::new(t.meta.title.clone(), detail, Act::Focus(i)).dot(self.pal.hue(&t.meta.kind));
            if i == self.focus {
                it.hint = "here".into();
            }
            items.push(it);
        }
        for a in self.ready_agents() {
            let c = self.agent_hue(&a);
            items.push(Item::new(format!("New {a} room"), "", Act::Run(format!("new {a}"))).dot(c).hint(if items.is_empty() { "↵" } else { "" }));
        }
        if let Some(t) = self.focused().filter(|t| !t.meta.bili && t.meta.lane.is_none()) {
            if self.comparisons.contains_key(&t.meta.id) {
                items.push(Item::new("Stop comparison", "stop this run", Act::Run("stop".into())));
            }
        }
        let acts: [(&str, &str, &str, Act); 28] = [
            ("Chat folders…", "organize chats or open a chat in a project", "/folder", Act::Folders(Folders::List)),
            ("Change model…", "pick a model and reasoning level", "^p", Act::OpenModels),
            ("Reasoning effort…", "set or clear this room's reasoning level", "/effort", Act::Complete("/effort ".into())),
            ("Search transcripts…", "search messages across active and archived rooms", "^f", Act::Run("search".into())),
            ("Durable memory", "view project and user memory entries", "/memory", Act::Run("memory list".into())),
            ("Octopus mode", "kiln's kernel: triggers that fire, workers with a ceiling, goals that verify", "/octopus", Act::Run("octopus".into())),
            ("Evolved skills", "list skills available in this project", "/skills", Act::Run("skills list".into())),
            ("New room in its own worktree", "", "", Act::Complete("/new wt ".into())),
            ("Worktrees…", "inspect, merge, or prune room worktrees", "/wt", Act::Run("worktrees".into())),
            ("Git Graph…", "visual commit graph, branches, and commit diffs", "/graph", Act::Run("graph".into())),
            ("Open beside…", "side chat, fork, changes, another room", "^\\", Act::Run("open".into())),
            ("Todo & reminders", "your list; agents can add to it too", "/todo", Act::Run("todo".into())),
            ("Review changes", "diff of this room's work", "^d", Act::Run("diff".into())),
            ("Spend", "cost by project, agent and model", "", Act::Run("cost".into())),
            ("Copy last reply", "", "^y", Act::Run("copy".into())),
            ("Import a session…", "resume a claude or codex session from this project", "", Act::Run("import".into())),
            ("Export room", "save as Markdown", "", Act::Run("export".into())),
            ("Commit…", "", "", Act::Complete("/commit ".into())),
            ("Push", "", "", Act::Run("push".into())),
            ("Open pull request", "", "", Act::Run("pr".into())),
            ("Hand off to another agent…", "", "", Act::Complete("/handoff ".into())),
            ("Stop the turn", "", "^c", Act::Run("stop".into())),
            ("Rename room…", "", "", Act::Complete("/rename ".into())),
            ("Close room", "", "", Act::Run("close".into())),
            ("Day theme", "", "", Act::Run("day".into())),
            ("Night theme", "", "", Act::Run("night".into())),
            ("Landscape\u{2026}", "pick a sky, each with its colour", "/scene", Act::Complete("/scene ".into())),
            ("Quit", "", "^c ^c", Act::Run("quit".into())),
        ];
        for (l, d, h, a) in acts {
            items.push(Item::new(l, d, a).hint(h));
        }
        let items = menu::filter(items, &m.query);
        MenuData {
            items,
            placeholder: "Jump to a room, start one, or run a command…".into(),
            keys: vec![("↵".into(), "go".into()), ("↑↓".into(), "move".into()), ("esc".into(), "close".into())],
            ..Default::default()
        }
    }

    /// Skies for `/scene`, each with its colour, plus the ways to cycle or hide it.
    fn scene_choices(&self) -> Vec<Item> {
        let mut v: Vec<Item> = crate::scene::names()
            .enumerate()
            .map(|(i, name)| {
                Item::new(name, crate::scene::desc(name), Act::Run(format!("scene {name}")))
                    .dot(crate::scene::preview_color(i as u8))
            })
            .collect();
        let (weather_desc, weather_dot) = match self.weather.as_ref().filter(|_| self.weather_sync()) {
            Some(w) => {
                let status = if unix_now().saturating_sub(w.fetched_at) > WEATHER_REFRESH.as_secs() * 2 { "last known" } else { "live" };
                (format!("{status} · {}", w.summary()), crate::scene::weather_preview_color(w.to_scene_weather(unix_now())))
            }
            None => (
                self.weather_loc.as_ref().map(|p| format!("sync the sky to {p}")).unwrap_or_else(|| "sync the sky to local weather".into()),
                ratatui::style::Color::Rgb(106, 170, 224),
            ),
        };
        v.push(Item::new("weather", weather_desc, Act::Run("scene weather".into())).dot(weather_dot));
        v.push(Item::new("next", "cycle to the next landscape", Act::Run("scene next".into())));
        v.push(Item::new("mix", "one landscape per room · live local sky", Act::Run("scene mix".into())));
        v.push(Item::new("on", "show the backdrop landscape", Act::Run("scene on".into())));
        v.push(Item::new("off", "hide the backdrop landscape", Act::Run("scene off".into())));
        v
    }

    /// Popup items for what's typed after `/`.
    fn slash_data(&self) -> MenuData {
        let mut d = MenuData::default();
        let s = &self.input;
        if self.slash_off || !s.starts_with('/') || s.contains('\n') {
            return d;
        }
        let body = &s[1..];
        match body.split_once(' ') {
            None if body == "scene" => {
                d.items = self.scene_choices();
            }
            None if body == "video" => {
                let mut items = self.video_choices("");
                if items.is_empty() {
                    d.items = vec![Item::new("/video", "no videos in this repo · press enter or type a path", Act::Run("video".into())).hint("[path]")];
                } else {
                    let count = items.len();
                    let label = if count == 1 { "1 video in this folder" } else { "videos in this folder" };
                    items.insert(0, Item::new("/video", format!("browse {count} {label} or type a path"), Act::Run("video".into())).hint("[path]"));
                    d.items = items;
                }
            }
            None => {
                let mut items: Vec<Item> = menu::COMMANDS.iter().map(|(n, al, a, desc)| {
                    let act = if a.starts_with('<') { Act::Complete(format!("/{n} ")) } else { Act::Run(n.to_string()) };
                    let hint = if al.is_empty() { a.to_string() } else { format!("{a}  /{al}") };
                    Item::new(format!("/{n}"), *desc, act).hint(hint.trim().to_string())
                }).collect();
                for p in &self.prompts {
                    if is_builtin_slash(&p.name) {
                        continue;
                    }
                    let act = if p.has_placeholder() {
                        Act::Complete(format!("/{} ", p.name))
                    } else {
                        Act::Run(p.name.clone())
                    };
                    let detail = if p.description.is_empty() {
                        p.scope.label().to_string()
                    } else {
                        p.description.clone()
                    };
                    items.push(Item::new(format!("/{}", p.name), detail, act).hint(p.scope.label()));
                }
                d.items = menu::filter(items, body);
                // An exact alias goes first.
                if let Some(c) = menu::command(body) {
                    if let Some(p) = d.items.iter().position(|i| i.label == format!("/{c}")) {
                        let it = d.items.remove(p);
                        d.items.insert(0, it);
                    }
                }
            }
            Some((cmd, rest)) => {
                let cmd = menu::command(cmd).unwrap_or(cmd);
                if cmd == "video" {
                    d.items = self.video_choices(rest);
                } else {
                    let words: Vec<&str> = rest.split(' ').collect();
                    let last = *words.last().unwrap_or(&"");
                    let head = &s[..s.len() - last.len()];
                    let items: Vec<Item> = match (cmd, words.len()) {
                        ("new", _) | ("handoff", 1) => {
                            let have_kind = words[..words.len() - 1].iter().any(|w| self.parse_kind(w).is_some());
                            let mut v = Vec::new();
                            if !have_kind {
                                for a in self.ready_agents() {
                                    let c = self.agent_hue(&a);
                                    v.push(Item::new(a.clone(), "", Act::Complete(format!("{head}{a} "))).dot(c));
                                }
                            }
                            if cmd == "new" {
                                for (w, desc) in [("wt", "its own git worktree"), ("bili", "through billion-context")] {
                                    if !words.contains(&w) {
                                        v.push(Item::new(w, desc, Act::Complete(format!("{head}{w} "))));
                                    }
                                }
                            }
                            v
                        }
                        ("model", 1) => {
                            let agent = self.focused().map(|t| t.meta.kind.name().to_string()).unwrap_or_default();
                            self.catalog.get(&agent).into_iter().flatten().map(|x| {
                                let label = if x.label.is_empty() { x.id.clone() } else { x.label.clone() };
                                Item::new(x.id.clone(), if label == x.id { x.desc.clone() } else { label }, Act::Run(format!("model {}", x.id)))
                            }).collect()
                        }
                        ("bili", 1) => vec![
                            Item::new("on", "route through billion-context", Act::Run("bili on".into())),
                            Item::new("off", "talk to the provider directly", Act::Run("bili off".into())),
                        ],
                        ("evolve", 1) => vec![
                            Item::new("history", "show harness revision history", Act::Run("evolve history".into())),
                            Item::new("rollback", "restore an earlier harness revision", Act::Complete("/evolve rollback ".into())),
                        ],
                        ("memory", 1) => vec![
                            Item::new("list", "list project and user memory entries", Act::Run("memory list".into())),
                            Item::new("show", "show a memory entry", Act::Complete("/memory show ".into())),
                            Item::new("add", "save a project memory entry", Act::Complete("/memory add ".into())),
                            Item::new("rm", "remove a project memory entry", Act::Complete("/memory rm ".into())),
                        ],
                        ("skills", 1) => vec![
                            Item::new("list", "list evolved skills in this project", Act::Run("skills list".into())),
                        ],
                        ("scene", 1) => self.scene_choices(),
                        ("update", 1) => vec![
                            Item::new("now", "upgrade kiln to the latest release", Act::Run("update now".into())),
                            Item::new("check", "check GitHub releases for an update", Act::Run("update check".into())),
                            Item::new("preview", "preview the kiln forging update animation", Act::Run("update preview".into())),
                        ],
                        _ => Vec::new(),
                    };
                    d.items = menu::filter(items, last);
                }
            }
        }
        d.keys = vec![("↵".into(), "run".into()), ("⇥".into(), "complete".into()), ("esc".into(), "hide".into())];
        d
    }

    pub fn slash_visible(&self) -> bool {
        self.menu.is_none() && !self.slash_data().items.is_empty()
    }

    /// Keys for the slash popup; false when the popup isn't showing or the key isn't its.
    fn slash_key(&mut self, k: KeyEvent) -> bool {
        if !self.slash_visible() || k.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        let items = self.slash_data().items;
        let n = items.len();
        match k.code {
            KeyCode::Up => self.slash.step(-1, n),
            KeyCode::Down => self.slash.step(1, n),
            KeyCode::Esc => self.slash_off = true,
            KeyCode::Tab | KeyCode::Enter => {
                let Some(it) = items.get(self.slash.sel.min(n - 1)) else { return false };
                // Enter on what's already typed in full runs the line as typed.
                if k.code == KeyCode::Enter {
                    if let Act::Complete(c) = &it.act {
                        if c.trim_end() == self.input.trim_end() {
                            return false;
                        }
                    }
                }
                let complete = |a: &Act| match a {
                    Act::Complete(s) => s.clone(),
                    Act::Run(s) => format!("/{s}"),
                    _ => String::new(),
                };
                if k.code == KeyCode::Tab {
                    let mut c = complete(&it.act);
                    // Completing a command that takes arguments leaves room to type them.
                    if matches!(it.act, Act::Run(_)) && !c.contains(' ') {
                        if let Some(cmd) = menu::COMMANDS.iter().find(|x| format!("/{}", x.0) == c) {
                            if !cmd.2.is_empty() {
                                c.push(' ');
                            }
                        }
                    }
                    self.input = c;
                    self.cursor = self.input.len();
                } else {
                    match it.act.clone() {
                        Act::Run(s) => {
                            self.input.clear();
                            self.cursor = 0;
                            self.history.push(format!("/{s}"));
                            self.slash(&s);
                        }
                        a => {
                            self.input = complete(&a);
                            self.cursor = self.input.len();
                        }
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn menu_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let Some(m) = self.menu.as_ref() else { return };
        if m.kind == MenuKind::Search {
            let q = m.query.clone();
            self.ensure_search_fresh(&q);
        }
        let m = self.menu.as_ref().unwrap();
        let data = self.menu_data(m);
        let n = data.items.len();
        let tabs = data.tabs.len();
        let m = self.menu.as_mut().unwrap();
        let mut query_changed = false;
        match k.code {
            KeyCode::Esc => self.menu = None,
            KeyCode::Char('c') | KeyCode::Char('k') | KeyCode::Char('p') | KeyCode::Char('f') if ctrl => self.menu = None,
            KeyCode::Char('s') if ctrl => {
                if let Some(Act::Model(a, id)) = data.items.get(m.sel).map(|i| i.act.clone()) {
                    if !id.is_empty() {
                        let key = format!("{a}/{id}");
                        match self.stars.iter().position(|s| *s == key) {
                            Some(p) => {
                                self.stars.remove(p);
                            }
                            None => self.stars.push(key),
                        }
                        write_json("favorites.json", &self.stars);
                    }
                }
            }
            KeyCode::Up => m.step(-1, n),
            KeyCode::Down => m.step(1, n),
            KeyCode::PageUp => m.sel = m.sel.saturating_sub(8),
            KeyCode::PageDown => m.sel = (m.sel + 8).min(n.saturating_sub(1)),
            KeyCode::Tab | KeyCode::BackTab if tabs > 0 => {
                let d = if k.code == KeyCode::Tab { 1 } else { -1 };
                m.tab = (m.tab as isize + d).rem_euclid(tabs as isize) as usize;
                m.sel = 0;
                m.top = 0;
            }
            KeyCode::Left | KeyCode::Right if !data.efforts.is_empty() => {
                let cur = m.effort.as_ref().and_then(|e| data.efforts.iter().position(|x| x == e)).unwrap_or(0);
                let d = if k.code == KeyCode::Right { 1 } else { -1 };
                let next = (cur as isize + d).clamp(0, data.efforts.len() as isize - 1) as usize;
                m.effort = Some(data.efforts[next].clone());
                return;
            }
            KeyCode::Backspace => {
                query_changed = m.query.pop().is_some();
                m.sel = 0;
                m.top = 0;
            }
            KeyCode::Char('u') if ctrl => {
                query_changed = !m.query.is_empty();
                m.query.clear();
                m.sel = 0;
                m.top = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                m.query.push(c);
                m.sel = 0;
                m.top = 0;
                query_changed = true;
            }
            KeyCode::Enter => {
                if let Some(it) = data.items.get(m.sel) {
                    let effort = m.effort.clone();
                    let anchor = m.anchor;
                    let act = it.act.clone();
                    self.menu = None;
                    self.act(act, effort);
                    if let Some(next) = self.menu.as_mut()
                        && matches!(next.kind, MenuKind::Folders(_))
                        && next.anchor.is_none()
                    {
                        next.anchor = anchor;
                    }
                }
                return;
            }
            _ => {}
        }
        if query_changed {
            if let Some(m) = self.menu.as_ref() {
                if m.kind == MenuKind::Search {
                    let q = m.query.clone();
                    self.ensure_search_fresh(&q);
                }
            }
        }
        self.fix_effort();
    }

    /// Click on a menu row: select it, and run it.
    fn menu_click(&mut self, k: usize) {
        if k == menu::CLOSE { self.menu = None; return; }
        if k >= crate::menu::EFFORT {
            // A reasoning level: pick it, keep the picker open.
            let e = self.menu.as_ref().and_then(|m| self.menu_data(m).efforts.get(k - crate::menu::EFFORT).cloned());
            if let (Some(m), Some(e)) = (self.menu.as_mut(), e) {
                m.effort = Some(e);
            }
            return;
        }
        if k >= crate::menu::TAB {
            if let Some(m) = self.menu.as_mut() {
                m.tab = k - crate::menu::TAB;
                m.sel = 0;
                m.top = 0;
            }
            self.fix_effort();
            return;
        }
        if let Some(m) = self.menu.as_mut() {
            m.sel = k;
            self.fix_effort();
            self.menu_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        } else {
            self.slash.sel = k;
            self.slash_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
    }

    fn act(&mut self, act: Act, effort: Option<String>) {
        match act {
            Act::Complete(s) => {
                self.input = s;
                self.cursor = self.input.len();
            }
            Act::Run(s) => self.slash(&s),
            Act::Focus(i) => self.set_focus(i),
            Act::OpenModels => self.open_menu(MenuKind::Model),
            Act::Folders(page) => self.open_folders(page),
            Act::FolderName(id, name) => self.save_folder_name(id, &name),
            Act::FolderPath(id, path) => self.save_folder_path(id, &path),
            Act::FolderStart(id, agent) => self.start_folder_room(id, &agent),
            Act::FolderCollect(id) => self.collect_project_chats(id),
            Act::FolderMove(room, folder) => self.move_room_to_folder(room, folder),
            Act::FolderToggle(id) => self.toggle_folder(id),
            Act::FolderRemove(id) => self.remove_folder(id),
            Act::Import(i) => self.open_import(i),
            Act::Restore(id) => self.restore_room(id),
            Act::Model(agent, id) => self.use_model(&agent, &id, effort),
            Act::SearchHit { thread_id, seq, archived, parent } => self.open_search_hit(thread_id, seq, archived, parent),
        }
    }

    fn current_search_epoch(&self) -> u64 {
        let mut h = self.search_store_epoch;
        for t in &self.threads {
            h = h.wrapping_mul(0x9e3779b97f4a7c15).wrapping_add(t.meta.id ^ t.search_rev);
        }
        h
    }

    fn search_in_memory(&self, query: &str, limit: usize) -> (Vec<crate::store::SearchHit>, Vec<ThreadId>) {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return (Vec::new(), Vec::new());
        }
        let mut order: Vec<usize> = (0..self.threads.len()).collect();
        order.sort_by(|&a, &b| {
            (self.threads[b].updated, self.threads[b].since, b)
                .cmp(&(self.threads[a].updated, self.threads[a].since, a))
        });

        let mut loaded_ids = Vec::new();
        let mut seen: HashSet<(ThreadId, usize)> = HashSet::new();
        let mut hits = Vec::new();

        for i in order {
            let t = &self.threads[i];
            if t.loaded {
                loaded_ids.push(t.meta.id);
            }
            if !t.loaded && t.blocks.is_empty() {
                continue;
            }
            let parent_title = t.meta.parent.and_then(|pid| self.idx(pid)).map(|pi| self.threads[pi].meta.title.clone());
            for (seq, block) in t.blocks.iter().enumerate().rev() {
                let (bk, a, b, output) = block_fields(block);
                if crate::store::contains_ci(a, q) || crate::store::contains_ci(b, q) || crate::store::contains_ci(output, q) {
                    if seen.insert((t.meta.id, seq)) {
                        hits.push(crate::store::SearchHit {
                            thread_id: t.meta.id,
                            seq,
                            block_kind: bk.to_string(),
                            title: t.meta.title.clone(),
                            kind: t.meta.kind.name().to_string(),
                            archived: false,
                            parent: t.meta.parent,
                            lane: t.meta.lane.clone(),
                            parent_title: parent_title.clone(),
                            snippet: crate::store::block_snippet(bk, a, b, output, q),
                            updated: 0,
                        });
                        if hits.len() >= limit {
                            return (hits, loaded_ids);
                        }
                    }
                }
            }
        }
        (hits, loaded_ids)
    }

    /// Refresh the cached search results for `query` if `(query, epoch)` changed, running any
    /// SQLite search off-thread via `tokio::task::spawn_blocking` -> `Msg::SearchResults`.
    pub fn ensure_search_fresh(&mut self, query: &str) {
        let q = query.trim();
        let epoch = self.current_search_epoch();
        if self.search_cache.query == q && self.search_cache.epoch == epoch {
            return;
        }
        self.search_cache.query = q.to_string();
        self.search_cache.epoch = epoch;
        self.search_cache.in_flight_id = self.search_cache.in_flight_id.wrapping_add(1);
        self.search_cache.db_hits.clear();
        if q.is_empty() {
            self.search_cache.in_memory.clear();
            self.search_cache.merged.clear();
            return;
        }
        const SEARCH_LIMIT: usize = 60;
        let (in_mem, loaded_ids) = self.search_in_memory(q, SEARCH_LIMIT);
        #[cfg(test)]
        {
            self.search_cache.in_memory_scans += 1;
        }
        let saturated = in_mem.len() >= SEARCH_LIMIT;
        self.search_cache.merged = in_mem.clone();
        self.search_cache.in_memory = in_mem;
        if !saturated {
            if let Some(store) = &self.store {
                let path = store.path().to_path_buf();
                let req_id = self.search_cache.in_flight_id;
                let query_owned = q.to_string();
                let out = self.out.clone();
                #[cfg(test)]
                {
                    self.search_cache.db_queries += 1;
                }
                if tokio::runtime::Handle::try_current().is_ok() {
                    tokio::task::spawn_blocking(move || {
                        let hits = crate::store::Store::search_at(&path, &query_owned, &loaded_ids, SEARCH_LIMIT)
                            .unwrap_or_default();
                        let _ = out.send(Msg::SearchResults {
                            id: req_id,
                            query: query_owned,
                            epoch,
                            hits,
                        });
                    });
                }
            }
        }
    }

    /// Search transcripts across loaded in-memory threads and persisted store rows (active + archived).
    #[cfg(test)]
    pub fn search_transcripts(&self, query: &str, limit: usize) -> Vec<crate::store::SearchHit> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let (in_mem, loaded_ids) = self.search_in_memory(q, limit);
        if in_mem.len() >= limit {
            return in_mem;
        }
        if let Some(store) = &self.store {
            let db_hits = if loaded_ids.is_empty() {
                store.search(q, limit)
            } else {
                store.search_excluding(q, &loaded_ids, limit)
            };
            if let Ok(db_hits) = db_hits {
                return merge_search_hits(&in_mem, &db_hits, limit);
            }
        }
        in_mem
    }

    fn search_data(&self, m: &Menu) -> MenuData {
        let q = m.query.trim();
        let hits = if q.is_empty() {
            Vec::new()
        } else if self.search_cache.query == q && self.search_cache.epoch == self.current_search_epoch() {
            self.search_cache.merged.clone()
        } else {
            self.search_in_memory(q, 60).0
        };
        let items = hits.into_iter().map(|h| {
            let room = match (&h.parent_title, h.title.is_empty()) {
                (Some(p), false) => format!("{p} › {}", h.title),
                (Some(p), true) => p.clone(),
                (None, false) => h.title.clone(),
                (None, true) => format!("Room {}", h.thread_id),
            };
            let label = menu::fit(&room, 28);
            let mut tags = Vec::new();
            if h.lane.is_some() {
                tags.push("subagent");
            } else if h.parent.is_some() {
                tags.push("side");
            }
            if h.archived {
                tags.push("archived");
            }
            let hint = tags.join(" · ");
            Item::new(label, h.snippet, Act::SearchHit {
                thread_id: h.thread_id,
                seq: h.seq,
                archived: h.archived,
                parent: h.parent,
            })
            .dot(self.agent_hue(&h.kind))
            .hint(hint)
        }).collect();
        MenuData {
            items,
            placeholder: "Search transcripts across active and archived rooms…".into(),
            keys: vec![("↵".into(), "jump".into()), ("↑↓".into(), "move".into()), ("esc".into(), "close".into())],
            ..Default::default()
        }
    }

    /// Focus the room or lane for a search hit (restoring from archive if needed) and scroll to `seq`.
    pub fn open_search_hit(&mut self, thread_id: ThreadId, seq: usize, archived: bool, parent: Option<ThreadId>) {
        let room_id = parent.unwrap_or(thread_id);
        if archived {
            self.restore_room(room_id);
            if parent.is_some() {
                if let Some(s) = self.store.as_ref() {
                    let _ = s.set_archived(thread_id, false);
                }
            }
        } else if self.idx(thread_id).is_none() {
            self.load_room_into_memory(room_id);
        }
        let Some(i) = self.idx(thread_id) else { return };
        self.welcome = false;
        self.view = View::Chat;
        self.set_focus(i);
        let root = self.root_of(i);
        if root != i {
            self.ensure_loaded(root);
        }
        self.jump_to_block(i, seq);
    }

    /// Scroll thread `i` so block `seq` is brought into view (unfolding it if needed).
    pub fn jump_to_block(&mut self, i: usize, seq: usize) {
        self.ensure_loaded(i);
        let Some(t) = self.threads.get_mut(i) else { return };
        if t.blocks.is_empty() {
            return;
        }
        let target = seq.min(t.blocks.len() - 1);
        t.jump_block = Some(target);
        if work_block(&t.blocks[target]) {
            let head = fold_anchor(&t.blocks, target);
            t.open.insert(head);
            if matches!(t.blocks[target], Block::Thinking(_)) && head != target {
                t.open.insert(target);
            }
        }
        let est_below: usize = (target + 1..t.blocks.len())
            .map(|k| t.heights.get(k).map(|&(_, _, h)| h as usize).filter(|&h| h > 0).unwrap_or(3) + 1)
            .sum();
        let target_h = t.heights.get(target).map(|&(_, _, h)| h as usize).filter(|&h| h > 0).unwrap_or(3) + 1;
        let view = self.body_h.max(1) as usize;
        let rough = (est_below + target_h).saturating_sub(view);
        t.scroll = rough;
        t.shown = rough as f32;
        t.newer = 0;
    }

    /// Use a model (and reasoning level) — on this room if it's the same agent,
    /// otherwise in a new room, since a conversation can't change provider.
    fn use_model(&mut self, agent: &str, id: &str, effort: Option<String>) {
        let model = (!id.is_empty()).then(|| id.to_string());
        let same = self.focused().is_some_and(|t| t.meta.kind.name() == agent);
        if self.focused().is_some_and(|t| t.busy || !t.approvals.is_empty() || t.meta.lane.is_some() || self.comparisons.contains_key(&t.meta.id)) {
            self.say("Stop the active run before switching models");
            return;
        }
        if !same {
            let Some(kind) = self.parse_kind(agent) else { return };
            if self.focused().is_some_and(|t| t.meta.research) {
                return self.say("Use /research --agent claude|codex to start research on another agent");
            }
            if self.threads.is_empty() {
                self.new_thread_with(kind, model, effort, false, false, None, None);
                return;
            }
            let i = self.focus;
            self.ensure_loaded(i);
            let t = &self.threads[i];
            let full = crate::import::markdown(&t.meta.title, t.meta.kind.name(), &t.blocks);
            let context = if full.len() <= 24_000 {
                full
            } else {
                let recent = transcript(t, 12_000);
                let directory = crate::store::data_dir().join("handoffs");
                let path = directory.join(format!("{}-{}.md", t.meta.id, crate::todo::now()));
                if let Err(error) = std::fs::create_dir_all(&directory).and_then(|_| std::fs::write(&path, full)) {
                    return self.say(format!("Could not save the conversation: {error}"));
                }
                format!("Read the full earlier conversation at {}. Recent messages follow.\n{recent}", path.display())
            };
            if let Some(store) = &self.store {
                if let Err(e) = store.save_handoff(t.meta.id, &context) {
                    return self.say(format!("Could not preserve conversation: {e}"));
                }
            }
            let t = &mut self.threads[i];
            let old = t.meta.kind.name().to_string();
            t.generation += 1;
            t.tx = None;
            t.starting = false;
            t.meta.session = None;
            t.meta.kind = kind;
            t.meta.model = model;
            t.meta.effort = effort;
            t.meta.prior = t.meta.spend;
            t.ctx = None;
            t.models.clear();
            t.handoff = Some(context);
            if let Some(d) = &mut t.meta.drive { d.set_paused(true); }
            if let Some((_, check)) = self.checks.remove(&t.meta.id) { check.abort(); }
            t.push(Block::Notice(format!("Switched from {old} to {agent} · conversation carried forward")));
            self.save(i);
            return;
        }
        let i = self.focus;
        let t = &mut self.threads[i];
        let mut notes = Vec::new();
        if model.is_none() && t.meta.model.is_some() {
            t.meta.model = None;
            t.generation += 1;
            t.tx = None;
            t.starting = false;
            notes.push("Provider default applies to the next message".into());
        }
        if let Some(m) = &model {
            if t.meta.model.as_ref() != Some(m) {
                t.meta.model = Some(m.clone());
                match &t.tx {
                    Some(tx) => {
                        let _ = tx.send(Cmd::SetModel(m.clone()));
                    }
                    None => notes.push(format!("model → {m}")),
                }
            }
        }
        if effort.is_some() && effort != t.meta.effort {
            let e = effort.clone().unwrap();
            t.meta.effort = effort;
            match (&t.meta.kind, &t.tx) {
                (Kind::Codex | Kind::Agy | Kind::OpenCode | Kind::Acp { .. }, Some(tx)) => {
                    let _ = tx.send(Cmd::SetEffort(e));
                }
                // Claude takes reasoning as a launch flag: restart it on the next
                // message, resuming the same session.
                (Kind::Claude, Some(_)) if !t.busy => {
                    t.tx = None;
                    notes.push(format!("reasoning → {e} (applies from your next message)"));
                }
                (Kind::Claude, Some(_)) => notes.push(format!("reasoning → {e} (after this turn, on restart)")),
                (_, None) => notes.push(format!("reasoning → {e}")),
            }
        }
        for n in notes {
            t.push(Block::Notice(n));
        }
        self.save(i);
    }

    fn levels_for(&self, kind: &Kind, model: Option<&str>) -> Option<Vec<String>> {
        let agent = kind.name();
        let catalog = self.catalog.get(agent).cloned().unwrap_or_default();
        if let Some(id) = model {
            if let Some(m) = catalog.iter().find(|m| m.id == id) {
                if !m.efforts.is_empty() {
                    return Some(m.efforts.clone());
                }
            }
        }
        let mut union = Vec::new();
        for m in &catalog {
            for e in &m.efforts {
                if !union.iter().any(|u: &String| u.eq_ignore_ascii_case(e)) {
                    union.push(e.clone());
                }
            }
        }
        if !union.is_empty() {
            return Some(union);
        }
        match kind {
            Kind::Claude => Some(["low", "medium", "high", "xhigh", "max"].into_iter().map(str::to_string).collect()),
            Kind::Codex => Some(["low", "medium", "high", "xhigh"].into_iter().map(str::to_string).collect()),
            Kind::Agy | Kind::OpenCode | Kind::Acp { .. } => Some(["low", "medium", "high", "xhigh"].into_iter().map(str::to_string).collect()),
        }
    }

    /// Levels for the model picker's reasoning row. A model's own list wins;
    /// otherwise the provider's known levels, so every agent has a selector.
    fn picker_efforts(&self, agent: &str, model_id: &str) -> Vec<String> {
        let Some(kind) = self.parse_kind(agent) else {
            return ["low", "medium", "high", "xhigh"].into_iter().map(str::to_string).collect();
        };
        let model = (!model_id.is_empty()).then_some(model_id);
        self.levels_for(&kind, model).unwrap_or_default()
    }

    fn effort_levels(&self, i: usize) -> Option<Vec<String>> {
        let kind = self.threads.get(i)?.meta.kind.clone();
        let model = self.threads.get(i)?.meta.model.clone();
        self.levels_for(&kind, model.as_deref())
    }

    fn canon_effort(&self, kind: &Kind, model: Option<&str>, raw: &str) -> Result<String, String> {
        let Some(levels) = self.levels_for(kind, model) else {
            return Err("this agent hasn't reported reasoning levels yet; open the model picker once (ctrl-p) so kiln can read them".into());
        };
        levels.into_iter().find(|l| l.eq_ignore_ascii_case(raw)).ok_or_else(|| {
            let levels = self.levels_for(kind, model).unwrap_or_default();
            format!("no reasoning level {raw:?} \u{00b7} {}", levels.join(", "))
        })
    }

    fn set_effort(&mut self, i: usize, effort: Option<String>) {
        let Some(t) = self.threads.get_mut(i) else { return };
        if t.meta.effort == effort {
            return;
        }
        let label = effort.clone().unwrap_or_else(|| "default".into());
        let live = matches!(t.meta.kind, Kind::Codex | Kind::Agy | Kind::OpenCode | Kind::Acp { .. }) && t.tx.is_some();
        let restart = matches!(t.meta.kind, Kind::Claude) && t.tx.is_some() && effort.is_some();
        let busy = t.busy;
        if live {
            if let (Some(tx), Some(e)) = (t.tx.as_ref(), effort.as_ref()) {
                let _ = tx.send(Cmd::SetEffort(e.clone()));
            }
        }
        if restart && !busy {
            t.tx = None;
        }
        t.meta.effort = effort;
        let note = if restart && !busy {
            format!("reasoning \u{2192} {label} (applies from your next message)")
        } else if restart {
            format!("reasoning \u{2192} {label} (after this turn, on restart)")
        } else {
            format!("reasoning \u{2192} {label}")
        };
        t.push(Block::Notice(note));
        self.save(i);
    }

    fn effort_cmd(&mut self, args: &[&str]) {
        if self.threads.get(self.focus).is_none() {
            self.say("no room yet; /new an agent first");
            return;
        }
        let i = self.focus;
        let Some(levels) = self.effort_levels(i) else {
            self.say("this agent hasn't reported reasoning levels yet; open the model picker once (ctrl-p) so kiln can read them");
            return;
        };
        let Some(arg) = args.first().copied() else {
            let cur = self.threads[i].meta.effort.clone().or_else(|| {
                let id = self.threads[i].meta.model.clone();
                let agent = self.threads[i].meta.kind.name().to_string();
                id.and_then(|id| self.catalog.get(&agent).and_then(|list| list.iter().find(|m| m.id == id).and_then(|m| m.default_effort.clone())))
            });
            let shown = cur.unwrap_or_else(|| "default".into());
            self.say(format!("reasoning {shown} \u{00b7} {}", levels.join(", ")));
            return;
        };
        if arg.eq_ignore_ascii_case("default") || arg.eq_ignore_ascii_case("auto") {
            self.set_effort(i, None);
            return;
        }
        match self.canon_effort(&self.threads[i].meta.kind.clone(), self.threads[i].meta.model.as_deref(), arg) {
            Ok(level) => self.set_effort(i, Some(level)),
            Err(e) => self.say(e),
        }
    }

    fn recall(&mut self, d: isize) {
        if self.history.is_empty() {
            return;
        }
        let n = self.history.len() as isize;
        let cur = self.hist.map(|h| h as isize).unwrap_or(-1);
        let next = cur + d;
        if next < 0 {
            self.hist = None;
            self.input.clear();
        } else {
            let next = next.min(n - 1);
            self.hist = Some(next as usize);
            self.input = self.history[(n - 1 - next) as usize].clone();
        }
        self.cursor = self.input.len();
    }

    fn insert(&mut self, c: char) {
        self.hist = None;
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn ctrl_c(&mut self) {
        if self.focused().is_some_and(|t| self.comparisons.contains_key(&t.meta.id)) {
            return self.cancel_comparison(self.focus);
        }
        if let Some(t) = self.threads.get_mut(self.focus) {
            if t.busy {
                if let Some(tx) = &t.tx {
                    let _ = tx.send(Cmd::Interrupt);
                }
                if let Some(k) = self.kernels.get(&t.meta.id) {
                    k.interrupt();
                }
                t.interrupting = true;
                let stop_id = t.meta.id;
                // Stop means stop: queued messages come back to the composer instead of sending.
                let queued: Vec<(String, Vec<String>)> = t.queue.drain(..).collect();
                if !queued.is_empty() {
                    let (texts, imgs): (Vec<String>, Vec<Vec<String>>) = queued.into_iter().unzip();
                    let mut all = texts.join("\n");
                    if !self.input.is_empty() {
                        all = format!("{}\n{all}", self.input);
                    }
                    self.input = all;
                    self.cursor = self.input.len();
                    self.attach.extend(imgs.into_iter().flatten());
                    self.say("stopping; your queued message is back in the composer");
                } else {
                    self.say("interrupt sent");
                }
                self.cancel_bash_for(stop_id);
                return;
            }
        }
        if !self.input.is_empty() {
            self.input.clear();
            self.cursor = 0;
            return;
        }
        let working = self.threads.iter().filter(|t| t.busy).count();
        let armed = self.quit_armed.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        if working > 0 && !armed {
            self.quit_armed = Some(Instant::now());
            self.say(format!("ctrl-c again to quit; {working} still working"));
        } else {
            self.quit = true;
        }
    }

    /// Enter while a room is busy queues. Ctrl-enter, and the steer button, deliver
    /// into the turn that is already running.
    fn steer(&mut self) {
        self.submit_kind(true);
    }

    fn submit(&mut self) {
        self.submit_kind(false);
    }

    fn submit_kind(&mut self, steer: bool) {
        if self.attachment_room == Some(self.focused().map(|t| t.meta.id)) {
            return self.say("Finish adding the attachment before sending");
        }
        if !self.input.starts_with('/') && self.focused().is_some_and(|t| self.comparisons.contains_key(&t.meta.id)) {
            return self.say("Comparison running · stop it to send a new message");
        }
        let text = self.input.trim().to_string();
        if text.is_empty() && self.attach.is_empty() {
            if self.threads.is_empty() {
                let kind = self.default_kind();
                self.new_thread(kind, None, false, false, None);
            }
            return;
        }
        let text = if !text.is_empty() {
            text
        } else if self.attach.iter().all(|p| is_image(p)) {
            "What is in this image?".to_string()
        } else {
            "Have a look at the attached.".to_string()
        };
        self.input.clear();
        self.cursor = 0;
        self.hist = None;
        if !crate::integrations::secretish(&text) {
            self.history.push(text.clone());
        }
        if !text.starts_with('/') && !self.attach.is_empty() && self.focused().is_some_and(|t| t.meta.research) {
            self.input = text;
            self.cursor = self.input.len();
            return self.say("Research is public-web-only; remove local attachments before sending");
        }
        if let Some(id) = self.replying.take() {
            if !text.starts_with('/') {
                self.answer_card(id, &text);
                return self.say("Answer sent");
            }
        }
        if let Some(cmd) = text.strip_prefix('/') {
            self.slash(cmd);
            return;
        }
        if self.threads.is_empty() {
            let kind = self.default_kind();
            self.new_thread(kind, None, false, false, None);
        }
        let i = self.focus;
        if self.threads[i].meta.lane.is_some() {
            self.say("a subagent is read-only; ctrl-l back to its room");
            self.input = text;
            self.cursor = self.input.len();
            return;
        }
        if steer {
            self.deliver_steer(i, text);
        } else {
            self.deliver_prompt(i, text);
        }
    }

    fn prepare_outgoing(&mut self, i: usize, text: String) -> (String, Vec<String>) {
        let (images, files): (Vec<String>, Vec<String>) = std::mem::take(&mut self.attach).into_iter().partition(|p| is_image(p));
        // Images go to the agent as images; other files as paths it can read, documents
        // through kiln's doc_read (PDF, epub, Office), the rest with its own tools.
        let text = if files.is_empty() {
            text
        } else {
            let list: Vec<String> = files
                .iter()
                .map(|f| match crate::doc::kind_of(Path::new(f)) {
                    Some(k) if !matches!(k, crate::doc::Kind::Text | crate::doc::Kind::Markdown) => format!("- {f} ({}, read it with kiln's doc_read tool)", k.name()),
                    _ => format!("- {f}"),
                })
                .collect();
            format!("{text}{ATTACHED}{}:\n{}", if files.len() > 1 { "s" } else { "" }, list.join("\n"))
        };
        // The room shows each file as a chip, like an image.
        let images: Vec<String> = images.into_iter().chain(files).collect();
        if let Some((_, h)) = self.checks.remove(&self.threads[i].meta.id) {
            h.abort();
        }
        if let Some(d) = self.threads[i].meta.drive.as_mut().filter(|d| !d.paused()) {
            d.set_paused(true);
            self.say("paused the loop/goal while you talk; resume it from Details");
        }
        let text = match self.threads[i].pending_note.take() {
            Some(p) => format!("Earlier conversation (read this file for context): {p}\n\n{text}"),
            None => text,
        };
        (text, images)
    }

    fn deliver_prompt(&mut self, i: usize, text: String) {
        let (text, images) = self.prepare_outgoing(i, text);
        if self.threads[i].busy {
            self.threads[i].queue.push((text, images));
            let n = self.threads[i].queue.len();
            self.say(format!("queued ({n}); sends when this turn ends"));
        } else {
            self.send_prompt(i, text, images);
        }
    }

    fn deliver_steer(&mut self, i: usize, text: String) {
        let (text, images) = self.prepare_outgoing(i, text);
        if !self.threads[i].busy {
            self.send_prompt(i, text, images);
            return;
        }
        self.send_steer(i, text, images);
    }

    /// Another room in the side panel, beside this one.
    fn pair_room(&mut self) {
        let n = self.threads.len();
        if n < 2 {
            self.say("split needs two threads; /new another agent first");
            return;
        }
        // Pair with whichever other room most wants attention, else the previous one.
        let here = self.root_of(self.focus);
        let tops = self.top();
        if tops.len() < 2 {
            self.say("needs two rooms; /new another agent first");
            return;
        }
        let other = (0..n)
            .filter(|&j| j != here && tops.contains(&j))
            .max_by_key(|&j| {
                let t = &self.threads[j];
                (t.needs_you(), t.busy, t.unread, j)
            })
            .unwrap();
        self.set_focus(here);
        self.left = Some(self.threads[here].meta.id);
        self.split = Some(self.threads[other].meta.id);
        self.launcher = false;
    }

    /// Copy the latest assistant reply to the system clipboard (OSC 52), since
    /// mouse capture stops plain terminal selection.
    fn click(&mut self, h: Hit, col: u16, row: u16) {
        match h {
            Hit::ConnectPage(i) => { self.connection_cursor = i.min(self.installed.len().saturating_sub(1)); }
            Hit::Connect(i) => {
                if i < self.installed.len() {
                    self.connection = Some(i); self.connection_cursor = i;
                    let status = self.connection_status(&self.installed[i].0);
                    self.pending_connection = (status == crate::connect::Status::Checking).then(|| self.installed[i].0.clone());
                    if status.can_reuse() { self.click(Hit::ConnectStart, 0, 0); return; }
                    self.connection_action = match status {
                        crate::connect::Status::Missing => 3,
                        crate::connect::Status::SignedOut => 1,
                        _ => 0,
                    };
                }
            }
            Hit::ConnectBack => {
                self.pending_connection = None;
                if self.connection.take().is_none() && !self.threads.is_empty() { self.welcome = false; }
            }
            Hit::ConnectRefresh => self.refresh_connections(),
            Hit::ConnectLogin => {
                if let Some((name,true)) = self.connection.and_then(|i| self.installed.get(i)) {
                    if self.login_cmd(name).is_some() { self.login_request = Some(LoginRequest::Provider(name.clone())); }
                }
            }
            Hit::ConnectCard(i) => {
                if i < self.installed.len() {
                    self.connection_cursor = i;
                    let (name, installed) = self.installed[i].clone();
                    let status = self.connection_status(&name);
                    if installed && status.can_reuse() {
                        self.pending_connection = None;
                        self.welcome = false;
                        self.new_open = false;
                        self.slash(&format!("new {name}"));
                    } else {
                        self.click(Hit::Connect(i), col, row);
                    }
                }
            }
            Hit::ConnectStart => {
                if let Some((name,true)) = self.connection.and_then(|i| self.installed.get(i)).cloned() {
                    if !self.connection_status(&name).can_reuse() { return; }
                    self.pending_connection = None;
                    self.welcome = false; self.new_open = false;
                    self.slash(&format!("new {name}"));
                    self.open_model_menu_for(&name);
                }
            }
            Hit::Link(svc) => {
                let l = self.linked.clone().unwrap_or_default();
                let done = match svc { "github" => !l.github.is_empty(), "linear" => l.linear, _ => l.slack.is_some() };
                if done && svc != "github" {
                    let line = l.describe().lines().find(|x| x.to_lowercase().starts_with(svc)).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
                    self.say(format!("{line} · to remove it, tell an agent \"disconnect {svc}\""));
                } else {
                    match self.start_link(svc) {
                        Ok(m) if svc == "github" => self.say(m),
                        Ok(_) => {}
                        Err(e) => self.say(e),
                    }
                }
            }
            Hit::ConnectDocs => {
                if let Some(url) = self.connection.and_then(|i| self.installed.get(i)).and_then(|(name,_)| crate::connect::docs(name)) {
                    #[cfg(target_os = "macos")]
                    let opener = "open";
                    #[cfg(not(target_os = "macos"))]
                    let opener = "xdg-open";
                    tokio::spawn(async move { let _ = tokio::process::Command::new(opener).arg(url).status().await; });
                }
            }
            Hit::ResizePane { x, width } => self.resizing = Some((x, width)),
            Hit::Key(k) => self.on_key(k),
            Hit::Stop(i) => {
                // Only a running turn can be stopped; never fall through to ctrl-c's
                // clear-the-draft or quit paths.
                if !self.threads.get(i).is_some_and(|t| t.busy) {
                    return;
                }
                if i == self.focus {
                    self.ctrl_c();
                } else {
                    let back = self.focus;
                    let view = std::mem::replace(&mut self.view, View::Chat);
                    let deferred = self.deferred;
                    self.set_focus(i);
                    self.ctrl_c();
                    self.set_focus(back);
                    self.view = view;
                    self.deferred = deferred;
                }
            }
            Hit::Type(s) => {
                if self.workspace_view_open() {
                    self.select_workspace_tab(WorkspaceTab::Chat);
                    if !self.input.is_empty() {
                        return self.say(format!("Draft kept · use {} after finishing it", s.trim()));
                    }
                }
                self.new_open = false;
                self.welcome = false;
                self.input = s;
                self.cursor = self.input.len();
            }
            Hit::Run(c) => {
                if c.starts_with("new") || c == "import" {
                    self.new_open = false;
                }
                self.slash(&c)
            }
            Hit::RoomAct(k) => self.room_act(k),
            Hit::Folders(page) => {
                let pos = ratatui::layout::Position::new(col, row);
                let anchor = self.hits.iter().rev()
                    .find_map(|(r, h)| matches!(h, Hit::Folders(p) if *p == page && r.contains(pos)).then_some(*r))
                    .or_else(|| self.hits.iter().rev().find_map(|(r, h)| matches!(h, Hit::Folders(p) if *p == page).then_some(*r)));
                self.open_folders_at(page, anchor);
            }
            Hit::FolderToggle(id) => self.toggle_folder(id),
            Hit::SidebarScroll(d) => self.scroll_sidebar(d),
            Hit::Sidebar => self.side_hidden = !self.side_hidden,
            Hit::RunSheet => self.sheet_hidden = !self.sheet_hidden,
            Hit::DockNew => self.open_dock(),
            Hit::WorkspaceTab(tab) => self.select_workspace_tab(tab),
            Hit::DockTab(i) => {
                if let Some(tab) = self.dock_tabs.get(i).copied() {
                    self.apply_dock(tab);
                }
            }
            Hit::Fold { room, block } => {
                if let Some(t) = self.threads.get_mut(room) {
                    if t.open_all {
                        // Folding one while all are open: open the rest individually.
                        t.open_all = false;
                        t.open = (0..t.blocks.len()).filter(|&k| k != block).collect();
                    } else if !t.open.remove(&block) {
                        t.open.insert(block);
                    }
                }
            }
            Hit::DockClose => self.toggle_dock(),
            Hit::CancelCompare => self.cancel_comparison(self.focus),
            Hit::NewMenu => {
                self.prune_focused_unused_room();
                self.welcome = true; self.connection = None; self.pending_connection = None; self.menu = None;
                self.welcome_at = Instant::now(); self.refresh_connections();
            },
            Hit::Card(id, what) => match what {
                "reply" => {
                    self.replying = Some(id);
                    self.say("Type your answer to the card, then enter · esc cancels");
                }
                "open" => {
                    if let Some(c) = self.cards.iter().find(|c| c.id == id) {
                        if let Some(j) = self.threads.iter().position(|t| t.meta.id == c.room) {
                            self.view = View::Chat;
                            self.set_focus(j);
                        }
                    }
                }
                a => {
                    if self.replying == Some(id) {
                        self.replying = None;
                    }
                    self.answer_card(id, a);
                }
            },
            Hit::StopLane(i, key) => {
                if let Some(j) = self.threads.get(i).and_then(|t| self.lane(t.meta.id, &key)) {
                    self.threads[j].stopped = true;
                }
                if let Some(tx) = self.threads.get(i).and_then(|t| t.tx.as_ref()) {
                    let _ = tx.send(Cmd::StopLane(key));
                    self.say("stopping it…");
                }
            }
            Hit::StopProc(i, key) => {
                self.bash_routes.remove(&key);
                if let Some((_, root_id, cancel)) = self.bash_procs.remove(&key) {
                    cancel.cancel();
                    if let Some(r) = self.idx(root_id) {
                        self.threads[r].procs.retain(|p| p.0 != key);
                        self.threads[r].proc_tail.remove(&key);
                    }
                    self.say("stopped command");
                    self.dirty = true;
                    return;
                }
                if let Some(tx) = self.threads.get(i).and_then(|t| t.tx.as_ref()) {
                    let _ = tx.send(Cmd::StopProc(key));
                    self.say("stopping it…");
                }
            }
            Hit::Send(i) => {
                if i != self.focus {
                    self.set_focus(i);
                }
                self.submit();
            }
            Hit::Steer(i) => {
                if i != self.focus {
                    self.set_focus(i);
                }
                self.steer();
            }
            Hit::Focus(i) => self.set_focus(i),
            Hit::ChatFocus(i) => {
                self.select_workspace_tab(WorkspaceTab::Chat);
                self.set_focus(i);
            }
            Hit::Code { room, block, line, width } => {
                // Which code block: count runs of code lines up to the click.
                // Done here, not per frame, so drawing stays O(visible lines).
                let code = self.threads.get(room).and_then(|t| match t.blocks.get(block) {
                    Some(Block::Assistant(s)) => {
                        let lines = crate::md::render(s, width as usize, &self.pal);
                        let (mut nth, mut prev) = (0usize, false);
                        for l in lines.iter().take(line) {
                            let code = crate::md::is_code(l, &self.pal);
                            nth += (code && !prev) as usize;
                            prev = code;
                        }
                        let in_run = lines.get(line.saturating_sub(1)).is_some_and(|l| crate::md::is_code(l, &self.pal));
                        let nth = if line > 0 && in_run { nth.saturating_sub(1) } else { nth };
                        crate::md::code_blocks(s).into_iter().nth(nth)
                    }
                    _ => None,
                });
                if let Some(c) = code {
                    copy_text(&c);
                    let n = c.lines().count();
                    self.say(format!("copied code block ({n} line{})", if n == 1 { "" } else { "s" }));
                }
            }
            Hit::TodoToggle(id) => self.toggle_todo(id),
            Hit::FileEntry(path) if path == self.explorer.root => {
                self.explorer.selected = None;
                self.explorer.last_file_click = None;
            }
            Hit::FileEntry(path) => {
                let second = self.explorer.last_file_click.take().is_some_and(|(prev, at)| {
                    prev == path && at.elapsed() <= Duration::from_millis(450)
                });
                if second && self.explorer.preview_path.as_ref() == Some(&path) {
                    self.open_file_mode(path, None, true);
                } else {
                    if self.explorer.rows().iter().any(|(e, _)| e.path == path && e.kind == crate::explorer::Kind::File) {
                        self.explorer.last_file_click = Some((path.clone(), Instant::now()));
                    }
                    self.open_file_preview(path);
                }
            }
            Hit::FileRefresh => self.explorer.load(self.explorer.root.clone(), &self.out),
            Hit::FileClosePreview => self.explorer.close_preview(),
            Hit::FileCopyContents(path) => self.copy_file_contents(path),
            Hit::FileOptions(path) => {
                let paste_dir = matches!(self.view, View::Files).then(|| self.paste_dir(Some(&path)));
                self.file_menu = Some(FileMenu { room: None, path, line: None, paste_dir, x: col, y: row, sel: 0 });
            }
            Hit::FilePdfPage(delta) if matches!(self.view, View::Files) => self.explorer.pdf_page(delta, &self.out),
            Hit::FilePdfPage(delta) if matches!(self.view, View::File) => self.side_file_pdf_page(delta),
            Hit::FilePdfZoom(delta) if matches!(self.view, View::File) => self.side_file_zoom(delta),
            Hit::FilePdfInstall if matches!(self.view, View::Files) => self.explorer.install_pdf_engine(&self.out),
            Hit::FilePdfInstall if matches!(self.view, View::File) => self.side_file_install_pdf(),
            Hit::FileVideoToggle if matches!(self.view, View::Files | View::File) => {
                let play = if matches!(self.view, View::File) {
                    self.side_file.as_mut().and_then(SideFile::video_mut)
                } else {
                    self.explorer.video_mut()
                };
                if let Some(play) = play {
                    play.toggle_pause();
                }
            }
            Hit::FileVideoLoop if matches!(self.view, View::Files | View::File) => {
                let play = if matches!(self.view, View::File) {
                    self.side_file.as_mut().and_then(SideFile::video_mut)
                } else {
                    self.explorer.video_mut()
                };
                if let Some(play) = play {
                    play.toggle_loop();
                }
            }
            Hit::FileVideoSeek { x, w, duration } if matches!(self.view, View::Files | View::File) => {
                let play = if matches!(self.view, View::File) {
                    self.side_file.as_mut().and_then(SideFile::video_mut)
                } else {
                    self.explorer.video_mut()
                };
                if let Some(play) = play {
                    let frac = (f64::from(col.saturating_sub(x)) / f64::from(w.saturating_sub(1).max(1))).clamp(0.0, 1.0);
                    play.seek_to(frac * duration);
                }
            }
            Hit::FilePdfPage(_) | Hit::FilePdfZoom(_) | Hit::FilePdfInstall | Hit::FileVideoToggle | Hit::FileVideoLoop | Hit::FileVideoSeek { .. } => {}
            Hit::ChatLink { room, block, line, width, col: span_col } => {
                self.open_chat_link(room, block, line, width, span_col);
            }
            Hit::ChatFile { room, text } => self.open_chat_file(room, &text),
            Hit::FileSideOpen(path) => self.open_file_side(path, None),
            Hit::FileSideOpenFull(path) => self.open_file_mode(path, None, true),
            Hit::FileSideToggleRaw => {
                if let Some(sf) = &mut self.side_file {
                    if let Some(csv) = &mut sf.csv {
                        csv.editing = None;
                        csv.confirm_del = None;
                    }
                    sf.edit = None;
                    sf.dirty = false;
                    sf.discard_armed = false;
                    sf.raw_mode = !sf.raw_mode;
                    sf.focus = true;
                }
            }
            Hit::FileSideToggleWrap => {
                if let Some(sf) = &mut self.side_file {
                    sf.csv_wrap = !sf.csv_wrap;
                    sf.focus = true;
                }
            }
            Hit::FileSideToggleFull => {
                if let Some(sf) = &mut self.side_file {
                    sf.full = !sf.full;
                    sf.focus = true;
                    if sf.full {
                        self.replace_workspace_view(View::File);
                    } else {
                        self.view = View::File;
                        self.note_dock(DockTab::File);
                    }
                }
            }
            Hit::FileSideClose => {
                if self.side_file.as_ref().is_some_and(|sf| sf.dirty || sf.is_editing()) {
                    self.say("Save or cancel your edit before closing the file");
                    return;
                }
                let from_files = self.side_file.as_ref().is_some_and(|sf| sf.from_files);
                self.side_file = None;
                self.dock_tabs.retain(|t| *t != DockTab::File);
                if matches!(self.view, View::File) {
                    if from_files { self.open_files(); } else { self.view = View::Chat; }
                }
            }
            Hit::FileSideEdit => self.side_file_enter_edit(),
            Hit::FileSideSave => {
                if self.side_file.as_ref().is_some_and(|sf| sf.edit.is_some()) {
                    self.side_file_save_text();
                } else {
                    self.side_file_csv_commit(0);
                }
            }
            Hit::FileSideCancelEdit => {
                if let Some(sf) = &mut self.side_file {
                    if let Some(csv) = &mut sf.csv {
                        csv.editing = None;
                    }
                    sf.edit = None;
                    sf.dirty = false;
                    sf.discard_armed = false;
                }
            }
            Hit::FileSideAddRow => self.side_file_add_row(),
            Hit::FileSideDelRow => self.side_file_del_row(),
            Hit::FileSideExternal => {
                if let Some(path) = self.side_file.as_ref().map(|sf| sf.path.clone()) {
                    self.open_external_path(&path);
                }
            }
            Hit::FileAct(k) => self.file_act(k),
            Hit::FileSideCsvCell { row: r, col: c } => {
                let commit_prev = self.side_file.as_ref().is_some_and(|sf| {
                    sf.csv.as_ref().and_then(|csv| csv.editing.as_ref()).is_some_and(|ed| ed.row != r || ed.col != c)
                });
                if commit_prev {
                    self.side_file_csv_commit(0);
                }
                let enter_edit = self.side_file.as_ref().is_some_and(|sf| {
                    sf.csv.as_ref().is_some_and(|csv| csv.sel_row == r && csv.sel_col == c && csv.editing.is_none())
                });
                if let Some(sf) = &mut self.side_file {
                    sf.focus = true;
                    if let Some(csv) = &mut sf.csv {
                        csv.confirm_del = None;
                        csv.sel_row = r.min(csv.sheet.rows.len().saturating_sub(1));
                        csv.sel_col = c.min(csv.sheet.col_count().saturating_sub(1));
                    }
                }
                if enter_edit {
                    self.side_file_enter_edit();
                }
            }
            Hit::FileSideTextClick { row: ln, offset, col: cx } => {
                if let Some(sf) = &mut self.side_file {
                    sf.focus = true;
                    if let Some(edit) = &mut sf.edit && !edit.lines.is_empty() {
                        let r = ln.min(edit.lines.len() - 1);
                        let target_col = col.saturating_sub(cx);
                        let mut w = 0u16;
                        let tail = edit.lines[r].get(offset..).unwrap_or("");
                        let mut byte_at = edit.lines[r].len();
                        for (bi, ch) in tail.char_indices() {
                            if w >= target_col {
                                byte_at = offset + bi;
                                break;
                            }
                            w += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0) as u16;
                        }
                        edit.row = r;
                        edit.col = byte_at;
                    }
                }
            }
            Hit::FileSideFocus => {
                if let Some(sf) = &mut self.side_file {
                    sf.focus = true;
                }
            }
            Hit::Doc(k) => {
                if let View::Docs { sel, .. } = &mut self.view {
                    *sel = k;
                }
                if let Some(e) = self.docs.entries.as_ref().and_then(|l| l.get(k)) {
                    let path = e.path.clone();
                    self.open_doc(path, None);
                }
            }
            Hit::TodoDel(id) => self.delete_todo(id),
            Hit::DocBar { y, h, max } => {
                self.doc_bar = Some((y, h, max));
                self.doc_bar_to(y, h, max, row);
            }
            Hit::DocExternal => {
                if let Some(o) = &self.docs.open {
                    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                    let ok = std::process::Command::new(opener)
                        .arg(&o.path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .is_ok();
                    let name = o.rel.rsplit('/').next().unwrap_or(&o.rel).to_string();
                    self.say(if ok { format!("opened {name} in its app") } else { format!("couldn't open {name}: no {opener}") });
                }
            }
            Hit::Range(k) => {
                if let View::Usage { range, scroll, .. } = &mut self.view {
                    *range = k;
                    *scroll = 0;
                }
            }
            Hit::Unattach(k) => {
                if k < self.attach.len() {
                    self.attach.remove(k);
                }
            }
            Hit::PreviewImage(path) => self.open_image_popup(&path),
            Hit::CloseImagePopup => self.image_popup = None,
            Hit::CloseVideo => {
                self.video = None;
                self.video_area = None;
            }
            Hit::PopupVideoToggle => {
                if let Some(play) = self.video.as_mut() {
                    play.toggle_pause();
                }
            }
            Hit::PopupVideoLoop => {
                if let Some(play) = self.video.as_mut() {
                    play.toggle_loop();
                }
            }
            Hit::PopupVideoSeek { x, w, duration } => {
                if let Some(play) = self.video.as_mut() {
                    let frac = (f64::from(col.saturating_sub(x)) / f64::from(w.saturating_sub(1).max(1))).clamp(0.0, 1.0);
                    play.seek_to(frac * duration);
                }
            }
            Hit::Unqueue(i) => {
                if let Some((text, images)) = self.threads.get_mut(i).and_then(|t| t.queue.pop()) {
                    self.set_focus(i);
                    if !self.input.is_empty() {
                        self.input.push('\n');
                    }
                    self.input.push_str(&text);
                    self.cursor = self.input.len();
                    self.attach.extend(images);
                    self.say("unqueued; edit it, enter sends");
                }
            }
            Hit::TodoBox => {
                self.todo_box = true;
                self.todo_cur = self.todo_cur.min(self.todo_input.len());
            }
            Hit::TodoEdit(id) => self.begin_todo_edit(id),
            Hit::TodoEditSel => {
                let id = {
                    let rows = self.todo_rows();
                    match &self.view {
                        View::Todo { sel, .. } => rows.get(*sel).map(|&k| self.todos[k].id),
                        _ => None,
                    }
                };
                if let Some(id) = id {
                    self.begin_todo_edit(id);
                }
            }
            Hit::RefreshChanges => {
                if let View::Diff { tid, .. } = self.view {
                    self.refresh_live(tid);
                }
            }
            Hit::DiffFile(k) => self.diff_file_preview(k),
            Hit::DiffClosePreview => self.diff_close_preview(),
            Hit::DiffIndex { tid, mode, path } => {
                if let View::Diff { tid: active, mode: view, text, .. } = &self.view
                    && *active == tid && *view == mode
                    && let Some(target) = diff_targets(text).into_iter().find(|t| t.kind == DiffKind::File && t.path == path)
                {
                    if mode == DiffMode::Staged {
                        self.unstage_diff_target(tid, target);
                    } else {
                        self.stage_diff_target(tid, target);
                    }
                }
            }
            Hit::DiffSel(k) => {
                if let View::Diff { sel, confirm, .. } = &mut self.view {
                    *sel = k;
                    *confirm = false;
                }
            }
            Hit::DiffMode(m) => self.diff_set_mode(m),
            Hit::DiffCycleMode => self.diff_cycle_mode(),
            Hit::DiffNav => {
                if let View::Diff { nav, confirm, .. } = &mut self.view {
                    *nav = !*nav;
                    *confirm = false;
                }
            }
            Hit::DiffStage => self.diff_stage(),
            Hit::DiffUnstage => self.diff_unstage(),
            Hit::DiffDiscard => self.diff_discard(),
            Hit::DiffCancel => {
                if let View::Diff { confirm, .. } = &mut self.view {
                    if *confirm {
                        *confirm = false;
                        self.say("discard cancelled");
                    }
                }
            }
            Hit::DiffQuote => self.diff_quote(),
            Hit::WorktreeSel(k) => {
                if let View::Worktrees { sel, confirm_merge, confirm_remove, .. } = &mut self.view {
                    *sel = k;
                    *confirm_merge = None;
                    *confirm_remove = None;
                }
            }
            Hit::WorktreeFocus(k) => {
                if let View::Worktrees { sel, confirm_merge, confirm_remove, .. } = &mut self.view {
                    *sel = k;
                    *confirm_merge = None;
                    *confirm_remove = None;
                }
                self.worktree_focus(k);
            }
            Hit::WorktreeMerge(k, confirmed) => {
                if let View::Worktrees { sel, .. } = &mut self.view {
                    *sel = k;
                }
                self.worktree_merge(k, confirmed);
            }
            Hit::WorktreeRemove(k, confirmed) => {
                if let View::Worktrees { sel, .. } = &mut self.view {
                    *sel = k;
                }
                self.worktree_remove(k, confirmed);
            }
            Hit::WorktreeCancelConfirm => {
                if let View::Worktrees { confirm_merge, confirm_remove, .. } = &mut self.view {
                    *confirm_merge = None;
                    *confirm_remove = None;
                }
            }
            Hit::WorktreePruneOrphaned => self.worktree_prune_orphaned(),
            Hit::WorktreeRefresh => self.refresh_worktrees(),
            Hit::GraphSelect(idx) => self.select_graph_commit(idx, true),
            Hit::GraphRef(_) => {}
            Hit::GraphToggleDetail => {
                let open = if let View::GitGraph(st) = &mut self.view {
                    st.detail_open = !st.detail_open;
                    st.detail_open
                } else {
                    false
                };
                if open {
                    self.load_graph_detail();
                }
            }
            Hit::GraphToggleBranches => {
                self.branches_dropdown = None;
                self.branch_menu = None;
                if let View::GitGraph(st) = &mut self.view {
                    st.all_branches = !st.all_branches;
                    st.sel = 0;
                    st.list_scroll = 0;
                }
                self.refresh_git_graph();
            }
            Hit::GraphBranchesMenu => {
                self.branch_menu = None;
                if self.branches_dropdown.is_some() {
                    self.branches_dropdown = None;
                } else if matches!(self.view, View::GitGraph(_)) {
                    let anchor = self.hits.iter().rev().find_map(|(r, h)| {
                        matches!(h, Hit::GraphBranchesMenu).then_some((r.x, r.bottom()))
                    }).unwrap_or((col, row + 1));
                    self.branches_dropdown = Some(BranchesDropdown {
                        x: anchor.0,
                        y: anchor.1,
                        sel: 0,
                        scroll: 0,
                        snap: false,
                        area: None,
                    });
                }
            }
            Hit::GraphBranchFilterAll => {
                if let View::GitGraph(st) = &mut self.view {
                    st.all_branches = true;
                    st.hidden_branches.clear();
                    st.sel = 0;
                    st.list_scroll = 0;
                }
                self.refresh_git_graph();
            }
            Hit::GraphBranchFilterCurrent => {
                if let View::GitGraph(st) = &mut self.view {
                    st.all_branches = false;
                    st.sel = 0;
                    st.list_scroll = 0;
                }
                self.refresh_git_graph();
            }
            Hit::GraphBranchFilterToggle(name) => self.toggle_branch_filter(&name),
            Hit::GraphBranchAct(k) => self.branch_menu_act(k),
            Hit::GraphBranchModalOpt(opt) => self.branch_menu_modal_opt(opt),
            Hit::GraphBranchModalConfirm => self.branch_menu_confirm(),
            Hit::GraphBranchModalCancel => self.branch_menu = None,
            Hit::GraphBranchModalCard => {}
            Hit::GraphRefresh => self.refresh_git_graph(),
            Hit::GraphSearch => {
                if let View::GitGraph(st) = &mut self.view {
                    st.searching = !st.searching;
                }
            }
            Hit::GraphFile(idx) => {
                if let View::GitGraph(st) = &mut self.view {
                    st.file_sel = idx;
                    st.focus = GraphFocus::Files;
                    st.diff_scroll = 0;
                }
            }
            Hit::GraphJumpHash(hash) => {
                let found = if let View::GitGraph(st) = &mut self.view {
                    st.query.clear();
                    st.commits.iter().position(|c| c.hash == hash)
                } else {
                    None
                };
                if let Some(idx) = found {
                    self.select_graph_commit(idx, true);
                }
            }
            Hit::GraphCopyHash => {
                let copied = if let View::GitGraph(st) = &self.view {
                    st.detail.as_ref().filter(|d| !d.hash.is_empty()).map(|d| d.hash.clone())
                } else {
                    None
                };
                if let Some(hash) = copied {
                    copy_text(&hash);
                    let short: String = hash.chars().take(7).collect();
                    self.say(format!("copied {short}"));
                }
            }
            Hit::Update => self.start_update(false),
            Hit::Bottom(room) => {
                if let Some(t) = self.threads.get_mut(room) {
                    t.scroll = 0;
                }
            }
            Hit::Bar { room, y, h, max } => {
                self.drag = Some((room, y, h, max));
                self.bar_to(room, y, h, max, row);
            }
            Hit::Answer(room, c) => {
                if c == '\u{1b}' {
                    // "later" only matters where keys would be captured.
                    self.deferred |= room == self.focus;
                } else if room == self.focus {
                    self.answer(c);
                } else {
                    // Answer the pane that asked without taking the user's typing away.
                    let back = self.focus;
                    let view = std::mem::replace(&mut self.view, View::Chat);
                    let deferred = self.deferred;
                    self.set_focus(room);
                    self.answer(c);
                    if back < self.threads.len() {
                        self.set_focus(back);
                    }
                    self.view = view;
                    self.deferred = deferred;
                }
            }
            Hit::Composer { room, x, y } => {
                if let Some(sf) = &mut self.side_file {
                    sf.focus = false;
                }
                if let View::Diff { nav, confirm, .. } = &mut self.view {
                    *nav = false;
                    *confirm = false;
                }
                if self.launcher {
                    self.launcher_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                }
                if let Some(r) = room.filter(|&r| r != self.focus) {
                    self.set_focus(r);
                }
                // One visual line per input line is the common case; wrapped
                // input just goes to the end of the clicked line.
                let line = (row.saturating_sub(y)) as usize;
                let col = col.saturating_sub(x) as usize;
                let mut start = 0;
                for (k, l) in self.input.split('\n').enumerate() {
                    if k == line {
                        let mut w = 0;
                        let mut at = l.len();
                        for (i, ch) in l.char_indices() {
                            if w >= col {
                                at = i;
                                break;
                            }
                            w += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                        }
                        self.cursor = start + at;
                        return;
                    }
                    start += l.len() + 1;
                }
                self.cursor = self.input.len();
            }
        }
    }

    fn copy_last(&mut self) {
        let Some(text) = self.focused().and_then(|t| {
            t.blocks.iter().rev().find_map(|b| match b {
                Block::Assistant(s) => Some(s.clone()),
                _ => None,
            })
        }) else {
            self.say("nothing to copy yet");
            return;
        };
        copy_text(&text);
        self.say(format!("copied reply ({} chars); shift-drag also selects text", text.chars().count()));
    }

    fn clear_selection(&mut self) {
        self.sel_anchor = None;
        self.sel_at = None;
        self.sel_bounds = None;
        self.sel_moved = false;
        self.pending_click = None;
    }

    fn copy_key(&mut self, k: KeyEvent) -> bool {
        let c = matches!(k.code, KeyCode::Char('c') | KeyCode::Char('C'));
        if !c {
            return false;
        }
        let cmd = k.modifiers.contains(KeyModifiers::SUPER);
        let ctrl_shift = k.modifiers.contains(KeyModifiers::CONTROL) && k.modifiers.contains(KeyModifiers::SHIFT);
        if !(cmd || ctrl_shift) {
            return false;
        }
        if self.copy_selection() {
            return true;
        }
        if matches!(self.view, View::File)
            && let Some(sf) = &self.side_file
            && !sf.raw_mode
            && let Some(csv) = &sf.csv
        {
            let text = if let Some(ed) = &csv.editing {
                ed.text.as_str()
            } else {
                csv.sheet.rows.get(csv.sel_row).and_then(|r| r.get(csv.sel_col)).map_or("", String::as_str)
            };
            copy_text(text);
            if text.is_empty() {
                self.say("copied empty cell");
            } else {
                self.say(format!("copied {} chars", text.chars().count()));
            }
            return true;
        }
        false
    }

    fn copy_selection(&mut self) -> bool {
        let (Some(a), Some(b)) = (self.sel_anchor, self.sel_at) else { return false };
        let text = selection_text(&self.screen, a, b, self.sel_bounds);
        if text.is_empty() {
            return false;
        }
        copy_text(&text);
        self.say(format!("copied {} chars", text.chars().count()));
        true
    }

    pub fn default_kind(&self) -> Kind {
        Kind::all().into_iter().find(|k| provider::which(k.name())).unwrap_or(Kind::Claude)
    }

    fn parse_kind(&self, s: &str) -> Option<Kind> {
        Kind::parse(s)
            .or_else(|| self.agents.get(s).map(|cmd| Kind::Acp { name: s.to_string(), cmd: cmd.clone() }))
            .or_else(|| provider::preset(s))
    }

    pub fn refresh_prompts(&mut self) {
        let dir = self.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| self.cwd.clone());
        self.prompts = crate::prompts::discover(&dir);
    }

    fn run_custom_prompt(&mut self, cmd: &str, args: &str) -> bool {
        self.refresh_prompts();
        let key = crate::prompts::sanitize_name(cmd).unwrap_or_else(|| cmd.to_lowercase());
        let Some(prompt) = self.prompts.iter().find(|p| p.name == key).cloned() else {
            return false;
        };
        let expanded = prompt.expand(args);
        if expanded.trim().is_empty() {
            self.say(format!("/{}: prompt is empty", prompt.name));
            return true;
        }
        self.welcome = false;
        self.view = View::Chat;
        if self.threads.is_empty() {
            let kind = match prompt.agent.as_deref() {
                Some(a) => match self.parse_kind(a) {
                    Some(k) => k,
                    None => {
                        self.say(format!("no agent called {a}"));
                        return true;
                    }
                },
                None => self.default_kind(),
            };
            self.new_thread(kind, prompt.model.clone(), false, false, None);
        } else {
            let i = self.focus;
            self.ensure_loaded(i);
            if self.threads[i].meta.lane.is_some() {
                self.say("a subagent is read-only; ctrl-l back to its room");
                return true;
            }
            if self.comparisons.contains_key(&self.threads[i].meta.id) {
                self.say("Comparison running · stop it to send a new message");
                return true;
            }
            let empty = self.threads[i].blocks.is_empty()
                && !self.threads[i].busy
                && !self.threads[i].starting
                && self.threads[i].meta.session.is_none();
            if empty && (prompt.agent.is_some() || prompt.model.is_some()) {
                let target_kind = match prompt.agent.as_deref() {
                    Some(a) => match self.parse_kind(a) {
                        Some(k) => Some(k),
                        None => {
                            self.say(format!("no agent called {a}"));
                            return true;
                        }
                    },
                    None => None,
                };
                let t = &mut self.threads[i];
                let mut changed = false;
                if let Some(kind) = target_kind {
                    if t.meta.kind != kind {
                        t.meta.kind = kind;
                        t.meta.model = prompt.model.clone();
                        t.meta.effort = None;
                        t.meta.title = format!("new {}", t.meta.kind.name());
                        t.models.clear();
                        t.ctx = None;
                        changed = true;
                    }
                }
                if let Some(m) = &prompt.model {
                    if t.meta.model.as_ref() != Some(m) {
                        t.meta.model = Some(m.clone());
                        changed = true;
                    }
                }
                if changed {
                    t.generation += 1;
                    t.tx = None;
                    t.starting = false;
                    self.save(i);
                }
            }
        }
        self.deliver_prompt(self.focus, expanded);
        true
    }

    fn show_help(&mut self) {
        let mut help: Vec<String> = menu::COMMANDS
            .iter()
            .map(|(n, _, a, d)| format!("/{n}{}{a}; {d}", if a.is_empty() { "" } else { " " }))
            .collect();
        for p in &self.prompts {
            if is_builtin_slash(&p.name) {
                continue;
            }
            let arg = if p.has_placeholder() { " <args>" } else { "" };
            let desc = if p.description.is_empty() {
                p.scope.label().to_string()
            } else {
                format!("{} ({})", p.description, p.scope.label())
            };
            help.push(format!("/{}{arg}; {desc}", p.name));
        }
        help.push("ctrl-k everything · ctrl-p models · ctrl-f search · tab next room · enter send · alt-enter newline · \
            ctrl-c stop · ctrl-y copy reply · ctrl-\\ open beside · ctrl-o other side · ctrl-d diff · \
            ctrl-g answer a deferred request · pgup/pgdn dig"
            .into());
        if crate::attachment::NATIVE {
            help.push("ctrl-v paste an image or text · /image opens the file picker · drag image files to attach them".into());
        }
        help.push("⌘N new room · ⌘W archive room · ⌘E archived rooms · ⌘B sidebar · ⌘\\ side panel · \
            ⌘D changes · ⌘K everything · ⌘1–9 jump to a room · ⌘[ ⌘] previous/next · right-click a room for more"
            .into());
        let help = help.join("\n");
        match self.threads.get_mut(self.focus) {
            Some(t) => t.push(Block::Notice(help)),
            None => self.say("/new claude · /new codex · /new agy · /new opencode"),
        }
    }

    fn slash(&mut self, line: &str) {
        let trimmed = line.trim_start();
        let mut parts = trimmed.split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        let rest = trimmed[cmd.len()..].trim().to_string();
        match menu::command(cmd).unwrap_or(cmd) {
            "agent" => self.standing_cmd(&args),
            "connect" => self.connect_cmd(&args),
            "research" => self.start_research(&rest),
            "account" => self.account_cmd(&args),
            "folder" => match rest.as_str() {
                "" => self.open_folders(Folders::List),
                "new" => self.open_folders(Folders::New),
                "move" => match self.threads.get(self.root_of(self.focus)) {
                    Some(t) => self.open_folders(Folders::Move(t.meta.id)),
                    None => self.say("open a chat first"),
                },
                _ => self.say("use /folder, /folder new, or /folder move"),
            },
            "new" => {
                let mut kind = None;
                let (mut wt, mut bili, mut model) = (false, false, None);
                for a in &args {
                    match *a {
                        "wt" | "worktree" => wt = true,
                        "bili" => bili = true,
                        _ => match self.parse_kind(a) {
                            Some(k) if kind.is_none() => kind = Some(k),
                            _ => model = Some(a.to_string()),
                        },
                    }
                }
                let kind = kind.unwrap_or_else(|| self.default_kind());
                self.new_thread(kind, model, wt, bili, None);
            }
            "model" => {
                let Some(m) = args.first() else {
                    self.open_menu(MenuKind::Model);
                    return;
                };
                let effort = args.get(1).map(|e| e.to_string());
                match self.focused().map(|t| t.meta.kind.name().to_string()) {
                    Some(agent) => self.use_model(&agent, m, effort),
                    None => self.say("no room yet; /new an agent first, or ctrl-p to pick one"),
                }
            }
            "effort" => self.effort_cmd(&args),
            "bili" => {
                let on = args.first().map(|a| *a != "off").unwrap_or(true);
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.meta.bili = on;
                    t.tx = None; // restart lazily on next prompt, resuming the session
                    t.busy = false;
                    let msg = if on {
                        "billion-context on; the agent restarts through bili on your next message"
                    } else {
                        "billion-context off; next message talks to the provider directly"
                    };
                    t.push(Block::Notice(msg.into()));
                    self.save(self.focus);
                }
            }
            "side" | "fork" => {
                let fork = cmd.trim_start_matches('/') == "fork" || menu::command(cmd) == Some("fork");
                let (with, title) = self.side_args(&args);
                let title = title.trim().to_string();
                self.open_lane(fork, with, (!title.is_empty()).then_some(title));
            }
            "handoff" => {
                let Some(k) = args.first().and_then(|a| self.parse_kind(a)) else {
                    self.say("usage: /handoff <claude|codex|agy|opencode|…> [note]");
                    return;
                };
                let Some(src) = self.focused() else { return };
                let note = args[1..].join(" ");
                let from = src.meta.kind.name().to_string();
                let cwd = src.meta.cwd.clone();
                let folder = self.threads[self.root_of(self.focus)].meta.folder;
                let tail = transcript(src, 4_000);
                // The whole transcript goes in a file the new agent reads;
                // only the recent tail is pasted, so a long room can't blow
                // the target's context in one message.
                let file = self.export(false);
                let i = self.new_thread_with(k, None, None, false, false, Some(cwd), folder);
                self.threads[i].meta.title = format!("← {from}: {}", if note.is_empty() { "continue" } else { &note });
                let full = file.map(|p| format!("The full transcript is in {}; read it first.\n\n", p.display())).unwrap_or_default();
                let prompt = format!(
                    "You are taking over a coding session from another agent ({from}). {full}Most recent part:\n\n{tail}\n\n{}",
                    if note.is_empty() { "Continue from where it left off.".to_string() } else { note }
                );
                self.send_prompt(i, prompt, Vec::new());
            }
            "diff" => self.open_diff(),
            "files" => self.open_files(),
            "rail" => {
                self.rail_all = !self.rail_all;
                let r = self.root_of(self.focus);
                let id = self.threads[r].meta.id;
                self.refresh_live(id);
            }
            "file" if !rest.is_empty() => {
                let r = self.root_of(self.focus);
                let turn = self.threads[r].base.is_some() && !self.rail_all;
                self.diff_jump = Some(rest.to_string());
                self.show_diff(Some(if turn { DiffMode::Turn } else { DiffMode::All }));
            }
            "cost" => self.open_usage(),
            "welcome" => self.click(Hit::NewMenu, 0, 0),
            "todo" => match rest.strip_prefix("add ") {
                Some(t) => self.add_todo(t),
                None if rest.is_empty() => self.open_todo(),
                None => self.add_todo(&rest),
            },
            "remind" => self.remind(&rest),
            "evolve" => self.evolve_cmd(&rest),
            "memory" => self.memory_cmd(&rest),
            "skills" => self.skills_cmd(&rest),
            "loop" => self.start_drive(&rest, true),
            "goal" => self.start_drive(&rest, false),
            "drive" => self.drive_cmd(&rest),
            "delegate" => self.toggle_delegate(),
            "orchestrate" | "orch" => self.toggle_orchestrate(),
            "python" | "py" => self.toggle_python(),
            "octopus" => self.octopus_cmd(&rest),
            "native" => self.toggle_native(),
            "auto" => {
                let on = !self.auto_of(self.focus);
                self.set_auto(self.focus, on);
            }
            "import" => self.find_imports(),
            "export" => {
                let json = args.first().is_some_and(|a| *a == "json");
                if let Some(p) = self.export(json) {
                    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    self.say(format!("saved {name}  ·  {}", p.parent().map(|d| d.display().to_string()).unwrap_or_default()));
                }
            }
            "image" if rest.is_empty() && crate::attachment::NATIVE => self.request_attachment(false),
            "image" => {
                let paths = image_paths(&rest);
                if paths.is_empty() {
                    self.say("usage: /image <path.png|jpg|gif|webp>; or drag the file into the terminal");
                } else {
                    self.attach_files(paths);
                }
            }
            "split" => self.pair_room(),
            "open" => {
                if !self.launcher {
                    self.toggle_panel();
                }
            }
            "copy" => self.copy_last(),
            "commit" => {
                if rest.is_empty() {
                    self.say("usage: /commit <message>");
                    return;
                }
                self.git_job(move |d| git::commit(d, &rest));
            }
            "push" => self.git_job(git::push),
            "pr" => self.git_job(|d| git::push(d).and_then(|_| git::pr(d))),
            "stop" => self.ctrl_c(),
            "rename" => {
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.meta.title = rest;
                    t.renamed = true;
                    self.save(self.focus);
                }
            }
            "close" => {
                if !self.threads.is_empty() {
                    self.remove_room(self.focus, true);
                }
            }
            "delete" => {
                if !self.threads.is_empty() {
                    self.remove_room(self.focus, false);
                }
            }
            "archived" => self.open_archived(),
            "search" => self.open_search((!rest.is_empty()).then_some(rest.as_str())),
            "worktrees" => self.open_worktrees(),
            "graph" | "gitgraph" => self.open_git_graph(),
            "night" => self.pal = Pal::night(),
            "day" => self.pal = Pal::day(),
            "scene" => {
                let arg = rest.as_str();
                let list = crate::scene::names().collect::<Vec<_>>().join(", ");
                if arg.is_empty() {
                    self.set_scene(!self.scenery, self.scene_pin);
                    if self.scenery && self.weather_sync() && self.weather.is_none() {
                        self.refresh_weather(false);
                    }
                    self.say(if self.scenery { "landscape on" } else { "landscape off" });
                } else if arg == "on" {
                    self.set_scene(true, self.scene_pin);
                    if self.weather_sync() && self.weather.is_none() {
                        self.refresh_weather(false);
                    }
                    self.say("landscape on");
                } else if arg == "off" {
                    self.set_scene(false, self.scene_pin);
                    self.say("landscape off");
                } else if arg == "weather" || arg.starts_with("weather ") {
                    let loc = arg.strip_prefix("weather").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                    if loc.is_some() && loc != self.weather_loc {
                        self.weather_loc = loc;
                        self.weather = None;
                        self.weather_at = None;
                    }
                    let pin = self.scene_pin.filter(|&v| crate::scene::is_landscape(v));
                    self.set_scene(true, pin);
                    self.refresh_weather(true);
                    if let Some(place) = &self.weather_loc {
                        self.say(format!("syncing weather for {place}…"));
                    } else {
                        self.say("syncing local weather…");
                    }
                } else if arg == "next" {
                    self.tick_look();
                    let next = crate::scene::next_variant(self.look.variant);
                    self.set_scene(true, Some(next));
                    self.say(format!("landscape: {} in every room (/scene mix to vary again)", crate::scene::name(next)));
                } else if arg == "mix" || arg == "auto" {
                    self.set_scene(true, None);
                    self.say("each room gets its own landscape with live local weather");
                } else if let Some(v) = crate::scene::by_name(arg) {
                    self.set_scene(true, Some(v));
                    self.say(format!("landscape: {} in every room (/scene mix to vary again)", crate::scene::name(v)));
                } else {
                    self.say(format!("landscapes: weather, {list}, next, mix, on, off"));
                }
            }
            "video" => {
                if rest.is_empty() {
                    self.video = None;
                    self.video_area = None;
                    self.open_menu(MenuKind::Video);
                } else if rest == "stop" || rest == "off" {
                    self.video = None;
                    self.video_area = None;
                    self.say("stopped");
                } else {
                    self.open_video(&rest);
                }
            }
            "update" => match rest.as_str() {
                "" | "now" => self.start_update(false),
                "preview" | "demo" => self.start_update(true),
                "check" => {
                    self.say(format!("checking releases for kiln v{}…", crate::update::CURRENT_VERSION));
                    self.check_updates_background(true);
                }
                _ => self.say("usage: /update [now|check|preview]"),
            },
            "quit" => self.quit = true,
            "help" => self.show_help(),
            _ => {
                if !self.run_custom_prompt(cmd, &rest) {
                    self.show_help();
                }
            }
        }
        // Invalidate every cached render after a palette switch.
        if cmd == "night" || cmd == "day" {
            self.explorer.preview_layout = None;
            for t in &mut self.threads {
                t.invalidate();
            }
        }
    }
}

fn line_start(s: &str, cur: usize) -> usize {
    s[..cur].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

fn line_end(s: &str, cur: usize) -> usize {
    s[cur..].find('\n').map(|i| cur + i).unwrap_or(s.len())
}

fn bell() {
    use std::io::Write;
    let mut o = std::io::stdout();
    let _ = o.write_all(b"\x07");
    let _ = o.flush();
}

/// Plain-text transcript for handing a session to another agent.
fn transcript(t: &Thread, max: usize) -> String {
    let mut s = String::new();
    for b in &t.blocks {
        match b {
            Block::User(x) => s.push_str(&format!("USER: {x}\n\n")),
            Block::Assistant(x) => s.push_str(&format!("ASSISTANT: {x}\n\n")),
            Block::Tool { title, detail, state, .. } => {
                s.push_str(&format!("[{title}] {detail} ({state:?})\n"));
            }
            Block::Error(x) => s.push_str(&format!("[error] {x}\n")),
            _ => {}
        }
    }
    if s.len() > max {
        let mut cut = s.len() - max;
        while !s.is_char_boundary(cut) {
            cut += 1;
        }
        s = format!("…{}", &s[cut..]);
    }
    s
}

/// Image paths in pasted or typed text. Terminals paste dragged files quoted
/// ('…' or "…") or with backslash-escaped spaces; every token must be an
/// existing image file, otherwise the text is treated as text.
pub fn image_paths(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = s.trim().chars().peekable();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            let p = cur.strip_prefix("file://").unwrap_or(cur).to_string();
            let p = if let Some(rest) = p.strip_prefix("~/") {
                dirs::home_dir().map(|h| h.join(rest).to_string_lossy().into_owned()).unwrap_or(p)
            } else {
                p
            };
            out.push(p);
            cur.clear();
        }
    };
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', None) => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ('\'' | '"', None) => quote = Some(c),
            (q, Some(open)) if q == open => quote = None,
            (c, None) if c.is_whitespace() => flush(&mut cur, &mut out),
            (c, _) => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    let ok = |p: &String| is_image(p) && std::path::Path::new(p).is_file();
    if !out.is_empty() && out.iter().all(ok) {
        out
    } else {
        Vec::new()
    }
}

/// Where the list of attached files starts in a prompt.
const ATTACHED: &str = "\n\nAttached file";

/// A picture the agents take as an image attachment.
pub fn is_image(p: &str) -> bool {
    let l = p.to_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| l.ends_with(e))
}

/// What a terminal pastes when files are dropped on it: one or more paths, quoted
/// or backslash-escaped, maybe `file://` URLs. Some when every one exists, so
/// ordinary pasted text (even text that mentions a path) stays text.
pub fn dropped_paths(s: &str) -> Option<Vec<String>> {
    let s = s.trim();
    if s.is_empty() || s.contains('\n') && !s.lines().all(|l| l.trim().is_empty() || l.trim().starts_with(['/', '~', '\'', '"']) || l.trim().starts_with("file://")) {
        return None;
    }
    if Path::new(s).is_absolute() && Path::new(s).exists() {
        return Some(vec![s.to_string()]);
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = s.chars().peekable();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if !cur.is_empty() {
            let p = cur.strip_prefix("file://").map(percent_decode_path).unwrap_or_else(|| cur.clone());
            let p = match p.strip_prefix("~/") {
                Some(rest) => dirs::home_dir().map(|h| h.join(rest).to_string_lossy().into_owned()).unwrap_or(p),
                None => p,
            };
            out.push(p);
            cur.clear();
        }
    };
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', None) => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ('\'' | '"', None) => quote = Some(c),
            (q, Some(open)) if q == open => quote = None,
            (c, None) if c.is_whitespace() => flush(&mut cur, &mut out),
            (c, _) => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    (!out.is_empty() && out.iter().all(|p| Path::new(p).is_absolute() && Path::new(p).exists())).then_some(out)
}

fn percent_decode_path(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i+1..i+3].iter().all(u8::is_ascii_hexdigit) {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extra ACP agents from ~/.config/kiln/agents.json (or the old tama path):
/// {"name": ["cmd", "arg"]}.
pub(crate) fn load_agents() -> HashMap<String, Vec<String>> {
    // README documents ~/.config/kiln; also accept the platform config dir, the data dir
    // ($KILN_DATA, used by the benchmarks) and the pre-rename tama location.
    let mut paths = vec![crate::store::data_dir().join("agents.json")];
    if let Some(h) = dirs::home_dir() {
        paths.push(h.join(".config/kiln/agents.json"));
        paths.push(h.join(".config/hosh/agents.json"));
    }
    if let Some(d) = dirs::config_dir() {
        paths.push(d.join("kiln/agents.json"));
        paths.push(d.join("hosh/agents.json"));
        paths.push(d.join("tama/agents.json"));
    }
    paths
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

impl Drop for App {
    fn drop(&mut self) {
        for (_, (_, _, cancel)) in self.bash_procs.drain() {
            cancel.cancel();
        }
    }
}

fn merge_search_hits(
    in_memory: &[crate::store::SearchHit],
    db_hits: &[crate::store::SearchHit],
    limit: usize,
) -> Vec<crate::store::SearchHit> {
    let mut seen: HashSet<(ThreadId, usize)> = HashSet::new();
    let mut hits = Vec::new();
    for h in in_memory.iter().chain(db_hits.iter()) {
        if hits.len() >= limit {
            break;
        }
        if seen.insert((h.thread_id, h.seq)) {
            hits.push(h.clone());
        }
    }
    hits
}

fn block_fields(block: &Block) -> (&'static str, &str, &str, &str) {
    match block {
        Block::User(t) => ("user", t, "", ""),
        Block::Image(p) => ("image", p, "", ""),
        Block::Assistant(t) => ("assistant", t, "", ""),
        Block::Thinking(t) => ("thinking", t, "", ""),
        Block::Notice(t) => ("notice", t, "", ""),
        Block::Error(t) => ("error", t, "", ""),
        Block::Tool { title, detail, output, .. } => ("tool", title, detail, output),
    }
}

fn is_builtin_slash(name: &str) -> bool {
    menu::command(name).is_some() || matches!(name, "rail" | "file" | "drive" | "orch" | "py")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompareArgs {
    k: usize,
    mode: crate::harness::Mode,
    verify_cmd: Option<String>,
    task: String,
}

fn default_harness_bundle() -> crate::store::HarnessBundle {
    crate::store::HarnessBundle {
        instructions: "Complete the supplied task accurately.".into(),
        ..Default::default()
    }
}

fn bundle_to_components(b: &crate::store::HarnessBundle) -> crate::harness::Components {
    crate::harness::Components {
        instructions: b.instructions.clone(),
        tool_guidance: b.tool_guidance.clone(),
        guardrails: b.guardrails.clone(),
        subagent_policy: b.subagent_policy.clone(),
        meta_prompt: b.meta_prompt.clone(),
    }
}

fn apply_components_to_bundle(b: &mut crate::store::HarnessBundle, c: crate::harness::Components) {
    b.instructions = c.instructions;
    b.tool_guidance = c.tool_guidance;
    b.guardrails = c.guardrails;
    b.subagent_policy = c.subagent_policy;
    b.meta_prompt = c.meta_prompt;
}

fn parse_k_flag(tok: &str) -> Option<usize> {
    tok.strip_prefix("k=")
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .map(|n| n.clamp(1, 16))
}

fn take_quoted_prefix(s: &str) -> Option<(String, &str)> {
    let trimmed = s.trim_start();
    let quote = trimmed.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in trimmed[quote.len_utf8()..].char_indices() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote == '"' {
            escaped = true;
            continue;
        }
        if ch == quote {
            let rest_idx = quote.len_utf8() + idx + ch.len_utf8();
            return Some((out, trimmed[rest_idx..].trim()));
        }
        out.push(ch);
    }
    None
}

fn parse_compare_options_and_task(
    tokens: &[&str],
    default_mode: crate::harness::Mode,
    default_k: usize,
) -> Result<(usize, crate::harness::Mode, String), String> {
    let mut k = default_k.clamp(1, 16);
    let mut mode = default_mode;
    let mut task_words = Vec::new();
    let mut seen_task = false;
    for &tok in tokens {
        if !seen_task {
            if tok == "parallel" {
                mode = crate::harness::Mode::Parallel;
                continue;
            }
            if tok == "sequential" {
                mode = crate::harness::Mode::Sequential;
                continue;
            }
            if let Some(raw_k) = tok.strip_prefix("k=") {
                let parsed = raw_k
                    .parse::<usize>()
                    .map_err(|_| format!("invalid k value {raw_k:?}; use k=1..16"))?;
                if parsed == 0 {
                    return Err("k must be at least 1".into());
                }
                k = parsed.min(16);
                continue;
            }
        }
        seen_task = true;
        task_words.push(tok);
    }
    Ok((k, mode, task_words.join(" ")))
}

fn parse_compare_args(
    raw: &str,
    default_mode: crate::harness::Mode,
    default_k: usize,
) -> Result<CompareArgs, String> {
    let trimmed = raw.trim();
    let (k, mode, verify_cmd, task) = if let Some((before, after)) = trimmed.split_once("check:") {
        let before = before.trim();
        let after = after.trim();
        let before_tokens: Vec<&str> = before.split_whitespace().collect();
        let (k, mode, before_task) = parse_compare_options_and_task(&before_tokens, default_mode, default_k)?;
        if let Some((cmd, remainder)) = take_quoted_prefix(after) {
            if cmd.trim().is_empty() {
                return Err("check: command cannot be empty".into());
            }
            let rem_tokens: Vec<&str> = remainder.split_whitespace().collect();
            let (k2, mode2, rem_task) = parse_compare_options_and_task(&rem_tokens, mode, k)?;
            let combined_task = [before_task, rem_task]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            (k2, mode2, Some(cmd), combined_task)
        } else if !before_task.is_empty() {
            if after.is_empty() {
                return Err("check: command cannot be empty".into());
            }
            (k, mode, Some(after.to_string()), before_task)
        } else if let Some((cmd, rem)) = after.split_once(" -- ") {
            let cmd = cmd.trim();
            if cmd.is_empty() {
                return Err("check: command cannot be empty".into());
            }
            (k, mode, Some(cmd.to_string()), rem.trim().to_string())
        } else {
            let mut parts = after.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("").trim();
            if cmd.is_empty() {
                return Err("check: command cannot be empty".into());
            }
            let rem = parts.next().unwrap_or("").trim();
            (k, mode, Some(cmd.to_string()), rem.to_string())
        }
    } else {
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let (k, mode, task) = parse_compare_options_and_task(&tokens, default_mode, default_k)?;
        (k, mode, None, task)
    };
    Ok(CompareArgs { k, mode, verify_cmd, task })
}

fn last_user_prompt(t: &Thread) -> Option<String> {
    t.blocks.iter().rev().find_map(|b| match b {
        Block::User(s) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    })
}

fn is_shell_title(title: &str) -> bool {
    matches!(
        title.trim().to_ascii_lowercase().as_str(),
        "bash" | "shell" | "sh" | "run" | "exec" | "command" | "terminal" | "commandexecution"
    )
}

fn shell_events(t: &Thread) -> Vec<(String, bool)> {
    let start = t.blocks.iter().rposition(|b| matches!(b, Block::User(_))).unwrap_or(0);
    let mut out = Vec::new();
    for b in &t.blocks[start..] {
        let Block::Tool { title, detail, state, .. } = b else { continue };
        if !is_shell_title(title) || detail.trim().is_empty() {
            continue;
        }
        let ok = match state {
            ToolState::Ok => true,
            ToolState::Failed => false,
            ToolState::Running => continue,
        };
        out.push((detail.clone(), ok));
    }
    out
}
fn extract_json_map(raw: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    use serde_json::Value;
    let trimmed = raw.trim();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        return Some(map);
    }
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let body = after.strip_prefix("json").unwrap_or(after);
        if let Some(end) = body.rfind("```") {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(body[..end].trim()) {
                return Some(map);
            }
        }
    }
    let open = trimmed.find('{')?;
    let close = trimmed.rfind('}')?;
    if close > open {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&trimmed[open..=close]) {
            return Some(map);
        }
    }
    None
}

fn parse_evolve_proposal(
    raw: &str,
    base: &crate::store::HarnessBundle,
    task: &str,
    expected_rev: i64,
) -> Option<(crate::store::HarnessBundle, String)> {
    let map = extract_json_map(raw)?;
    let adopt = map
        .get("adopt")
        .and_then(|v| v.as_bool())
        .or_else(|| {
            map.get("verdict")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().eq_ignore_ascii_case("ADOPT"))
        })
        .unwrap_or(false);
    if !adopt {
        return None;
    }
    let mut next = base.clone();
    let mut changed = false;
    let update = |dst: &mut String, key: &str, changed: &mut bool| {
        if let Some(val) = map.get(key).and_then(|v| v.as_str()) {
            let t = val.trim();
            if !t.is_empty() && t != dst.trim() {
                *dst = t.to_string();
                *changed = true;
            }
        }
    };
    update(&mut next.instructions, "instructions", &mut changed);
    update(&mut next.tool_guidance, "tool_guidance", &mut changed);
    update(&mut next.guardrails, "guardrails", &mut changed);
    update(&mut next.subagent_policy, "subagent_policy", &mut changed);
    update(&mut next.meta_prompt, "meta_prompt", &mut changed);
    let lesson = map
        .get("lesson")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Refined harness from turn reflection")
        .to_string();
    if !changed {
        return None;
    }
    next.lessons.push(crate::store::LessonEntry {
        revision: expected_rev + 1,
        task: task.to_string(),
        verdict: "ADOPT".into(),
        lesson: lesson.clone(),
        score: None,
        at: crate::todo::now(),
    });
    Some((next, lesson))
}

async fn prepare_isolated_evolve_dir(dir: &Path) -> anyhow::Result<(tempfile::TempDir, PathBuf)> {
    let temp = tempfile::tempdir()?;
    if let Some(root) = crate::git::root(dir) {
        let head = tokio::process::Command::new("git")
            .args(["rev-parse", "--verify", "HEAD^{commit}"])
            .current_dir(&root)
            .output()
            .await;
        if let Ok(out) = head {
            if out.status.success() {
                let commit = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !commit.is_empty() {
                    let checkout = temp.path().join("source");
                    tokio::fs::create_dir(&checkout).await?;
                    let init = tokio::process::Command::new("git")
                        .args(["init", "--quiet"])
                        .current_dir(&checkout)
                        .output()
                        .await;
                    if let (Ok(o1), Some(root_str)) = (init, root.to_str()) {
                        if o1.status.success() {
                            let fetch = tokio::process::Command::new("git")
                                .args(["fetch", "--quiet", "--depth=1", "--no-tags", "--", root_str, &commit])
                                .current_dir(&checkout)
                                .output()
                                .await;
                            if fetch.is_ok_and(|o| o.status.success()) {
                                let co = tokio::process::Command::new("git")
                                    .args(["checkout", "--detach", "--quiet", &commit])
                                    .current_dir(&checkout)
                                    .output()
                                    .await;
                                if co.is_ok_and(|o| o.status.success()) {
                                    let work_dir = match (dir.canonicalize().ok(), root.canonicalize().ok()) {
                                        (Some(d), Some(r)) => d
                                            .strip_prefix(&r)
                                            .ok()
                                            .filter(|sub| !sub.as_os_str().is_empty() && checkout.join(sub).exists())
                                            .map(|sub| checkout.join(sub))
                                            .unwrap_or_else(|| checkout.clone()),
                                        _ => checkout.clone(),
                                    };
                                    return Ok((temp, work_dir));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let path = temp.path().to_path_buf();
    Ok((temp, path))
}

fn evolve_proposal_bullets(
    prev: &crate::store::HarnessBundle,
    next: &crate::store::HarnessBundle,
    lesson: &str,
) -> Vec<String> {
    let mut bullets = Vec::new();
    let lesson_line = provider::one_line(lesson, 140);
    if !lesson_line.is_empty() {
        bullets.push(lesson_line);
    }
    let fields = [
        ("instructions", prev.instructions.as_str(), next.instructions.as_str()),
        ("tool_guidance", prev.tool_guidance.as_str(), next.tool_guidance.as_str()),
        ("guardrails", prev.guardrails.as_str(), next.guardrails.as_str()),
        ("subagent_policy", prev.subagent_policy.as_str(), next.subagent_policy.as_str()),
        ("meta_prompt", prev.meta_prompt.as_str(), next.meta_prompt.as_str()),
    ];
    for (name, old, new) in fields {
        let old_t = old.trim();
        let new_t = new.trim();
        if old_t == new_t {
            continue;
        }
        let summary = if old_t.is_empty() {
            format!("{name}: + {}", provider::one_line(new_t, 90))
        } else if new_t.is_empty() {
            format!("{name}: - {}", provider::one_line(old_t, 90))
        } else {
            format!("{name}: {} -> {}", provider::one_line(old_t, 40), provider::one_line(new_t, 60))
        };
        bullets.push(summary);
    }
    bullets
}

fn finish_tool(admission: Option<crate::kern::Admission>, name: &str, mut r: serde_json::Value, reply: crate::kernel::Reply) {
    if let Some(a) = admission {
        let ok = r.get("error").is_none();
        let output = r.get("text").or_else(|| r.get("error")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        if let Err(e) = crate::kern::settle(&a.home, a.seq, name, &a.hash, ok, &output) {
            if let Some(obj) = r.as_object_mut() {
                obj.insert("kernel".into(), serde_json::Value::String(e));
            }
        }
    }
    let _ = reply.send(r);
}

fn evolve_read_only(name: &str, args: &serde_json::Value) -> bool {
    let action = args["action"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    match name {
        "memory_manage" => matches!(action.as_str(), "read" | "list"),
        "skill_manage" => matches!(action.as_str(), "list" | "read"),
        "octopus" => matches!(action.as_str(), "" | "show"),
        _ => false,
    }
}

fn evolve_preview(name: &str, args: &serde_json::Value) -> String {
    let g = |k: &str| args[k].as_str().unwrap_or("");
    let cut = |s: &str| s.chars().take(1200).collect::<String>();
    let scope = match g("scope").trim() {
        "" => "project",
        s => s,
    };
    let action = g("action");
    match name {
        "memory_manage" => {
            let key = g("key");
            let entry = g("entry");
            if entry.is_empty() {
                format!("[{scope}] {action} {key}").trim().to_string()
            } else {
                format!("[{scope}] {action} {key}\n{}", cut(entry))
            }
        }
        "skill_manage" => {
            let slug = g("name");
            let desc = g("description");
            let old = g("old");
            let new = g("new");
            let content = g("content");
            let mut out = format!("[{scope}] {action} {slug}");
            if !desc.is_empty() {
                out.push_str(&format!("\ndescription: {}", cut(desc)));
            }
            if !old.is_empty() || !new.is_empty() {
                out.push_str(&format!("\n- {}\n+ {}", cut(old), cut(new)));
            } else if !content.is_empty() {
                out.push_str(&format!("\n{}", cut(content)));
            }
            out
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_meta(id: u64, title: &str, parent: Option<u64>, lane: Option<&str>) -> ThreadMeta {
        ThreadMeta {
            id,
            title: title.into(),
            kind: Kind::Claude,
            model: None,
            cwd: PathBuf::from("/tmp"),
            branch: None,
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            prior: 0.0,
            tokens: 0,
            parent,
            lane: lane.map(str::to_string),
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        }
    }

    #[tokio::test]
    async fn octopus_mode_is_opt_in_and_the_board_reaches_the_next_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.slash("octopus");
        assert_eq!(app.flash.as_ref().map(|f| f.0.as_str()), Some("Start a room first"));
        app.threads.push(Thread::new(test_meta(1, "room", None, None), vec![], true));
        app.focus = 0;
        assert_eq!(menu::command("octopus-mode"), Some("octopus"));
        app.slash("octopus-mode");
        assert!(app.threads[0].meta.octopus.on);
        let spec = app.prepare_spec(0);
        let ins = spec.instructions.clone().unwrap();
        assert!(ins.contains("# Octopus mode"), "{ins}");
        assert!(ins.contains("(none)"));
        assert!(spec.link.iter().any(|(k, v)| k == "KILN_OCTOPUS" && v == "1"));
        app.threads[0].meta.auto = true;
        let before = app.threads[0].octopus_gen;
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "add", "kind": "goal", "text": "ship the diff"}), tx);
        let v = rx.await.unwrap();
        assert!(v["text"].as_str().unwrap().contains("ship the diff"), "{v}");
        assert!(app.threads[0].octopus_gen > before);
        let ledger = std::fs::read_to_string(app.kernel_dir(1).join("ledger.jsonl")).unwrap();
        assert_eq!(ledger.lines().filter(|l| l.contains("\"kind\":\"mark\"")).count(), 1, "{ledger}");
        assert!(app.kernel_dir(1).join("interfaces").join("chat").join("descriptor.json").is_file());
        assert!(app.kernel_dir(1).join("goals").join("g1.json").is_file());
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "add", "kind": "trigger", "text": "when the build is green", "detail": "look"}), tx);
        let v = rx.await.unwrap();
        assert!(v["error"].as_str().unwrap_or("").contains("time"), "{v}");
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "add", "kind": "trigger", "text": "on message", "detail": "check the inbox"}), tx);
        let v = rx.await.unwrap();
        assert!(v["text"].as_str().unwrap_or("").contains("check the inbox"), "{v}");
        let trig = std::fs::read_to_string(app.kernel_dir(1).join("triggers").join("t1.json")).unwrap();
        assert!(trig.contains("\"on_message\":true"), "{trig}");
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "add", "kind": "worker", "text": "reviewer", "detail": "read only"}), tx);
        let v = rx.await.unwrap();
        assert!(v["error"].as_str().unwrap_or("").contains("only narrows"), "{v}");
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "add", "kind": "worker", "text": "reviewer", "detail": "read"}), tx);
        let v = rx.await.unwrap();
        assert!(v["text"].as_str().unwrap_or("").contains("w1"), "{v}");
        assert!(std::fs::read_to_string(app.kernel_dir(1).join("workers").join("w1").join("policy.json")).unwrap().contains("read"));
        let refused_hand = app.delegate(&serde_json::json!({"op": "agent_start", "room": 1, "agent": "claude", "task": "look"}));
        assert!(refused_hand["error"].as_str().unwrap_or("").contains("worker"), "{refused_hand}");
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "done", "id": "g1"}), tx);
        let v = rx.await.unwrap();
        assert!(v["error"].as_str().unwrap_or("").contains("verifier"), "{v}");
        assert!(!app.threads[0].meta.octopus.goals[0].done);
        app.slash("octopus ceiling octopus");
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "bash", "room": 1, "command": "echo hi"}), tx);
        let refused = rx.await.unwrap();
        assert!(refused["error"].as_str().unwrap_or("").contains("DeliveryRefused"), "{refused}");
        let home = app.kernel_dir(1);
        std::fs::write(home.join("triggers").join("t9.json"), r#"{"id":"t9","action":"check the inbox","due":1,"fired":false,"on_message":false}"#).unwrap();
        app.threads[0].meta.octopus.triggers.push(crate::octopus::Rec { id: "t9".into(), text: "1s".into(), detail: "check the inbox".into(), done: false });
        app.threads[0].busy = true;
        app.fire_kernel();
        assert!(app.threads[0].queue.iter().any(|(t, _)| t.contains("check the inbox")));
        assert!(app.threads[0].meta.octopus.triggers.iter().any(|t| t.id == "t9" && t.done));
        let fired = std::fs::read_to_string(home.join("triggers").join("t9.json")).unwrap();
        assert!(fired.contains("\"fired\":true"), "{fired}");
        let spec = app.prepare_spec(0);
        assert!(spec.instructions.unwrap().contains("ship the diff"));
        app.slash("octopus off");
        assert!(!app.threads[0].meta.octopus.on);
        assert_eq!(app.threads[0].meta.octopus.goals.len(), 1);
        let spec = app.prepare_spec(0);
        assert!(!spec.instructions.unwrap_or_default().contains("# Octopus mode"));
        app.slash("octopus show");
        assert!(app.threads[0].blocks.iter().any(|b| matches!(b, Block::Notice(t) if t.contains("ship the diff"))));
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.tool_call(&serde_json::json!({"op": "octopus", "room": 1, "action": "show"}), tx);
        let v = rx.await.unwrap();
        assert!(v["error"].as_str().unwrap_or("").contains("off"), "{v}");
    }

    #[test]
    fn handoff_models_resolve_to_the_agents_own_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        let m = |id: &str, label: &str| ModelInfo { id: id.into(), label: label.into(), desc: String::new(), efforts: vec![], default_effort: None };
        app.catalog.insert("claude".into(), vec![m("default", "Default (recommended)"), m("opus", "Opus 5.5"), m("sonnet", "Sonnet 5.5"), m("claude-sonnet-5", "Sonnet 5"), m("claude-opus-4-8", "Opus 4.8")]);
        app.catalog.insert("codex".into(), vec![m("gpt-6.2-sol", "GPT-6.2-Sol"), m("gpt-6-luna", "GPT-6-Luna")]);
        assert_eq!(app.resolve_model(&Kind::Claude, "Sonnet 5.5").unwrap(), "sonnet");
        assert_eq!(app.resolve_model(&Kind::Claude, "claude-sonnet-5-5").unwrap(), "sonnet");
        assert_eq!(app.resolve_model(&Kind::Claude, "sonnet 5").unwrap(), "claude-sonnet-5");
        assert_eq!(app.resolve_model(&Kind::Claude, "opus 4.8").unwrap(), "claude-opus-4-8");
        assert_eq!(app.resolve_model(&Kind::Codex, "gpt 6.2 sol").unwrap(), "gpt-6.2-sol");
        let err = app.resolve_model(&Kind::Codex, "gemini").unwrap_err();
        assert!(err.contains("gpt-6-luna"), "{err}");
        // No list yet: a Claude family and version becomes its id.
        app.catalog.clear();
        assert_eq!(app.resolve_model(&Kind::Claude, "Sonnet 5.5").unwrap(), "claude-sonnet-5-5");
    }

    #[test]
    fn opened_file_tab_belongs_to_its_chat() {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, mut rx) = test_app(dir.path().to_owned());
        for id in [1, 2] {
            app.threads.push(Thread::new(test_meta(id, "room", None, None), vec![Block::User("hello".into())], true));
        }
        let path = dir.path().join("original.txt");
        std::fs::write(&path, "original\n").unwrap();
        app.open_file_side(path.clone(), None);
        app.set_focus(1);
        assert!(app.side_file.is_none());
        assert!(!app.dock_tabs.contains(&DockTab::File));
        assert!(matches!(app.view, View::Chat));

        // A preview that completes after switching still belongs to its original tab.
        while let Ok(msg) = rx.try_recv() {
            app.on_msg(msg);
        }
        let other = dir.path().join("other.txt");
        std::fs::write(&other, "other\n").unwrap();
        app.open_file_mode(other.clone(), None, true);
        app.set_focus(0);
        assert_eq!(app.side_file.as_ref().unwrap().path, path);
        assert!(app.dock_tabs.contains(&DockTab::File));
        app.side_file_enter_edit();
        app.side_file_paste("draft ");
        app.set_focus(1);
        assert_eq!(app.side_file.as_ref().unwrap().path, other);
        app.click(Hit::FileSideClose, 0, 0);
        app.set_focus(0);
        let sf = app.side_file.as_ref().unwrap();
        assert_eq!(sf.edit.as_ref().unwrap().lines, ["draft original"]);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "original\n");
        app.set_focus(1);
        assert!(app.side_file.is_none());
    }

    #[tokio::test]
    async fn files_copy_paste_targets_folder_and_leaves_chat_draft_alone() {
        use crate::file_transfer::Request;
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("read me.bin");
        let folder = root.path().join("dest");
        std::fs::write(&source, [0, 255, 0]).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let (mut app, mut rx) = test_app(root.path().into());
        app.welcome = false;
        app.input = "unsent chat".into();
        app.open_files();
        app.on_msg(rx.recv().await.unwrap());
        app.explorer.selected = Some(source.clone());
        // Inspect shortcut routing without ever changing the user's system clipboard.
        let (requests, mut captured) = tokio::sync::mpsc::unbounded_channel();
        app.file_transfers = Some(requests);
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::SUPER] {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('c'), modifier)));
            assert!(matches!(captured.try_recv(), Ok(Request::Copy(path)) if path == source));
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('v'), modifier)));
            assert!(matches!(captured.try_recv(), Ok(Request::Paste {dir, paths: None, ..}) if dir == root.path()));
        }
        app.file_transfers = None;
        app.explorer.selected = Some(folder.clone());
        app.on_event(Event::Paste(format!("\"{}\"", source.display())));
        app.on_msg(rx.recv().await.unwrap());
        app.on_msg(rx.recv().await.unwrap());
        let copy = folder.join("read me.bin");
        assert_eq!(app.explorer.selected.as_deref(), Some(copy.as_path()));
        assert!(app.explorer.rows().iter().any(|(e, _)| e.path == copy));
        assert_eq!(std::fs::read(copy).unwrap(), [0, 255, 0]);
        assert_eq!(app.input, "unsent chat");
        assert!(matches!(app.view, View::Files));
    }

    #[tokio::test]
    async fn files_double_click_opens_and_returns_to_tree_without_losing_edits() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("notes.txt");
        std::fs::write(&file, "notes").unwrap();
        let (mut app, mut rx) = test_app(root.path().into());
        app.welcome = false;
        app.open_files();
        app.on_msg(rx.recv().await.unwrap());
        app.click(Hit::FileEntry(file.clone()), 1, 1);
        assert!(matches!(app.view, View::Files));
        app.click(Hit::FileEntry(file.clone()), 1, 1);
        assert!(matches!(app.view, View::File));
        while app.side_file.as_ref().unwrap().preview.is_none() {
            app.on_msg(rx.recv().await.unwrap());
        }
        app.side_file_enter_edit();
        app.side_file_paste("my ");
        app.click(Hit::FileSideClose, 0, 0);
        app.open_file_mode(root.path().join("other.txt"), None, true);
        assert_eq!(app.side_file.as_ref().unwrap().path, file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "notes");
        app.click(Hit::FileSideSave, 0, 0);
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(matches!(app.view, View::Files));
        assert_eq!(app.explorer.selected.as_ref(), Some(&file));
        assert!(matches!(app.explorer.preview, Some(Ok(crate::explorer::Preview::Text(ref t))) if t.contents == "my notes"));
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(matches!(app.view, View::File));
        app.click(Hit::FileSideClose, 0, 0);
        assert!(matches!(app.view, View::Files));
    }

    #[test]
    fn reveal_command_targets_finder_on_macos() {
        let p = Path::new("/tmp/sample.pdf");
        let (prog, args) = reveal_command(p);
        if cfg!(target_os = "macos") {
            assert_eq!(prog, "open");
            assert_eq!(args, vec![std::ffi::OsString::from("-R"), std::ffi::OsString::from("/tmp/sample.pdf")]);
        } else {
            assert!(!prog.is_empty() && !args.is_empty());
        }
    }

    fn test_app(cwd: PathBuf) -> (App, tokio::sync::mpsc::UnboundedReceiver<Msg>) {
        let (out, rx) = tokio::sync::mpsc::unbounded_channel();
        let prompts = crate::prompts::discover_in(&crate::prompts::project_dirs(&cwd), &[]);
        let app = App {
            comparisons: HashMap::new(),
            comparison_serial: 0,
            evolve_mode: crate::harness::Mode::Sequential,
            evolve_k: 1,
            evolve_jobs: HashMap::new(),
            evolve_proposals: HashMap::new(),
            idle_after: None,
            pal: Pal::night(),
            threads: Vec::new(),
            focus: 0,
            input: String::new(),
            cursor: 0,
            out,
            sock: None,
            sock_checked: Instant::now(),
            delegs: HashMap::new(),
            next_deleg: 1,
            kernels: HashMap::new(),
            py_wait: HashMap::new(),
            next_py: 1,
            tool_wait: HashMap::new(),
            bash_procs: HashMap::new(),
            bash_routes: HashMap::new(),
            next_proc: 1,
            trusted: Default::default(),
            store: None,
            cwd,
            start: Instant::now(),
            dirty: false,
            quit: false,
            quit_armed: None,
            view: View::Chat,
            parked_diff: Vec::new(),
            parked_graph: Vec::new(),
            deferred: false,
            flash: None,
            next_id: 1,
            agents: HashMap::new(),
            history: Vec::new(),
            hist: None,
            last_step: 0,
            body_h: 20,
            installed: Vec::new(),
            welcome: true,
            sheet_clock: false,
            rail_all: false,
            diff_jump: None,
            diff_list: None,
            diff_list_top: None,
            diff_write: Default::default(),
            connection: None,
            connection_cursor: 0,
            connection_action: 0,
            auth: HashMap::new(),
            login_request: None,
            pending_connection: None,
            auth_serial: 0,
            welcome_at: Instant::now(),
            attach: Vec::new(),
            attachment_room: None,
            clipboard_images: Vec::new(),
            split: None,
            left: None,
            launcher: false,
            panes: Vec::new(),
            rooms: Vec::new(),
            menu: None,
            imports: Vec::new(),
            slash: Menu::new(MenuKind::Slash),
            slash_off: false,
            prompts,
            menu_rows: Vec::new(),
            new_open: false,
            hits: Vec::new(),
            pointer: None,
            scene_pin: None,
            scenery: false,
            weather: None,
            weather_loc: None,
            weather_at: None,
            weather_in_flight: false,
            weather_announce: false,
            look: crate::scene::Look::default(),
            look_at: Instant::now(),
            scene_fade: None,
            video: None,
            split_percent: 50,
            resizing: None,
            drag: None,
            doc_drag: None,
            doc_bar: None,
            glide_at: None,
            discovering: Default::default(),
            hover_since: Instant::now(),
            catalog: HashMap::new(),
            limits: HashMap::new(),
            stars: Vec::new(),
            todos: Vec::new(),
            docs: Docs::default(),
            explorer: Default::default(),
            file_transfers: None,
            side_file: None,
            side_file_serial: 0,
            todo_db: None,
            proj: HashMap::new(),
            ringing: Vec::new(),
            notify: Vec::new(),
            checks: HashMap::new(),
            check_serial: 0,
            cards: Vec::new(),
            replying: None,
            linked: None,
            secret_for: None,
            secret_buf: String::new(),
            entrance_at: None,
            rekindle_at: None,
            side_hidden: false,
            sheet_hidden: true,
            room_menu: None,
            file_menu: None,
            branch_menu: None,
            branches_dropdown: None,
            image_popup: None,
            pdf_drag: None,
            video_area: None,
            video_cache: std::cell::RefCell::new(None),
            dock_keys: false,
            dock_sel: 0,
            dock_details: false,
            side_order: Vec::new(),
            side_list: None,
            side_first: 0,
            side_max: 0,
            side_scroll: None,
            dock_tabs: Vec::new(),
            dock_at: 0,
            todo_input: String::new(),
            todo_cur: 0,
            todo_edit: None,
            todo_box: false,
            todo_caret: None,
            sel_anchor: None,
            sel_at: None,
            sel_bounds: None,
            sel_regions: Vec::new(),
            sel_moved: false,
            pending_click: None,
            screen: Vec::new(),
            folders: Vec::new(),
            archived: Vec::new(),
            last_input: Instant::now(),
            emblem: None,
            glass: Vec::new(),
            hero_card: None,
            motion_ok: false,
            search_cache: SearchCache::default(),
            search_store_epoch: 0,
            update_available: None,
            update_stage: None,
            update_at: None,
            update_preview: false,
            update_dismissed: false,
            update_restart: false,
        };
        (app, rx)
    }

    #[test]
    fn trail_shifts_with_time() {
        let mut t = Trail::new();
        t.add(10, 5.0);
        assert_eq!(t.at(10, 0), 5.0);
        assert_eq!(t.at(12, 2), 5.0);
        assert_eq!(t.at(12, 0), 0.0);
        assert!(t.lit(12, 5));
        assert!(!t.lit(1000, 5));
    }

    #[test]
    fn dragged_paths_unescape() {
        let dir = std::env::temp_dir().join("kiln test dir");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.png");
        std::fs::write(&f, b"x").unwrap();
        let fs = f.to_string_lossy().to_string();
        assert_eq!(image_paths(&fs.replace(' ', "\\ ")), vec![fs.clone()]);
        // Any dropped file or folder counts as a drop; prose and relative words don't.
        let dir = std::env::temp_dir().to_string_lossy().into_owned();
        assert_eq!(dropped_paths(&format!("{} {dir}", fs.replace(' ', "\\ "))), Some(vec![fs.clone(), dir.clone()]));
        assert_eq!(dropped_paths(&fs), Some(vec![fs.clone()]));
        assert_eq!(dropped_paths(&format!("file://{}", fs.replace(' ', "%20"))), Some(vec![fs.clone()]));
        assert_eq!(dropped_paths("file:///tmp/%あ.png"), None);
        assert_eq!(dropped_paths(&format!("'{fs}'\n'{dir}'")), Some(vec![fs.clone(), dir.clone()]));
        assert_eq!(dropped_paths("see the notes"), None);
        assert_eq!(dropped_paths(&format!("look at {fs}")), None);
        assert_eq!(dropped_paths("/no/such/file.pdf"), None);
        assert_eq!(image_paths(&format!("'{fs}'")), vec![fs.clone()]);
        assert!(image_paths("hello world").is_empty());
        assert!(image_paths(&format!("{fs} and text")).is_empty());
    }

    #[tokio::test]
    async fn clipboard_image_follows_its_draft_and_queues_as_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Clipboard image 1.png");
        image::RgbImage::from_pixel(1, 1, image::Rgb([1, 2, 3])).save(&path).unwrap();
        let path = path.to_str().unwrap().to_string();
        let project = tempfile::tempdir().unwrap();
        let (mut app, _) = test_app(project.path().to_path_buf());
        app.welcome = false;
        app.threads.push(Thread::new(test_meta(1, "first room", None, None), vec![], true));
        app.threads.push(Thread::new(test_meta(2, "second room", None, None), vec![], true));
        app.input = "Look at this".into();
        app.cursor = app.input.len();
        app.attachment_room = Some(Some(1));
        app.submit();
        assert_eq!(app.input, "Look at this");
        app.set_focus(1);
        app.on_msg(Msg::Attachment(Ok(crate::attachment::Input::ClipboardImage(dir, path.clone()))));
        assert!(app.attach.is_empty());
        app.set_focus(0);
        assert_eq!(app.input, "Look at this");
        assert_eq!(app.attach, [path.clone()]);
        app.threads[0].busy = true;
        app.submit();
        assert_eq!(app.threads[0].queue, [("Look at this".to_string(), vec![path.clone()])]);
        assert!(Path::new(&path).is_file());
        app.click(Hit::Unqueue(0), 0, 0);
        assert_eq!(app.attach, [path.clone()]);
        app.click(Hit::Unattach(0), 0, 0);
        assert!(app.attach.is_empty());
        assert_eq!(app.input, "Look at this");
        drop(app);
        assert!(!Path::new(&path).exists());
    }

    #[tokio::test]
    async fn steer_lands_in_the_turn_and_enter_still_queues() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.welcome = false;
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut room = Thread::new(test_meta(1, "room", None, None), vec![], true);
        room.tx = Some(cmd_tx);
        room.busy = true;
        room.scroll = 4;
        let since = room.since;
        app.threads.push(room);
        app.focus = 0;

        app.input = "keep the parser".into();
        app.cursor = app.input.len();
        app.click(Hit::Steer(0), 0, 0);
        assert!(app.threads[0].queue.is_empty());
        assert_eq!(app.threads[0].scroll, 4);
        assert_eq!(app.threads[0].since, since);
        assert!(matches!(app.threads[0].blocks.last(), Some(Block::User(s)) if s == "keep the parser"));
        match cmd_rx.try_recv() {
            Ok(Cmd::Steer { text, images }) => {
                assert_eq!(text, "keep the parser");
                assert!(images.is_empty());
            }
            other => panic!("expected Cmd::Steer, got {other:?}"),
        }
        let flash = app.flash.as_ref().map(|f| f.0.as_str()).unwrap_or("");
        assert!(flash.contains("steered"), "{flash}");

        app.input = "after the turn".into();
        app.cursor = app.input.len();
        app.submit();
        assert_eq!(app.threads[0].queue, [("after the turn".into(), vec![])]);
        assert!(cmd_rx.try_recv().is_err());

        app.input = "and the tests".into();
        app.cursor = app.input.len();
        app.plain_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::CONTROL,
        ));
        match cmd_rx.try_recv() {
            Ok(Cmd::Steer { text, .. }) => assert_eq!(text, "and the tests"),
            other => panic!("expected Cmd::Steer, got {other:?}"),
        }
        assert_eq!(app.threads[0].scroll, 4);
        assert_eq!(app.threads[0].since, since);

        app.threads[0].meta.kind = Kind::Agy;
        app.input = "note for later".into();
        app.cursor = app.input.len();
        app.steer();
        assert_eq!(app.threads[0].queue.len(), 1);
        assert_eq!(app.threads[0].queue[0].0, "after the turn");
        match cmd_rx.try_recv() {
            Ok(Cmd::Steer { text, .. }) => assert_eq!(text, "note for later"),
            other => panic!("expected Cmd::Steer, got {other:?}"),
        }
        let flash = app.flash.as_ref().map(|f| f.0.as_str()).unwrap_or("");
        assert!(flash.contains("steered"), "{flash}");
        assert_eq!(app.threads[0].scroll, 4);
        assert_eq!(app.threads[0].since, since);
    }

    #[test]
    fn agy_account_reload_preserves_the_room_and_leaves_other_agents_running() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.sock = Some(tmp.path().join("test.sock"));
        let (agy_tx, agy_rx) = tokio::sync::mpsc::unbounded_channel();
        let (other_tx, other_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut meta = test_meta(1, "Antigravity room", None, None);
        meta.cwd = tmp.path().to_path_buf();
        meta.kind = Kind::Agy;
        meta.session = Some("saved-session".into());
        let mut agy = Thread::new(meta, vec![Block::User("Keep my task".into())], true);
        agy.tx = Some(agy_tx);
        agy.resumable = true;
        agy.busy = true;
        let generation = agy.generation;
        let mut other = Thread::new(test_meta(2, "Other agent", None, None), Vec::new(), true);
        other.tx = Some(other_tx);
        other.busy = true;
        app.threads = vec![agy, other];

        app.slash("account agy reload");
        assert!(app.threads[0].tx.is_some());
        assert!(app.flash.as_ref().unwrap().0.contains("still working"));

        app.threads[0].busy = false;
        app.slash("account agy reload");
        assert!(agy_rx.is_closed());
        assert!(!other_rx.is_closed());
        assert!(app.threads[1].busy);
        assert!(app.threads[0].asleep);
        app.on_msg(Msg::Routed(1, generation, AgentEvent::Notice("stale process".into())));
        assert!(matches!(app.threads[0].blocks.as_slice(), [Block::User(s)] if s == "Keep my task"));
        assert_eq!(app.prepare_spec(0).resume.as_deref(), Some("saved-session"));
    }

    #[test]
    fn resolves_preset_and_custom_login_commands() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let kiro_override = dir.path().join("kiro-cli");
        std::fs::write(&kiro_override, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&kiro_override, std::fs::Permissions::from_mode(0o755)).unwrap();

        let npx_wrapper = dir.path().join("npx");
        std::fs::write(&npx_wrapper, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&npx_wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut agents = HashMap::new();
        agents.insert("kiro".to_string(), vec![kiro_override.to_string_lossy().to_string(), "acp".to_string()]);
        agents.insert(
            "claude".to_string(),
            vec![npx_wrapper.to_string_lossy().to_string(), "-y".to_string(), "pkg".to_string(), "--acp".to_string()],
        );
        agents.insert("github".to_string(), vec![kiro_override.to_string_lossy().to_string()]);

        assert_eq!(
            resolve_login_cmd(&agents, "cursor"),
            Some(("cursor-agent".to_string(), &["login"][..]))
        );
        // Matching binary basename swaps in the configured custom path.
        assert_eq!(
            resolve_login_cmd(&agents, "kiro"),
            Some((kiro_override.to_string_lossy().to_string(), &["login"][..]))
        );
        // Wrapper like `npx` with a different basename must never run `npx auth login`!
        assert_eq!(
            resolve_login_cmd(&agents, "claude"),
            Some(("claude".to_string(), &["auth", "login", "--claudeai"][..]))
        );
        assert_eq!(
            resolve_login_cmd(&agents, "github"),
            Some(("gh".to_string(), &["auth", "login", "--web", "--git-protocol", "https"][..]))
        );
        assert_eq!(resolve_login_cmd(&agents, "qwen"), None);
    }

    #[tokio::test]
    async fn stop_lane_dispatches_cmd_and_marks_lane_stopped() {
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), PathBuf::from("."), msg_tx, None);
        let root_id = app.next_id;
        app.next_id += 1;
        let mut root = Thread::new(
            ThreadMeta {
                id: root_id,
                title: "codex room".into(),
                kind: Kind::Codex,
                model: None,
                cwd: PathBuf::from("."),
                branch: None,
                session: None,
                bili: false,
                effort: None,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: None,
                lane: None,
                done: None,
                stopped: false,
                delegate: false,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            },
            Vec::new(),
            true,
        );
        root.tx = Some(cmd_tx);
        root.busy = true;
        app.threads.push(root);
        app.on_agent(
            root_id,
            AgentEvent::LaneStart {
                key: "child-thread-1".into(),
                title: "child task".into(),
                agent: "codex".into(),
                prompt: "inspect tests".into(),
            },
        );
        let lane_idx = app.lane(root_id, "child-thread-1").unwrap();
        assert!(app.threads[lane_idx].busy);

        app.click(Hit::StopLane(0, "child-thread-1".into()), 0, 0);

        assert!(app.threads[lane_idx].stopped);
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::StopLane(k)) if k == "child-thread-1"));

        app.on_agent(
            root_id,
            AgentEvent::LaneDone {
                key: "child-thread-1".into(),
                ok: false,
                summary: "stopped".into(),
            },
        );
        assert!(!app.threads[lane_idx].busy);
        assert!(app.threads[lane_idx].meta.stopped);
        assert_eq!(app.threads[lane_idx].meta.done, Some(false));
        let blocks_before = app.threads[lane_idx].blocks.len();
        app.on_agent(
            root_id,
            AgentEvent::LaneDone {
                key: "child-thread-1".into(),
                ok: false,
                summary: "interrupted".into(),
            },
        );
        assert_eq!(app.threads[lane_idx].blocks.len(), blocks_before);
    }

    #[tokio::test]
    async fn codex_subagent_renders_stop_lane_hit_in_sheet_and_launcher() {
        let (msg_tx, _msg_rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), PathBuf::from("."), msg_tx, None);
        let root_id = app.next_id;
        app.next_id += 1;
        let mut root = Thread::new(
            ThreadMeta {
                id: root_id,
                title: "codex room".into(),
                kind: Kind::Codex,
                model: None,
                cwd: PathBuf::from("."),
                branch: None,
                session: None,
                bili: false,
                effort: None,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: None,
                lane: None,
                done: None,
                stopped: false,
                delegate: false,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            },
            Vec::new(),
            true,
        );
        root.busy = true;
        app.threads.push(root);
        app.focus = 0;
        app.on_agent(
            root_id,
            AgentEvent::LaneStart {
                key: "child-thread-1".into(),
                title: "child task".into(),
                agent: "codex".into(),
                prompt: "inspect tests".into(),
            },
        );

        let area = Rect::new(0, 0, 48, 24);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        crate::ui::draw_run_sheet(&mut buf, area, &mut app, &pal);
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::StopLane(0, k) if k == "child-thread-1")));

        app.dock_details = true;
        let mut buf2 = ratatui::buffer::Buffer::empty(area);
        let hits = crate::ui::draw_launcher(&mut buf2, area, &app, 0, &pal);
        assert!(hits.iter().any(|(_, h)| matches!(h, Hit::StopLane(0, k) if k == "child-thread-1")));
    }

    #[tokio::test]
    async fn ephemeral_search_finds_in_memory_blocks_and_jumps() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), PathBuf::from("/tmp"), tx, None);
        app.body_h = 10;

        let mut blocks = Vec::new();
        for k in 0..12 {
            blocks.push(Block::Assistant(format!("filler line {k}")));
        }
        blocks[2] = Block::Assistant("Found ephemeral needle here".into());
        app.threads.push(Thread::new(test_meta(1, "Ephemeral Room", None, None), blocks, true));
        app.welcome = false;
        app.focus = 0;

        let hits = app.search_transcripts("needle", 20);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].thread_id, 1);
        assert_eq!(hits[0].seq, 2);
        assert!(!hits[0].archived);

        // /find opens MenuKind::Search with pre-populated query.
        app.slash("find needle");
        let m = app.menu.as_ref().expect("search menu should open");
        assert_eq!(m.kind, MenuKind::Search);
        assert_eq!(m.query, "needle");
        let data = app.menu_data(m);
        assert_eq!(data.items.len(), 1);
        assert_eq!(data.items[0].label, "Ephemeral Room");

        // Pressing Enter activates the hit, closes menu, and scrolls to block 2.
        app.menu_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.menu.is_none());
        assert_eq!(app.threads[0].jump_block, Some(2));
        assert!(app.threads[0].scroll > 0);
    }

    #[tokio::test]
    async fn search_dedupes_loaded_threads_and_restores_archived_lane_and_room() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("app_search.db")).unwrap();

        // Active room 1 (will be loaded in-memory with an extra unsaved block).
        let r1 = test_meta(1, "Active Room", None, None);
        let r1_saved = vec![
            Block::User("saved token alpha".into()),
            Block::Assistant("reply one".into()),
        ];
        store.save(&r1, &r1_saved, Some(0)).unwrap();

        // Archived room 2 and its lane 3.
        let r2 = test_meta(2, "Archived Parent", None, None);
        store.save(&r2, &[Block::User("archived root alpha".into())], Some(0)).unwrap();
        store.set_archived(2, true).unwrap();

        let l3 = test_meta(3, "Side Helper", Some(2), Some("sub-1"));
        store.save(&l3, &[
            Block::User("step zero".into()),
            Block::Thinking("deep lane alpha thought".into()),
            Block::Assistant("final lane message".into()),
        ], Some(0)).unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, Some(store));
        app.body_h = 10;

        // Load room 1 and push an unsaved block containing "alpha".
        app.ensure_loaded(0);
        app.threads[0].push(Block::Assistant("unsaved alpha message".into()));

        // Should return:
        // - room 1 seq 2 (unsaved) + room 1 seq 0 (saved, NOT duplicated from DB)
        // - archived room 2 seq 0
        // - archived lane 3 seq 1
        let hits = app.search_transcripts("alpha", 20);
        assert_eq!(hits.len(), 4);
        let r1_hits: Vec<_> = hits.iter().filter(|h| h.thread_id == 1).collect();
        assert_eq!(r1_hits.len(), 2);
        assert_eq!(r1_hits[0].seq, 2);
        assert_eq!(r1_hits[1].seq, 0);

        let lane_hit = hits.iter().find(|h| h.thread_id == 3).unwrap();
        assert!(lane_hit.archived);
        assert_eq!(lane_hit.parent, Some(2));

        // Selecting the archived lane hit restores parent room 2, splits to lane 3,
        // focuses lane 3, and jumps to block 1 (unfolding the Thinking block).
        app.open_search_hit(lane_hit.thread_id, lane_hit.seq, lane_hit.archived, lane_hit.parent);
        assert_eq!(app.left, Some(2));
        assert_eq!(app.split, Some(3));
        let lane_idx = app.idx(3).expect("lane restored into memory");
        assert_eq!(app.focus, lane_idx);
        assert_eq!(app.threads[lane_idx].jump_block, Some(1));
        assert!(app.threads[lane_idx].open.contains(&1));

        // Ctrl-F opens search menu; Ctrl-F again closes it.
        app.plain_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Search));
        app.menu_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert!(app.menu.is_none());
    }

    #[tokio::test]
    async fn search_redraws_reuse_cached_results_and_merge_off_thread_db_hits() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("cached_search.db")).unwrap();

        let r1 = test_meta(1, "Loaded Room", None, None);
        store.save(&r1, &[Block::User("saved needle".into())], Some(0)).unwrap();
        let r2 = test_meta(2, "Archived Room", None, None);
        store.save(&r2, &[Block::Assistant("archived needle".into())], Some(0)).unwrap();
        store.set_archived(2, true).unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, Some(store));
        app.ensure_loaded(0);

        app.open_search(Some("needle"));
        assert_eq!(app.search_cache.in_memory_scans, 1);
        assert_eq!(app.search_cache.db_queries, 1);

        // Immediately shows in-memory hit before DB results arrive.
        let m = app.menu.as_ref().unwrap();
        assert_eq!(app.menu_data(m).items.len(), 1);

        // Simulate multiple UI redraw frames and Up/Down navigation with unchanged query:
        // must NOT re-scan memory or re-query SQLite!
        for _ in 0..5 {
            let q = app.menu.as_ref().unwrap().query.clone();
            app.ensure_search_fresh(&q);
            let m = app.menu.as_ref().unwrap();
            let _ = app.menu_data(m);
            app.menu_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert_eq!(app.search_cache.in_memory_scans, 1);
        assert_eq!(app.search_cache.db_queries, 1);

        // Deliver off-thread Msg::SearchResults -> merges archived DB hit.
        let mut got_results = false;
        while let Ok(msg) = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
            let Some(msg) = msg else { break };
            if matches!(msg, Msg::SearchResults { .. }) {
                app.on_msg(msg);
                got_results = true;
                break;
            }
        }
        assert!(got_results, "expected off-thread Msg::SearchResults");
        let m = app.menu.as_ref().unwrap();
        let data = app.menu_data(m);
        assert_eq!(data.items.len(), 2);

        // Further redraws after results land still reuse the cache without re-querying.
        for _ in 0..3 {
            let q = app.menu.as_ref().unwrap().query.clone();
            app.ensure_search_fresh(&q);
            let _ = app.menu_data(app.menu.as_ref().unwrap());
        }
        assert_eq!(app.search_cache.in_memory_scans, 1);
        assert_eq!(app.search_cache.db_queries, 1);

        // Stale Msg::SearchResults from an older id/query is ignored.
        app.on_msg(Msg::SearchResults {
            id: 999,
            query: "needle".into(),
            epoch: app.current_search_epoch(),
            hits: vec![],
        });
        assert_eq!(app.menu_data(app.menu.as_ref().unwrap()).items.len(), 2);

        // Changing query triggers a new scan/query.
        app.menu_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.search_cache.in_memory_scans, 2);
        assert_eq!(app.search_cache.db_queries, 2);
    }

    #[tokio::test]
    async fn concurrent_bash_tool_chunks_route_deterministically_without_crosstalk() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        let room = 1;
        app.threads.push(Thread::new(test_meta(room, "room", None, None), Vec::new(), true));

        // 1. Two concurrent bash calls with IDENTICAL detail ("sleep 1") stay separated.
        app.on_agent(room, AgentEvent::ToolStart { id: "t1".into(), title: "Bash".into(), detail: "sleep 1".into() });
        app.on_agent(room, AgentEvent::ToolStart { id: "t2".into(), title: "Bash".into(), detail: "sleep 1".into() });
        // Also an unrelated running bash block with a different detail.
        app.on_agent(room, AgentEvent::ToolStart { id: "t3".into(), title: "Bash".into(), detail: "echo other".into() });

        app.on_msg(Msg::ToolChunk { room, key: "kiln-bash-1".into(), detail: "sleep 1".into(), chunk: "one-a\n".into() });
        app.on_msg(Msg::ToolChunk { room, key: "kiln-bash-2".into(), detail: "sleep 1".into(), chunk: "two-a\n".into() });
        app.on_msg(Msg::ToolChunk { room, key: "kiln-bash-1".into(), detail: "sleep 1".into(), chunk: "one-b\n".into() });
        app.on_msg(Msg::ToolChunk { room, key: "kiln-bash-2".into(), detail: "sleep 1".into(), chunk: "two-b\n".into() });

        // Unmatched detail (e.g. ToolStart hasn't arrived yet) must NOT fall back to t3/t1/t2!
        app.on_msg(Msg::ToolChunk { room, key: "kiln-bash-4".into(), detail: "missing yet".into(), chunk: "orphan\n".into() });

        assert!(matches!(&app.threads[0].blocks[0], Block::Tool { id, output, .. } if id == "t1" && output == "one-a\none-b\n"));
        assert!(matches!(&app.threads[0].blocks[1], Block::Tool { id, output, .. } if id == "t2" && output == "two-a\ntwo-b\n"));
        assert!(matches!(&app.threads[0].blocks[2], Block::Tool { id, output, .. } if id == "t3" && output.is_empty()));

        // Once ToolDone cleans up kiln-bash-1, late chunks don't re-route to another block.
        app.on_msg(Msg::ToolDone { room, key: "kiln-bash-1".into() });
        assert!(!app.bash_routes.contains_key("kiln-bash-1"));
    }

    #[test]
    fn diff_targets_parses_files_and_hunks() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,4 @@ fn a() {
 line1
+added
 line2
@@ -10,2 +11,2 @@ fn b() {
-old
+new
diff --git a/new.txt b/new.txt
new file mode 100644
index 000..333
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,1 @@
+hello";
        let targets = diff_targets(diff);
        assert_eq!(targets.len(), 5);
        assert_eq!(targets[0].kind, DiffKind::File);
        assert_eq!(targets[0].path, "src/a.rs");
        assert_eq!(targets[0].line, 0);
        assert_eq!(targets[0].end_line, 11);

        assert_eq!(targets[1].kind, DiffKind::Hunk);
        assert_eq!(targets[1].line, 4);
        assert_eq!(targets[1].end_line, 8);
        assert!(targets[1].slice(diff).starts_with("@@ -1,3 +1,4 @@"));

        assert_eq!(targets[2].kind, DiffKind::Hunk);
        assert_eq!(targets[2].line, 8);
        assert_eq!(targets[2].end_line, 11);

        assert_eq!(targets[3].kind, DiffKind::File);
        assert_eq!(targets[3].path, "new.txt");
        assert_eq!(targets[3].old_header, "--- /dev/null");
        assert_eq!(targets[3].new_header, "+++ b/new.txt");

        assert_eq!(targets[4].kind, DiffKind::Hunk);
        assert_eq!(targets[4].old_header, "--- /dev/null");
        assert_eq!(targets[4].new_header, "+++ b/new.txt");
        assert_eq!(targets[4].slice(diff), "@@ -0,0 +1,1 @@\n+hello");
    }

    #[test]
    fn diff_targets_parses_quoted_renamed_and_space_b_paths() {
        let diff = concat!(
            "diff --git a/dir/foo b/bar.txt b/dir/foo b/bar.txt\n",
            "index 111..222 100644\n",
            "--- a/dir/foo b/bar.txt\n",
            "+++ b/dir/foo b/bar.txt\n",
            "@@ -1,1 +1,2 @@\n",
            " ok\n",
            "+more\n",
            "diff --git \"a/caf\\303\\251 \\\"1\\\".txt\" \"b/caf\\303\\251 \\\"1\\\".txt\"\n",
            "index 111..222 100644\n",
            "--- \"a/caf\\303\\251 \\\"1\\\".txt\"\n",
            "+++ \"b/caf\\303\\251 \\\"1\\\".txt\"\n",
            "@@ -1,1 +1,2 @@\n",
            " a\n",
            "+b\n",
            "diff --git a/old name.txt b/new name.txt\n",
            "similarity index 100%\n",
            "rename from old name.txt\n",
            "rename to new name.txt\n",
            "diff --git a/gone.txt b/gone.txt\n",
            "deleted file mode 100644\n",
            "index 111..000\n",
            "--- a/gone.txt\n",
            "+++ /dev/null\n",
            "@@ -1,1 +0,0 @@\n",
            "-bye"
        );
        let targets = diff_targets(diff);
        assert_eq!(targets.len(), 7);

        assert_eq!(targets[0].kind, DiffKind::File);
        assert_eq!(targets[0].path, "dir/foo b/bar.txt");
        assert_eq!(targets[1].kind, DiffKind::Hunk);
        assert_eq!(targets[1].path, "dir/foo b/bar.txt");

        assert_eq!(targets[2].kind, DiffKind::File);
        assert_eq!(targets[2].path, "café \"1\".txt");
        assert_eq!(targets[3].kind, DiffKind::Hunk);
        assert_eq!(targets[3].old_header, "--- \"a/caf\\303\\251 \\\"1\\\".txt\"");
        assert_eq!(targets[3].new_header, "+++ \"b/caf\\303\\251 \\\"1\\\".txt\"");

        assert_eq!(targets[4].kind, DiffKind::File);
        assert_eq!(targets[4].path, "new name.txt");
        assert_eq!(targets[4].rename_from.as_deref(), Some("old name.txt"));
        assert_eq!(targets[4].rename_to.as_deref(), Some("new name.txt"));

        assert_eq!(targets[5].kind, DiffKind::File);
        assert_eq!(targets[5].path, "gone.txt");
        assert_eq!(targets[6].kind, DiffKind::Hunk);
        assert_eq!(targets[6].new_header, "+++ /dev/null");
    }

    #[tokio::test]
    async fn changes_row_stages_and_unstages_only_the_clicked_file_without_opening_a_preview() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();
        let git_cmd = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(cwd).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };
        git_cmd(&["init", "-q"]);
        std::fs::write(cwd.join("a.txt"), "first").unwrap();
        std::fs::write(cwd.join("b.txt"), "second").unwrap();
        let (mut app, mut rx) = test_app(cwd.to_path_buf());
        let mut meta = test_meta(1, "Changes", None, None);
        meta.cwd = cwd.to_path_buf();
        app.threads.push(Thread::new(meta, vec![], true));
        app.welcome = false;
        let view = |mode, text| View::Diff { tid: 1, text, scroll: 0, cache: None, mode, sel: 0, preview: false, confirm: false, nav: false };

        async fn finished(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Msg>) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(msg) = rx.recv().await {
                    if let Msg::GitDone(1, result) = msg {
                        result.unwrap();
                        return;
                    }
                }
                panic!("git result channel closed");
            }).await.expect("git result");
        }

        app.view = view(DiffMode::Unstaged, git::diff_unstaged(cwd));
        app.click(Hit::DiffIndex { tid: 1, mode: DiffMode::Unstaged, path: "b.txt".into() }, 0, 0);
        finished(&mut rx).await;
        assert_eq!(git_cmd(&["diff", "--cached", "--name-only"]), "b.txt\n");
        assert!(matches!(app.view, View::Diff { preview: false, sel: 0, .. }));
        assert_eq!(git_cmd(&["ls-files", "--others", "--exclude-standard"]), "a.txt\n");

        app.view = view(DiffMode::Staged, git::diff_staged(cwd));
        app.click(Hit::DiffIndex { tid: 1, mode: DiffMode::Staged, path: "b.txt".into() }, 0, 0);
        finished(&mut rx).await;
        assert!(git_cmd(&["diff", "--cached", "--name-only"]).is_empty());
        assert_eq!(std::fs::read_to_string(cwd.join("b.txt")).unwrap(), "second");
        assert!(matches!(app.view, View::Diff { preview: false, .. }));
    }

    #[tokio::test]
    async fn diff_key_navigates_confirms_and_quotes_into_composer() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), PathBuf::from("."), tx, None);
        let diff = "\
diff --git a/foo.rs b/foo.rs
index 111..222 100644
--- a/foo.rs
+++ b/foo.rs
@@ -1,2 +1,3 @@
 a
+b
 c";
        app.welcome = false;
        app.body_h = 20;
        app.view = View::Diff {
            tid: 1,
            text: diff.into(),
            scroll: 0,
            cache: None,
            mode: DiffMode::All,
            sel: 0,
            preview: true,
            confirm: false,
            nav: false,
        };

        app.input = "unsent draft".into();
        app.cursor = app.input.len();
        for ch in ['s', 'o', ' ', 'x', 'y', 'e', 's'] {
            app.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(app.input, "unsent draft");
        assert!(matches!(app.view, View::Diff { sel: 0, confirm: false, nav: false, .. }));

        // Down selects the hunk (index 1) even before entering nav mode.
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: false, nav: false, .. }));

        // Alt-x arms discard even with shortcuts off, but plain 'y' cannot confirm it.
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: true, nav: false, .. }));
        app.on_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        assert_eq!(app.input, "unsent draft");
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: true, nav: false, .. }));
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: false, nav: false, .. }));

        // Tab toggles explicit diff-navigation mode.
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: false, nav: true, .. }));

        // 'u' in nav mode does NOT arm discard.
        app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: false, nav: true, .. }));

        // First 'x' in nav mode arms discard confirmation without running discard.
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: true, nav: true, .. }));

        // 'n' cancels confirmation and stays in View::Diff.
        app.on_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: false, nav: true, .. }));

        // Re-arming and moving selection clears confirmation.
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 1, confirm: true, nav: true, .. }));
        app.on_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
        assert!(matches!(app.view, View::Diff { sel: 0, confirm: false, nav: true, .. }));

        // Move back to hunk and press Enter to quote into composer and return to View::Chat.
        app.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(app.view, View::Chat));
        assert!(app.input.starts_with("unsent draft\n"));
        assert!(app.input.contains("In `foo.rs`:"));
        assert!(app.input.contains("```diff\n@@ -1,2 +1,3 @@\n a\n+b\n c\n```"));
        assert_eq!(app.cursor, app.input.len());

        // 'q' in nav mode on file target quotes the file diff as well.
        app.input.clear();
        app.cursor = 0;
        app.view = View::Diff {
            tid: 1,
            text: diff.into(),
            scroll: 0,
            cache: None,
            mode: DiffMode::All,
            sel: 0,
            preview: true,
            confirm: false,
            nav: true,
        };
        app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        assert!(matches!(app.view, View::Chat));
        assert!(app.input.contains("diff --git a/foo.rs b/foo.rs"));
    }

    #[tokio::test]
    async fn worktree_manager_classifies_rooms_and_requires_confirm_for_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("kiln.db")).unwrap();
        let wt_active = dir.path().join("wt-active");
        let wt_archived = dir.path().join("wt-archived");
        let wt_orphan = dir.path().join("wt-orphan");
        let wt_other = dir.path().join("wt-other");
        for p in [&wt_active, &wt_archived, &wt_orphan, &wt_other] {
            std::fs::create_dir_all(p).unwrap();
        }

        let make_meta = |id: u64, title: &str, cwd: &Path, branch: &str| ThreadMeta {
            id,
            title: title.into(),
            kind: Kind::Claude,
            model: None,
            cwd: cwd.to_path_buf(),
            branch: Some(branch.into()),
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            prior: 0.0,
            tokens: 0,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        };
        store.save(&make_meta(1, "active room", &wt_active, "kiln/t1"), &[], None).unwrap();
        store.save(&make_meta(2, "archived room", &wt_archived, "kiln/t2"), &[], None).unwrap();
        store.set_archived(2, true).unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, Some(store));

        // Palette entry exists.
        let palette = app.palette_data(&Menu::new(MenuKind::Palette));
        assert!(palette.items.iter().any(|i| matches!(&i.act, Act::Run(c) if c == "worktrees")));

        let raw = vec![
            git::Worktree {
                path: dir.path().to_path_buf(),
                branch: Some("main".into()),
                head: "1111111".into(),
                is_main: true,
                bare: false,
                prunable: false,
                dirty: false,
                ahead: 0,
                behind: 0,
            },
            git::Worktree {
                path: wt_active.clone(),
                branch: Some("kiln/t1".into()),
                head: "2222222".into(),
                is_main: false,
                bare: false,
                prunable: false,
                dirty: false,
                ahead: 1,
                behind: 0,
            },
            git::Worktree {
                path: wt_archived.clone(),
                branch: Some("kiln/t2".into()),
                head: "3333333".into(),
                is_main: false,
                bare: false,
                prunable: false,
                dirty: false,
                ahead: 0,
                behind: 0,
            },
            git::Worktree {
                path: wt_orphan.clone(),
                branch: Some("kiln/t9".into()),
                head: "4444444".into(),
                is_main: false,
                bare: false,
                prunable: false,
                dirty: true,
                ahead: 2,
                behind: 0,
            },
            // Non-kiln user worktree is excluded.
            git::Worktree {
                path: wt_other,
                branch: Some("feature/user-wt".into()),
                head: "5555555".into(),
                is_main: false,
                bare: false,
                prunable: false,
                dirty: false,
                ahead: 0,
                behind: 0,
            },
        ];

        let items = app.build_worktree_items(raw);
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0].owner, WorktreeOwner::Active { id: 1, title, .. } if title == "active room"));
        assert!(matches!(&items[1].owner, WorktreeOwner::Archived { id: 2, title, .. } if title == "archived room"));
        assert!(matches!(&items[2].owner, WorktreeOwner::Orphaned));

        // Open view via /wt and test dirty confirmation flow.
        app.slash("wt");
        assert!(matches!(app.view, View::Worktrees { .. }));
        app.view = View::Worktrees {
            repo: Some(dir.path().to_path_buf()),
            items: Some(items),
            sel: 2,
            scroll: 0,
            main_dirty: false,
            confirm_merge: None,
            confirm_remove: None,
            busy: false,
            error: None,
        };
        // First 'd' on dirty orphaned worktree arms confirmation without removing.
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_remove: Some(p), busy: false, .. } if p == &wt_orphan));
        // 'n' cancels confirmation without closing the view.
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_remove: None, busy: false, .. }));
        // Arm again and confirm with 'y' -> dispatches async removal (busy = true).
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_remove: None, busy: true, .. }));
    }

    #[tokio::test]
    async fn worktree_manager_does_not_mark_old_archived_rooms_orphaned() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::at(dir.path().join("kiln.db")).unwrap();
        let wt_oldest = dir.path().join("wt-1");
        std::fs::create_dir_all(&wt_oldest).unwrap();
        for i in 1..=210u64 {
            let p = if i == 1 { wt_oldest.clone() } else { dir.path().join(format!("wt-{i}")) };
            let m = ThreadMeta {
                id: i,
                title: format!("archived {i}"),
                kind: Kind::Claude,
                model: None,
                cwd: p,
                branch: Some(format!("kiln/t{i}")),
                session: None,
                bili: false,
                effort: None,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: None,
                lane: None,
                done: None,
                stopped: false,
                delegate: true,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            };
            store.save(&m, &[], None).unwrap();
            store.set_archived(i, true).unwrap();
        }

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app = App::new(Pal::night(), dir.path().to_path_buf(), tx, Some(store));
        let raw = vec![git::Worktree {
            path: wt_oldest,
            branch: Some("kiln/t1".into()),
            head: "1111111".into(),
            is_main: false,
            bare: false,
            prunable: false,
            dirty: false,
            ahead: 0,
            behind: 0,
        }];
        let items = app.build_worktree_items(raw);
        assert_eq!(items.len(), 1);
        assert!(matches!(&items[0].owner, WorktreeOwner::Archived { id: 1, title, .. } if title == "archived 1"));
    }

    #[tokio::test]
    async fn worktree_merge_requires_confirm_and_blocks_busy_or_dirty_main() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("wt-1");
        std::fs::create_dir_all(&wt).unwrap();
        let (mut app, _rx) = test_app(dir.path().to_path_buf());
        let mut t = Thread::new(
            ThreadMeta {
                id: 1,
                title: "room".into(),
                kind: Kind::Claude,
                model: None,
                cwd: wt.clone(),
                branch: Some("kiln/t1".into()),
                session: None,
                bili: false,
                effort: None,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: None,
                lane: None,
                done: None,
                stopped: false,
                delegate: true,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            },
            Vec::new(),
            true,
        );
        t.busy = true;
        app.threads = vec![t];

        let raw_with_dirty_main = vec![
            git::Worktree {
                path: dir.path().to_path_buf(),
                branch: Some("main".into()),
                head: "1111111".into(),
                is_main: true,
                bare: false,
                prunable: false,
                dirty: true,
                ahead: 0,
                behind: 0,
            },
            git::Worktree {
                path: wt.clone(),
                branch: Some("kiln/t1".into()),
                head: "2222222".into(),
                is_main: false,
                bare: false,
                prunable: false,
                dirty: false,
                ahead: 1,
                behind: 0,
            },
        ];

        app.view = View::Worktrees {
            repo: Some(dir.path().to_path_buf()),
            items: None,
            sel: 0,
            scroll: 0,
            main_dirty: false,
            confirm_merge: None,
            confirm_remove: None,
            busy: true,
            error: None,
        };
        app.on_msg(Msg::Worktrees(Ok(raw_with_dirty_main.clone())));

        // Busy room blocks merge.
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_merge: None, busy: false, error: Some(e), .. } if e.contains("running")));

        // Idle room with dirty main checkout still blocks merge.
        app.threads[0].busy = false;
        let mut clean_owner_raw = raw_with_dirty_main;
        app.on_msg(Msg::Worktrees(Ok(clean_owner_raw.clone())));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_merge: None, busy: false, error: Some(e), .. } if e.contains("uncommitted")));

        // Clean main checkout + idle room: first 'm' arms confirm_merge, 'n' cancels, 'm' then 'y' dispatches.
        clean_owner_raw[0].dirty = false;
        app.on_msg(Msg::Worktrees(Ok(clean_owner_raw)));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_merge: Some(p), busy: false, .. } if p == &wt));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_merge: None, busy: false, .. }));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE)));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_merge: None, busy: true, .. }));
    }

    #[tokio::test]
    async fn worktree_remove_handles_live_process_and_preserves_unmerged_branch() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp_canon = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = tmp_canon.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git_run = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git_run(&repo, &["init", "-q", "-b", "main"]);
        git_run(&repo, &["config", "user.email", "test@example.com"]);
        git_run(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "init\n").unwrap();
        git_run(&repo, &["add", "README.md"]);
        git_run(&repo, &["commit", "-q", "-m", "init"]);

        let wt = tmp_canon.join("wt-ahead");
        git_run(&repo, &["worktree", "add", "-b", "kiln/t1", wt.to_str().unwrap(), "HEAD"]);
        std::fs::write(wt.join("work.txt"), "ahead\n").unwrap();
        git_run(&wt, &["add", "work.txt"]);
        git_run(&wt, &["commit", "-q", "-m", "unmerged work"]);

        let (mut app, mut rx) = test_app(repo.clone());
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut t = Thread::new(
            ThreadMeta {
                id: 1,
                title: "room".into(),
                kind: Kind::Claude,
                model: None,
                cwd: wt.clone(),
                branch: Some("kiln/t1".into()),
                session: None,
                bili: false,
                effort: None,
                spend: 0.0,
                prior: 0.0,
                tokens: 0,
                parent: None,
                lane: None,
                done: None,
                stopped: false,
                delegate: true,
                auto: false,
                orchestrate: false,
                python: false,
                native: false,
                research: false,
                drive: None,
                standing: None,
                helper: false,
                folder: None,
                octopus: Default::default(),
            },
            Vec::new(),
            true,
        );
        t.tx = Some(cmd_tx);
        t.busy = true;
        app.threads = vec![t];

        let raw = git::list_worktrees(&repo).unwrap();
        app.view = View::Worktrees {
            repo: Some(repo.clone()),
            items: None,
            sel: 0,
            scroll: 0,
            main_dirty: false,
            confirm_merge: None,
            confirm_remove: None,
            busy: true,
            error: None,
        };
        app.on_msg(Msg::Worktrees(Ok(raw)));

        // Busy thread refuses removal and keeps live process.
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_remove: None, busy: false, error: Some(e), .. } if e.contains("running")));
        assert!(app.threads[0].tx.is_some());

        // Idle live process: first 'd' confirms, 'y' shuts down live process and dispatches removal.
        app.threads[0].busy = false;
        let raw = git::list_worktrees(&repo).unwrap();
        app.on_msg(Msg::Worktrees(Ok(raw)));
        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE)));
        assert!(matches!(&app.view, View::Worktrees { confirm_remove: Some(p), busy: false, .. } if p == &wt));
        assert!(app.threads[0].tx.is_some());

        assert!(app.worktrees_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)));
        assert!(app.threads[0].tx.is_none());
        assert!(app.threads[0].asleep);

        // Wait for async WorktreeDone and process it.
        let done_msg = loop {
            match rx.recv().await.unwrap() {
                m @ Msg::WorktreeDone { .. } => break m,
                _ => continue,
            }
        };
        app.on_msg(done_msg);

        // Worktree directory removed, unmerged branch preserved, and thread cwd moved to main.
        assert!(!wt.exists());
        let branch_check = std::process::Command::new("git")
            .args(["rev-parse", "--verify", "--quiet", "refs/heads/kiln/t1"])
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(branch_check.success());
        assert_eq!(
            std::fs::canonicalize(&app.threads[0].meta.cwd).unwrap(),
            std::fs::canonicalize(&repo).unwrap()
        );
        assert_eq!(app.threads[0].meta.branch.as_deref(), Some("main"));
    }

    #[tokio::test]
    async fn research_room_persists_and_refuses_coding_tools_and_approvals() {
        use serde_json::json;
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.input = "/resea".into();
        let menu = app.slash_data();
        assert!(menu.items.iter().any(|it| it.label == "/research" && matches!(&it.act, Act::Complete(s) if s == "/research ")));
        app.slash("research");
        assert!(app.flash.as_ref().unwrap().0.starts_with("Use /research"));
        assert!(app.threads.is_empty());

        app.input.clear();
        let i = app.create_thread(Kind::Codex, None, None, false, false, None, None, Some("Compare the releases"));
        let id = app.threads[i].meta.id;
        assert_eq!(app.threads[i].meta.title, "Research: Compare the releases");
        assert!(!app.threads[i].meta.delegate);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        app.threads[i].tx = Some(cmd_tx);
        app.send_prompt(i, "Compare the releases".into(), Vec::new());
        assert!(matches!(cmd_rx.try_recv().unwrap(), Cmd::Prompt { text, images } if text == "Compare the releases" && images.is_empty()));

        let spec = app.prepare_spec(i);
        assert!(spec.research && spec.link.is_empty() && spec.harness.is_none());
        assert!(!spec.full && !spec.orchestrate && !spec.python && !spec.native);

        app.set_auto(i, true);
        app.toggle_python();
        app.toggle_native();
        app.start_drive("evaluate check: touch forbidden", false);
        assert!(!app.threads[i].meta.auto && !app.threads[i].meta.python && !app.threads[i].meta.native);
        assert!(app.threads[i].meta.drive.is_none());
        let (reply, denied) = tokio::sync::oneshot::channel();
        app.tool_call(&json!({"op":"write","room":id,"path":"forbidden","text":"no"}), reply);
        assert!(denied.await.unwrap()["error"].as_str().unwrap().contains("public-web"));
        app.on_agent(id, AgentEvent::Approval(ApprovalReq {
            token: json!("test"), title: "write a file".into(), detail: String::new(),
            choices: vec![Choice {key: 'n', label: "deny".into(), value: json!(false)}],
            allow: Some(json!(true)),
        }));
        assert!(matches!(cmd_rx.try_recv().unwrap(), Cmd::Answer { value, .. } if value == json!(false)));
        assert!(app.threads[i].approvals.is_empty());

        let mut store = Store::at(tmp.path().join("research-test.db")).unwrap();
        let room = &app.threads[i];
        store.save_at(&room.meta, &room.blocks, Some(0), 100).unwrap();
        assert!(store.load_room(id).unwrap()[0].0.research);
    }

    #[test]
    fn slash_data_includes_custom_prompts_with_scope_hints() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.prompts = vec![
            crate::prompts::parse(
                "---\ndescription: Review staged changes\n---\nCheck $ARGUMENTS",
                "kiln-test-review".into(),
                crate::prompts::Scope::Project,
                tmp.path().join("kiln-test-review.md"),
            ),
            crate::prompts::parse(
                "# Summarize repo\nGive an overview.",
                "kiln-test-summary".into(),
                crate::prompts::Scope::User,
                tmp.path().join("kiln-test-summary.md"),
            ),
        ];
        app.input = "/kiln-test".into();
        let data = app.slash_data();
        assert_eq!(data.items.len(), 2);

        let rev = data.items.iter().find(|it| it.label == "/kiln-test-review").unwrap();
        assert_eq!(rev.detail, "Review staged changes");
        assert_eq!(rev.hint, "prompt · project");
        assert!(matches!(&rev.act, Act::Complete(s) if s == "/kiln-test-review "));

        let sum = data.items.iter().find(|it| it.label == "/kiln-test-summary").unwrap();
        assert_eq!(sum.detail, "Summarize repo");
        assert_eq!(sum.hint, "prompt · user");
        assert!(matches!(&sum.act, Act::Run(s) if s == "kiln-test-summary"));
    }

    #[tokio::test]
    async fn custom_slash_prompt_switches_empty_room_and_preserves_non_empty_room() {
        let tmp = tempfile::tempdir().unwrap();
        let prompts_dir = tmp.path().join(".kiln").join("prompts");
        std::fs::create_dir_all(&prompts_dir).unwrap();
        std::fs::write(
            prompts_dir.join("kiln-test-audit.md"),
            "---\nagent: mock-agent\nmodel: mock-model-1\n---\nAudit: $ARGUMENTS",
        )
        .unwrap();

        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.agents.insert("mock-agent".into(), vec!["true".into()]);

        // 1. No room yet: opens a room with frontmatter agent/model and sends expanded prompt.
        app.slash("kiln-test-audit auth module");
        assert_eq!(app.threads.len(), 1);
        assert_eq!(app.threads[0].meta.kind.name(), "mock-agent");
        assert_eq!(app.threads[0].meta.model.as_deref(), Some("mock-model-1"));
        assert!(matches!(app.threads[0].blocks.first(), Some(Block::User(s)) if s == "Audit: auth module"));

        // 2. Empty active room: switches to frontmatter agent/model.
        let (tx2, mut cmd_rx2) = tokio::sync::mpsc::unbounded_channel();
        let empty_meta = ThreadMeta {
            id: 2,
            title: "new claude".into(),
            kind: Kind::Claude,
            model: None,
            cwd: tmp.path().to_path_buf(),
            branch: None,
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            prior: 0.0,
            tokens: 0,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        };
        let mut t2 = Thread::new(empty_meta, Vec::new(), true);
        t2.tx = Some(tx2);
        app.threads.push(t2);
        app.focus = 1;
        app.slash("kiln-test-audit sql queries");
        assert_eq!(app.threads[1].meta.kind.name(), "mock-agent");
        assert_eq!(app.threads[1].meta.model.as_deref(), Some("mock-model-1"));
        assert!(matches!(app.threads[1].blocks.first(), Some(Block::User(s)) if s == "Audit: sql queries"));
        drop(cmd_rx2.try_recv());

        // 3. Non-empty active room: runs directly in active room without changing agent/model.
        let (tx3, mut cmd_rx3) = tokio::sync::mpsc::unbounded_channel();
        let active_meta = ThreadMeta {
            id: 3,
            title: "active room".into(),
            kind: Kind::Codex,
            model: Some("gpt-5".into()),
            cwd: tmp.path().to_path_buf(),
            branch: None,
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            tokens: 0,
            prior: 0.0,
            parent: None,
            lane: None,
            done: None,
            stopped: false,
            delegate: true,
            auto: false,
            orchestrate: false,
            python: false,
            native: false,
            research: false,
            drive: None,
            standing: None,
            helper: false,
            folder: None,
            octopus: Default::default(),
        };
        let mut t3 = Thread::new(active_meta, vec![Block::User("earlier turn".into())], true);
        t3.tx = Some(tx3);
        t3.busy = false;
        app.threads.push(t3);
        app.focus = 2;
        app.slash("kiln-test-audit api routes");
        assert_eq!(app.threads[2].meta.kind, Kind::Codex);
        assert_eq!(app.threads[2].meta.model.as_deref(), Some("gpt-5"));
        assert!(matches!(app.threads[2].blocks.last(), Some(Block::User(s)) if s == "Audit: api routes"));
        match cmd_rx3.try_recv() {
            Ok(Cmd::Prompt { text, .. }) => assert_eq!(text, "Audit: api routes"),
            other => panic!("expected Cmd::Prompt, got {other:?}"),
        }
    }

    struct ProjectMemoryGuard(PathBuf);
    impl Drop for ProjectMemoryGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn setup_evolve_test_app(
        tmp: &tempfile::TempDir,
        kind: Kind,
    ) -> (App, tokio::sync::mpsc::UnboundedReceiver<Msg>, ProjectMemoryGuard) {
        let store = Store::at(tmp.path().join("kiln.db")).unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), tmp.path().to_path_buf(), tx, Some(store));
        let mut meta = test_meta(1, "Evolve Room", None, None);
        meta.kind = kind;
        meta.cwd = tmp.path().to_path_buf();
        app.threads.push(Thread::new(meta, Vec::new(), true));
        app.welcome = false;
        app.focus = 0;
        let proj_scope = app.project_scope(tmp.path());
        let mem_file = crate::memory::memory_path(&crate::store::data_dir(), &proj_scope);
        let guard = ProjectMemoryGuard(mem_file);
        (app, rx, guard)
    }

    #[tokio::test]
    async fn prepare_spec_injects_evolved_harness_memory_and_skills() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx, _guard) = setup_evolve_test_app(&tmp, Kind::Agy);
        let proj_id = app.project_for(tmp.path());
        let key = format!("agy:{proj_id}");
        let bundle = crate::store::HarnessBundle {
            instructions: "Always run focused cargo tests first.".into(),
            tool_guidance: "Prefer read/grep over bash.".into(),
            guardrails: "Never modify unrelated files.".into(),
            subagent_policy: "Delegate only independent tasks.".into(),
            ..Default::default()
        };
        app.store
            .as_ref()
            .unwrap()
            .adopt_harness(&key, 0, &bundle, "initial lesson", "compare")
            .unwrap();

        let proj_scope = app.project_scope(tmp.path());
        crate::memory::upsert_memory(&proj_scope, "test_cmd", "cargo test -q").unwrap();
        crate::memory::create_skill(
            &proj_scope,
            "release-check",
            &crate::memory::SkillDraft {
                name: "release-check".into(),
                description: "Verify build and tests".into(),
                tags: vec!["rust".into()],
                body: "Run cargo test".into(),
            },
        )
        .unwrap();

        let spec = app.prepare_spec(0);
        let harness = spec.harness.expect("harness spec should be populated");
        assert_eq!(harness.instructions.as_deref(), Some("Always run focused cargo tests first."));
        assert_eq!(harness.tool_guidance.as_deref(), Some("Prefer read/grep over bash."));
        assert_eq!(harness.guardrails.as_deref(), Some("Never modify unrelated files."));
        assert_eq!(harness.subagent_policy.as_deref(), Some("Delegate only independent tasks."));
        assert!(
            harness
                .memory_summary
                .as_deref()
                .is_some_and(|m| m.contains("test_cmd: cargo test -q")),
            "{:?}",
            harness.memory_summary
        );
        assert!(
            harness
                .skills_index
                .as_deref()
                .is_some_and(|s| s.contains("release-check: Verify build and tests")),
            "{:?}",
            harness.skills_index
        );
    }

    #[tokio::test]
    async fn evolve_tools_gate_mutations_refresh_prompts_and_autorun_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx, _guard) = setup_evolve_test_app(&tmp, Kind::Claude);

        // 1. Read-only list executes immediately without approval.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "memory_manage", "room": 1, "action": "list", "scope": "project"}),
            tx,
        ));
        assert!(app.threads[0].approvals.is_empty());
        let res = rx.await.unwrap();
        assert!(res["text"].as_str().unwrap().contains("no project memory"));

        // 2. Mutating memory_manage upsert asks for approval unless auto/autopilot.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({
                "op": "memory_manage",
                "room": 1,
                "action": "upsert",
                "scope": "project",
                "key": "lint",
                "entry": "cargo clippy"
            }),
            tx,
        ));
        assert_eq!(app.threads[0].approvals.len(), 1);
        let req = app.threads[0].approvals.pop_front().unwrap();
        assert!(req.title.contains("durable memory"));
        assert!(req.detail.contains("lint") && req.detail.contains("cargo clippy"));
        let token_n = req.token["kiln_tool"].as_u64().unwrap();
        app.tool_answer(token_n, &serde_json::json!(true));
        let res = rx.await.unwrap();
        assert!(res["text"].as_str().unwrap().contains("saved project memory"));

        // Read-only read returns the newly saved entry immediately.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "memory_manage", "room": 1, "action": "read", "scope": "project", "key": "lint"}),
            tx,
        ));
        assert!(app.threads[0].approvals.is_empty());
        let res = rx.await.unwrap();
        assert!(res["text"].as_str().unwrap().contains("cargo clippy"));

        // 3. Mutating skill_manage create asks for approval; deny prevents creation, allow creates & refreshes prompts.
        let (tx_deny, rx_deny) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({
                "op": "skill_manage",
                "room": 1,
                "action": "create",
                "scope": "project",
                "name": "evolve-test-skill",
                "description": "Test skill",
                "content": "Step 1: check"
            }),
            tx_deny,
        ));
        let req = app.threads[0].approvals.pop_front().unwrap();
        assert!(req.detail.contains("evolve-test-skill"));
        app.tool_answer(req.token["kiln_tool"].as_u64().unwrap(), &serde_json::json!(false));
        assert!(rx_deny.await.unwrap().get("error").is_some());
        assert!(!app.prompts.iter().any(|p| p.name == "evolve-test-skill"));

        // Now turn on room auto: mutating skill create + patch + delete run immediately and refresh prompts.
        app.threads[0].meta.auto = true;
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({
                "op": "skill_manage",
                "room": 1,
                "action": "create",
                "scope": "project",
                "name": "evolve-test-skill",
                "description": "Test skill",
                "content": "Step 1: check"
            }),
            tx,
        ));
        assert!(app.threads[0].approvals.is_empty());
        assert!(rx.await.unwrap()["text"].as_str().unwrap().contains("created project skill"));
        assert!(app.prompts.iter().any(|p| p.name == "evolve-test-skill"));

        // Read-only skill read works.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "skill_manage", "room": 1, "action": "read", "scope": "project", "name": "evolve-test-skill"}),
            tx,
        ));
        assert!(rx.await.unwrap()["text"].as_str().unwrap().contains("Step 1: check"));

        // Patch updates version.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({
                "op": "skill_manage",
                "room": 1,
                "action": "patch",
                "scope": "project",
                "name": "evolve-test-skill",
                "old": "Step 1: check",
                "new": "Step 1: verify"
            }),
            tx,
        ));
        assert!(rx.await.unwrap()["text"].as_str().unwrap().contains("to v2"));

        // Delete removes skill and refreshes prompts.
        let (tx, rx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "skill_manage", "room": 1, "action": "delete", "scope": "project", "name": "evolve-test-skill"}),
            tx,
        ));
        assert!(rx.await.unwrap()["text"].as_str().unwrap().contains("deleted project skill"));
        assert!(!app.prompts.iter().any(|p| p.name == "evolve-test-skill"));

        // Readable labels in kiln_tool_label.
        assert_eq!(kiln_tool_label("mcp__kiln__memory_manage".into(), "upsert".into()).0, "memory");
        assert_eq!(kiln_tool_label("mcp__kiln__skill_manage".into(), "read".into()).0, "skill");
        assert_eq!(kiln_tool_label("run mcp_kiln_bash".into(), "cargo test".into()), ("Bash".into(), "cargo test".into()));
        assert_eq!(kiln_tool_label("use_tool".into(), "kiln__read".into()), ("Read".into(), String::new()));
    }

    #[tokio::test]
    async fn tool_call_requires_approval_for_outside_cwd_read_and_glob() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let outside = tmp.path().join("outside.txt");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("inside.txt"), "safe content").unwrap();
        std::fs::write(&outside, "outside content").unwrap();

        let store = Store::at(tmp.path().join("kiln.db")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), repo.clone(), tx, Some(store));
        let mut meta = test_meta(1, "Tool Room", None, None);
        meta.cwd = repo.clone();
        app.threads.push(Thread::new(meta, Vec::new(), true));
        app.welcome = false;
        app.focus = 0;

        // Inside-cwd read and relative glob run immediately without approval.
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "read", "room": 1, "path": "inside.txt"}),
            rtx,
        ));
        assert!(app.threads[0].approvals.is_empty());
        assert!(rrx.await.unwrap()["text"].as_str().unwrap().contains("safe content"));

        let (gtx, grx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "glob", "room": 1, "pattern": "*.txt"}),
            gtx,
        ));
        assert!(app.threads[0].approvals.is_empty());
        assert!(grx.await.unwrap()["text"].as_str().unwrap().contains("inside.txt"));

        // Outside-cwd read asks for approval.
        let (otx, orx) = tokio::sync::oneshot::channel();
        app.on_msg(Msg::Delegate(
            serde_json::json!({"op": "read", "room": 1, "path": outside.to_str().unwrap()}),
            otx,
        ));
        assert_eq!(app.threads[0].approvals.len(), 1);
        let req = app.threads[0].approvals.pop_front().unwrap();
        assert!(req.title.contains("outside the project"), "{}", req.title);
        app.tool_answer(req.token["kiln_tool"].as_u64().unwrap(), &serde_json::json!(false));
        assert!(orx.await.unwrap().get("error").is_some());

        // Unsafe glob patterns with leading `/`, `..`, or `~/` ask for approval.
        for pat in ["/*", "../*", "~/*"] {
            let (ptx, prx) = tokio::sync::oneshot::channel();
            app.on_msg(Msg::Delegate(
                serde_json::json!({"op": "glob", "room": 1, "pattern": pat}),
                ptx,
            ));
            assert_eq!(app.threads[0].approvals.len(), 1, "glob {pat} should require approval");
            let req = app.threads[0].approvals.pop_front().unwrap();
            assert!(req.title.contains("outside the project"), "{}", req.title);
            app.tool_answer(req.token["kiln_tool"].as_u64().unwrap(), &serde_json::json!(false));
            assert!(prx.await.unwrap().get("error").is_some());
        }
    }

    #[test]
    fn parse_compare_args_handles_flags_and_verify_cmds() {
        use crate::harness::Mode;
        let a = parse_compare_args("fix the bug", Mode::Sequential, 1).unwrap();
        assert_eq!((a.k, a.mode, a.verify_cmd.as_deref(), a.task.as_str()), (1, Mode::Sequential, None, "fix the bug"));

        let b = parse_compare_args("k=3 parallel fix the bug", Mode::Sequential, 1).unwrap();
        assert_eq!((b.k, b.mode, b.verify_cmd.as_deref(), b.task.as_str()), (3, Mode::Parallel, None, "fix the bug"));

        let c = parse_compare_args("k=2 sequential check: \"cargo test -q\" fix the bug", Mode::Sequential, 1).unwrap();
        assert_eq!((c.k, c.mode, c.verify_cmd.as_deref(), c.task.as_str()), (2, Mode::Sequential, Some("cargo test -q"), "fix the bug"));

        let d = parse_compare_args("k=2 parallel fix the bug check: cargo test -q", Mode::Sequential, 1).unwrap();
        assert_eq!((d.k, d.mode, d.verify_cmd.as_deref(), d.task.as_str()), (2, Mode::Parallel, Some("cargo test -q"), "fix the bug"));

        let e = parse_compare_args("check: pytest fix the bug", Mode::Sequential, 1).unwrap();
        assert_eq!((e.k, e.mode, e.verify_cmd.as_deref(), e.task.as_str()), (1, Mode::Sequential, Some("pytest"), "fix the bug"));

        assert!(parse_compare_args("k=0 fix", Mode::Sequential, 1).is_err());
    }

    #[tokio::test]
    async fn evolve_now_adopts_the_reflected_harness() {
        let tmp = tempfile::tempdir().unwrap();
        // Supports OpenCode/Agy/Acp in addition to Claude/Codex.
        let (mut app, _rx, _guard) = setup_evolve_test_app(&tmp, Kind::OpenCode);
        app.slash("evolve now k=2 parallel check: \"true\" improve error handling");
        let comp = app.comparisons.get(&1).expect("comparison should start");
        let serial = comp.serial;
        let project = comp.project.clone();
        comp.worker.abort();

        app.experiment_update(1, serial, crate::harness::Update::Source("Isolated scratch workspace".into()));
        app.experiment_update(1, serial, crate::harness::Update::Started(2));
        app.experiment_update(
            1,
            serial,
            crate::harness::Update::Evidence { stage: 2, answer: "probed candidate".into(), cost: 0.25 },
        );
        assert!((app.threads[0].meta.spend - 0.25).abs() < 1e-6);

        let next = crate::harness::Components {
            instructions: "Read failing test output before editing.".into(),
            tool_guidance: "Use grep to locate handlers.".into(),
            guardrails: "Do not skip error checks.".into(),
            subagent_policy: "Single worker per module.".into(),
            meta_prompt: "Prefer minimal diff.".into(),
        };
        app.experiment_update(
            1,
            serial,
            crate::harness::Update::Finished(Ok(Some((next.to_json(), "Verify failures first".into())))),
        );
        assert!(!app.comparisons.contains_key(&1));

        let (bundle, rev) = app.store.as_ref().unwrap().load_harness(&project).unwrap().unwrap();
        assert_eq!(rev, 1);
        assert_eq!(bundle.instructions, "Read failing test output before editing.");
        assert_eq!(bundle.tool_guidance, "Use grep to locate handlers.");
        assert_eq!(bundle.guardrails, "Do not skip error checks.");
        assert_eq!(bundle.subagent_policy, "Single worker per module.");
        assert_eq!(bundle.meta_prompt, "Prefer minimal diff.");
        assert_eq!(bundle.lessons.len(), 1);
        assert_eq!(bundle.lessons[0].verdict, "ADOPT");
        assert_eq!(bundle.lessons[0].task, "improve error handling");
        assert_eq!(bundle.lessons[0].lesson, "Verify failures first");

        let history = app.store.as_ref().unwrap().harness_history(&project, 10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].3, "evolve");
    }

    #[tokio::test]
    async fn evolve_memory_and_skills_slash_commands_work() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx, _guard) = setup_evolve_test_app(&tmp, Kind::Claude);

        // Learning is not a switch. /evolve on|off|now only say so.
        app.slash("evolve on");
        let said = app.flash.as_ref().map(|(s, _)| s.clone()).unwrap_or_default();
        assert!(said.contains("already learns"), "{said}");
        assert_eq!(parse_k_flag("k=0"), None);
        assert_eq!(parse_k_flag("k=1"), Some(1));
        assert_eq!(parse_k_flag("k=16"), Some(16));
        assert_eq!(parse_k_flag("k=99"), Some(16));

        app.slash("evolve k=99");
        assert_eq!(app.evolve_k, 16);
        app.slash("evolve k=3");
        assert_eq!(app.evolve_k, 3);
        app.slash("evolve parallel");
        assert_eq!(app.evolve_mode, crate::harness::Mode::Parallel);
        app.slash("evolve sequential");
        assert_eq!(app.evolve_mode, crate::harness::Mode::Sequential);

        // Seed 2 revisions and test /evolve history + /evolve rollback 1
        let key = app.harness_key(&Kind::Claude, tmp.path());
        let v1 = crate::store::HarnessBundle { instructions: "V1 instructions".into(), ..Default::default() };
        let v2 = crate::store::HarnessBundle { instructions: "V2 instructions".into(), ..Default::default() };
        let store = app.store.as_ref().unwrap();
        assert_eq!(store.adopt_harness(&key, 0, &v1, "lesson one", "compare").unwrap(), Some(1));
        assert_eq!(store.adopt_harness(&key, 1, &v2, "lesson two", "evolve").unwrap(), Some(2));

        app.slash("evolve history");
        let notice = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected Notice, got {other:?}"),
        };
        assert!(notice.contains("v2 [evolve]") && notice.contains("v1 [compare]"), "{notice}");

        app.slash("evolve rollback 1");
        let (loaded, rev) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert_eq!(rev, 3);
        assert_eq!(loaded.instructions, "V1 instructions");

        // /evolve rollback must not fall through to the plain project key.
        let plain_proj = app.project_for(tmp.path());
        let plain_v1 = crate::store::HarnessBundle { instructions: "Plain v1".into(), ..Default::default() };
        let plain_v2 = crate::store::HarnessBundle { instructions: "Plain v2".into(), ..Default::default() };
        let store = app.store.as_ref().unwrap();
        assert_eq!(store.adopt_harness(&plain_proj, 0, &plain_v1, "plain1", "compare").unwrap(), Some(1));
        assert_eq!(store.adopt_harness(&plain_proj, 1, &plain_v2, "plain2", "compare").unwrap(), Some(2));
        // Revision 99 does not exist on key; revision 2 exists on plain_proj, and revision 4 only if created.
        // Test with revision 4 on plain_proj while key is at revision 3.
        assert_eq!(store.adopt_harness(&plain_proj, 2, &plain_v1, "plain3", "compare").unwrap(), Some(3));
        assert_eq!(store.adopt_harness(&plain_proj, 3, &plain_v2, "plain4", "compare").unwrap(), Some(4));
        app.slash("evolve rollback 4");
        let flash = app.flash.as_ref().map(|(s, _)| s.as_str()).unwrap_or("");
        assert!(flash.contains("not found"), "expected not found flash, got: {flash:?}");
        let (_, key_rev_after) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert_eq!(key_rev_after, 3, "room key revision must stay unchanged");
        let (_, plain_rev_after) = app.store.as_ref().unwrap().load_harness(&plain_proj).unwrap().unwrap();
        assert_eq!(plain_rev_after, 4, "plain project key must not be rolled back by room rollback");

        // /memory add|list|show|rm
        app.slash("memory add db sqlite wal");
        app.slash("memory list");
        let mem_list = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected Notice, got {other:?}"),
        };
        assert!(mem_list.contains("db: sqlite wal"), "{mem_list}");

        app.slash("memory show db");
        let mem_show = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected Notice, got {other:?}"),
        };
        assert!(mem_show.contains("sqlite wal"), "{mem_show}");

        app.slash("memory rm db");
        let proj_scope = app.project_scope(tmp.path());
        assert!(crate::memory::read_memory(&proj_scope).unwrap().is_empty());

        // /skills list
        crate::memory::create_skill(
            &proj_scope,
            "deploy-check",
            &crate::memory::SkillDraft {
                name: "deploy-check".into(),
                description: "Verify deploy steps".into(),
                tags: vec![],
                body: "Check status".into(),
            },
        )
        .unwrap();
        app.slash("skills list");
        let sk_list = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected Notice, got {other:?}"),
        };
        assert!(sk_list.contains("/deploy-check") && sk_list.contains("Verify deploy steps"), "{sk_list}");
    }

    #[tokio::test]
    async fn auto_evolve_proposals_card_approval_and_auto_adopt() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx, _guard) = setup_evolve_test_app(&tmp, Kind::Claude);
        let key = app.harness_key(&Kind::Claude, tmp.path());
        let base = default_harness_bundle();

        let raw_json = "```json\n{\"adopt\": true, \"lesson\": \"Check exit code\", \"guardrails\": \"Always inspect stderr\"}\n```";
        let (proposed, lesson) = parse_evolve_proposal(raw_json, &base, "fix ci", 0).unwrap();
        assert_eq!(lesson, "Check exit code");
        assert_eq!(proposed.guardrails, "Always inspect stderr");
        assert_eq!(proposed.lessons.len(), 1);
        assert!(parse_evolve_proposal("{\"adopt\": false}", &base, "fix ci", 0).is_none());

        // 1. Non-auto room posts a standing::Card and waits for user yes/no without waking agent.
        let (dummy_tx, mut dummy_rx) = tokio::sync::mpsc::unbounded_channel();
        app.threads[0].tx = Some(dummy_tx);
        let h1 = tokio::spawn(async {}).abort_handle();
        app.evolve_jobs.insert(1, (10, h1));
        app.on_msg(Msg::EvolveProposal {
            room: 1,
            serial: 10,
            project: key.clone(),
            expected_rev: 0,
            result: Ok(Some((proposed.clone(), lesson.clone()))),
        });
        assert_eq!(app.cards.len(), 1);
        assert_eq!(app.cards[0].question, "Adopt evolved harness v1?");
        let bullets = &app.cards[0].bullets;
        assert!(bullets.iter().any(|b| b.contains("Check exit code")), "{bullets:?}");
        assert!(bullets.iter().any(|b| b.contains("guardrails:") && b.contains("Always inspect stderr")), "{bullets:?}");
        assert!(!bullets.iter().any(|b| b.contains("instructions:")), "{bullets:?}");

        // Component update diff summary includes old -> new for each changed component.
        let mut prev_diff = base.clone();
        prev_diff.instructions = "Old instruction".into();
        let mut next_diff = prev_diff.clone();
        next_diff.instructions = "New instruction".into();
        next_diff.tool_guidance = "Use rg first".into();
        next_diff.subagent_policy = "Cap workers at 2".into();
        next_diff.meta_prompt = "Keep patches tiny".into();
        let diff_bullets = evolve_proposal_bullets(&prev_diff, &next_diff, "Tighten guidance");
        assert!(diff_bullets[0].contains("Tighten guidance"), "{diff_bullets:?}");
        assert!(diff_bullets.iter().any(|b| b.contains("instructions: Old instruction -> New instruction")), "{diff_bullets:?}");
        assert!(diff_bullets.iter().any(|b| b.contains("tool_guidance: + Use rg first")), "{diff_bullets:?}");
        assert!(diff_bullets.iter().any(|b| b.contains("subagent_policy: + Cap workers at 2")), "{diff_bullets:?}");
        assert!(diff_bullets.iter().any(|b| b.contains("meta_prompt: + Keep patches tiny")), "{diff_bullets:?}");
        assert!(!diff_bullets.iter().any(|b| b.contains("guardrails:")), "{diff_bullets:?}");
        let cid = app.cards[0].id;
        app.answer_card(cid, "yes");
        assert!(app.cards.is_empty());
        assert!(dummy_rx.try_recv().is_err(), "answering evolve card must not prompt the agent");
        let (loaded, rev) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert_eq!(rev, 1);
        assert_eq!(loaded.guardrails, "Always inspect stderr");

        // 2. Auto room adopts directly without posting a card.
        app.threads[0].meta.auto = true;
        let mut next_bundle = loaded.clone();
        next_bundle.tool_guidance = "Prefer cargo test -q".into();
        let h2 = tokio::spawn(async {}).abort_handle();
        app.evolve_jobs.insert(1, (11, h2));
        app.on_msg(Msg::EvolveProposal {
            room: 1,
            serial: 11,
            project: key.clone(),
            expected_rev: 1,
            result: Ok(Some((next_bundle, "Use quiet tests".into()))),
        });
        assert!(app.cards.is_empty());
        let (loaded2, rev2) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert_eq!(rev2, 2);
        assert_eq!(loaded2.tool_guidance, "Prefer cargo test -q");

        // 3. Concurrency guard prevents spawning a duplicate auto-evolve check on the same room.
        app.threads[0].failed = true;
        let h3 = tokio::spawn(async {}).abort_handle();
        app.evolve_jobs.insert(1, (99, h3));
        app.maybe_auto_evolve(0);
        assert_eq!(app.evolve_jobs.get(&1).map(|(s, _)| *s), Some(99));
    }

    #[tokio::test]
    async fn a_witnessed_command_is_saved_without_a_model_call() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx, _guard) = setup_evolve_test_app(&tmp, Kind::Claude);
        let key = app.harness_key(&Kind::Claude, tmp.path());

        app.threads[0].push(Block::User("look".into()));
        app.threads[0].push(Block::Tool {
            id: "ok".into(),
            title: "Bash".into(),
            detail: "cargo test -q".into(),
            state: ToolState::Ok,
            output: "ok".into(),
        });
        app.maybe_auto_evolve(0);
        assert!(app.store.as_ref().unwrap().load_harness(&key).unwrap().is_none());
        assert!(app.evolve_jobs.is_empty());

        app.threads[0].push(Block::User("fix".into()));
        app.threads[0].push(Block::Tool {
            id: "bad".into(),
            title: "Bash".into(),
            detail: "cargo test -q".into(),
            state: ToolState::Failed,
            output: "fail".into(),
        });
        app.threads[0].push(Block::Tool {
            id: "good".into(),
            title: "Bash".into(),
            detail: "cargo test -q".into(),
            state: ToolState::Ok,
            output: "ok".into(),
        });
        app.maybe_auto_evolve(0);
        assert!(app.evolve_jobs.is_empty());
        let (bundle, rev) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert_eq!(rev, 1);
        assert_eq!(bundle.procedures[0].witness, "cargo test -q");
        assert!(bundle.instructions.is_empty(), "{}", bundle.instructions);
        let notice = match app.threads[0].blocks.iter().rev().find(|b| matches!(b, Block::Notice(_))) {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("{other:?}"),
        };
        assert!(notice.contains("harness v1"), "{notice}");

        let spec = app.prepare_spec(0);
        let procedures = spec.harness.and_then(|h| h.procedures).unwrap();
        assert!(procedures.contains("cargo test -q"), "{procedures}");

        app.threads[0].push(Block::User("again".into()));
        app.threads[0].push(Block::Tool {
            id: "f1".into(),
            title: "run".into(),
            detail: "cargo test -q".into(),
            state: ToolState::Failed,
            output: "no".into(),
        });
        app.maybe_auto_evolve(0);
        app.threads[0].push(Block::User("again 2".into()));
        app.threads[0].push(Block::Tool {
            id: "f2".into(),
            title: "run".into(),
            detail: "cargo test -q".into(),
            state: ToolState::Failed,
            output: "no".into(),
        });
        app.maybe_auto_evolve(0);
        let (bundle, _) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert!(bundle.procedures[0].retired);
        let spec = app.prepare_spec(0);
        assert!(spec.harness.and_then(|h| h.procedures).is_none());

        app.threads[0].meta.drive = Some(crate::drive::Drive::Goal {
            text: "ship it".into(),
            check: Some("kiln --version".into()),
            turns: 1,
            budget: 4,
            status: "checking".into(),
            paused: false,
        });
        app.goal_checked(0, true, "kiln 0.1.3".into());
        let (bundle, _) = app.store.as_ref().unwrap().load_harness(&key).unwrap().unwrap();
        assert!(bundle.procedures.iter().any(|p| p.witness == "kiln --version"));
        assert!(app.threads[0].meta.drive.is_none());
    }

    #[tokio::test]
    async fn prepare_isolated_evolve_dir_isolates_live_workspace() {
        let non_git = tempfile::tempdir().unwrap();
        let (_g1, iso_plain) = prepare_isolated_evolve_dir(non_git.path()).await.unwrap();
        assert_ne!(iso_plain, non_git.path());
        assert!(!iso_plain.starts_with(non_git.path()));

        let repo = tempfile::tempdir().unwrap();
        let git_ok = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(repo.path())
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(git_ok(&["init", "-q"]));
        std::fs::write(repo.path().join("committed.txt"), "clean\n").unwrap();
        assert!(git_ok(&["add", "committed.txt"]));
        assert!(git_ok(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "init"]));
        std::fs::write(repo.path().join("dirty.txt"), "uncommitted\n").unwrap();

        let (_g2, iso_git) = prepare_isolated_evolve_dir(repo.path()).await.unwrap();
        assert_ne!(iso_git, repo.path());
        assert!(!iso_git.starts_with(repo.path()));
        assert_eq!(std::fs::read_to_string(iso_git.join("committed.txt")).unwrap(), "clean\n");
        assert!(!iso_git.join("dirty.txt").exists());
        std::fs::write(iso_git.join("committed.txt"), "mutated\n").unwrap();
        assert_eq!(std::fs::read_to_string(repo.path().join("committed.txt")).unwrap(), "clean\n");
    }

    #[tokio::test]
    async fn agy_hydrogen_exposes_and_applies_thinking_levels() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.installed = vec![("agy".into(), true)];
        app.discovering.insert("agy".into());
        app.catalog.insert(
            "agy".into(),
            vec![ModelInfo {
                id: "gemini-4-hydrogen".into(),
                label: "Gemini 4 Hydrogen".into(),
                desc: String::new(),
                efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                default_effort: Some("high".into()),
            }],
        );
        app.new_thread(Kind::Agy, None, false, false, None);
        app.open_menu(MenuKind::Model);

        app.menu_click(crate::menu::TAB + 1);
        let menu = app.menu.as_ref().unwrap();
        let data = app.menu_data(menu);
        assert_eq!(data.efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(menu.effort.as_deref(), Some("high"));

        app.use_model("agy", "gemini-4-hydrogen", Some("medium".into()));
        assert_eq!(app.threads[0].meta.model.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(app.threads[0].meta.effort.as_deref(), Some("medium"));
        assert!(app.threads[0].blocks.iter().all(|b| !matches!(b, Block::Notice(s) if s.contains("doesn't take a reasoning level"))));

        let (tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        app.threads[0].tx = Some(tx);
        app.use_model("agy", "gemini-4-hydrogen", Some("xhigh".into()));
        assert_eq!(app.threads[0].meta.effort.as_deref(), Some("xhigh"));
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::SetEffort(ref e)) if e == "xhigh"));
    }

    #[tokio::test]
    async fn selecting_agy_under_new_opens_model_picker_on_agy_tab() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.installed = vec![("claude".into(), true), ("agy".into(), true)];
        app.discovering.insert("claude".into());
        app.discovering.insert("agy".into());
        app.auth.insert("claude".into(), crate::connect::Status::Subscription);
        app.auth.insert("agy".into(), crate::connect::Status::External);
        app.catalog.insert(
            "claude".into(),
            vec![ModelInfo {
                id: "opus".into(),
                label: "Opus".into(),
                desc: String::new(),
                efforts: vec!["low".into(), "medium".into()],
                default_effort: Some("medium".into()),
            }],
        );
        app.catalog.insert(
            "agy".into(),
            vec![ModelInfo {
                id: "gemini-4-hydrogen".into(),
                label: "Gemini 4 Hydrogen".into(),
                desc: String::new(),
                efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                default_effort: Some("high".into()),
            }],
        );

        app.click(Hit::Connect(1), 0, 0);
        assert!(!app.welcome);
        assert_eq!(app.threads.len(), 1);
        assert_eq!(app.threads[0].meta.kind, Kind::Agy);
        let menu = app.menu.as_ref().expect("model picker should open");
        assert_eq!(menu.kind, MenuKind::Model);
        assert_eq!(menu.tab, 2);
        let data = app.menu_data(menu);
        assert_eq!(data.efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(menu.effort.as_deref(), Some("high"));

        app.threads[0].push(Block::User("keep me".into()));
        app.welcome = true;
        app.menu = None;
        app.click(Hit::ConnectCard(0), 0, 0);
        assert!(!app.welcome);
        assert!(app.menu.is_none());
        assert_eq!(app.threads.len(), 2);
        assert_eq!(app.threads[1].meta.kind, Kind::Claude);
    }

    #[tokio::test]
    async fn folder_picker_starts_chats_in_the_selected_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("kiln.db");
        let launch = tmp.path().canonicalize().unwrap();
        let final_project = launch.join("Final Project");
        let other_project = launch.join("Another project");
        std::fs::create_dir(&final_project).unwrap();
        std::fs::create_dir(&other_project).unwrap();
        let (mut app, _) = test_app(launch.clone());
        app.store = Some(Store::at(db.clone()).unwrap());
        app.installed = vec![("folder-test".into(), true)];
        app.agents.insert("folder-test".into(), vec![launch.join("no-test-binary").display().to_string()]);
        app.discovering.insert("folder-test".into());

        app.input = "unsent draft".into();
        app.cursor = app.input.len();
        app.click(Hit::Folders(Folders::New), 0, 0);
        app.menu_click(1);
        assert!(matches!(app.menu.as_ref().unwrap().kind, MenuKind::Folders(Folders::Path(None))));
        app.on_event(Event::Paste(format!("\"{}\"", final_project.display())));
        assert_eq!(app.input, "unsent draft");
        app.menu_click(0);
        let project = app.folders[0].id;
        assert_eq!(app.folders[0].name, "Final Project");
        assert_eq!(app.folders[0].cwd.as_deref(), Some(final_project.as_path()));
        app.menu_click(0);
        app.menu_click(0);
        let id = app.focused().unwrap().meta.id;
        assert_eq!(app.focused().unwrap().meta.folder, Some(project));
        assert_eq!(app.prepare_spec(app.focus).cwd, final_project);
        assert_eq!(app.menu.as_ref().unwrap().kind, MenuKind::Model);

        app.slash("folder new");
        app.menu_click(0);
        app.on_event(Event::Paste("Research notes".into()));
        app.menu_click(0);
        let notes = app.folders[1].id;
        app.menu_click(0);
        app.menu_click(0);
        let notes_room = app.focused().unwrap().meta.id;
        assert_eq!(app.prepare_spec(app.focus).cwd, launch);
        assert_eq!(app.focused().unwrap().meta.folder, Some(notes));

        app.move_room_to_folder(notes_room, Some(project));
        assert_eq!(app.focused().unwrap().meta.folder, Some(notes));

        app.save_folder_path(None, other_project.to_str().unwrap());
        let other = app.folders[2].id;
        app.start_folder_room(other, "folder-test");
        assert_eq!(app.prepare_spec(app.focus).cwd, other_project);
        assert_eq!(app.focused().unwrap().meta.folder, Some(other));
        app.set_focus(app.idx(id).unwrap());
        assert_eq!(app.prepare_spec(app.focus).cwd, final_project);

        std::fs::rename(&other_project, launch.join("Moved project")).unwrap();
        let count = app.threads.len();
        app.start_folder_room(other, "folder-test");
        assert_eq!(app.threads.len(), count, "never start in the launch directory as a fallback");
        assert!(app.flash.as_ref().is_some_and(|(s, _)| s.contains("Project directory not found")));
        app.toggle_folder(project);
        app.save_all();
        let saved = Store::at(db).unwrap();
        assert!(saved.folders().unwrap()[0].collapsed);
        assert_eq!(saved.load_room(id).unwrap()[0].0.cwd, final_project);
        assert_eq!(saved.load_room(id).unwrap()[0].0.folder, Some(project));
    }

    #[tokio::test]
    async fn linking_project_opens_existing_chat_history_from_another_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let launch = tmp.path().canonicalize().unwrap();
        let db = launch.join("kiln.db");
        let project = launch.join("Capstone");
        let subdir = project.join("src");
        let nested_repo = project.join("other-repo");
        let other = launch.join("Capstone-notes");
        for dir in [&subdir, &nested_repo.join(".git"), &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let mut s = Store::at(db.clone()).unwrap();
        let notes = s.add_folder("Notes", None).unwrap();
        let mut old = test_meta(1, "Original chat", None, None);
        old.cwd = subdir.clone();
        old.session = Some("original-session".into());
        s.save_at(&old, &[Block::User("original question".into()), Block::Assistant("original answer".into())], Some(0), 10).unwrap();
        let mut lane = test_meta(2, "Side chat", Some(old.id), Some("Side chat"));
        lane.cwd = subdir.clone();
        s.save_at(&lane, &[Block::User("lane history".into())], Some(0), 11).unwrap();
        for (id, cwd, folder) in [(3, &project, Some(notes)), (4, &project, None), (5, &nested_repo, None)] {
            let mut m = test_meta(id, "Other chat", None, None);
            m.cwd = cwd.clone();
            m.folder = folder;
            s.save_at(&m, &[Block::User("other question".into())], Some(0), id + 10).unwrap();
        }
        s.set_archived(4, true).unwrap();
        for id in 6..=45 {
            let mut m = test_meta(id, "Another project chat", None, None);
            m.cwd = other.clone();
            s.save_at(&m, &[Block::User("unrelated".into())], Some(0), id + 10).unwrap();
        }

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), launch.clone(), tx.clone(), Some(s));
        assert!(app.idx(old.id).is_none(), "the old chat is outside the recent list");
        app.save_folder_path(None, project.to_str().unwrap());
        let folder = app.folders.last().unwrap().id;
        let menu = app.folder_data(Folders::Open(folder), "Original chat");
        assert_eq!(menu.items.len(), 1);
        app.act(menu.items[0].act.clone(), None);
        let room = app.focused().unwrap();
        assert_eq!(room.meta.id, old.id);
        assert_eq!(room.meta.cwd, subdir);
        assert_eq!(room.meta.session, old.session);
        assert_eq!(room.updated, 10);
        assert!(matches!(&room.blocks[..], [Block::User(q), Block::Assistant(a)] if q == "original question" && a == "original answer"));
        let lane = app.idx(lane.id).unwrap();
        app.ensure_loaded(lane);
        assert!(matches!(&app.threads[lane].blocks[..], [Block::User(s)] if s == "lane history"));
        assert_eq!(app.threads[app.idx(45).unwrap()].meta.folder, None);

        let s = app.store.as_mut().unwrap();
        assert_eq!(s.load_room(3).unwrap()[0].0.folder, Some(notes));
        assert_eq!(s.archived().unwrap()[0].0, 4);
        assert_eq!(s.load_room(4).unwrap()[0].0.folder, None);
        assert_eq!(s.load_room(5).unwrap()[0].0.folder, None);
        let mut later = test_meta(46, "Later chat", None, None);
        later.cwd = project;
        s.save_at(&later, &[Block::User("later question".into())], Some(0), 56).unwrap();
        let menu = app.folder_data(Folders::Open(folder), "Add existing Kiln chats");
        assert_eq!(menu.items.len(), 1);
        app.act(menu.items[0].act.clone(), None);
        assert_eq!(app.threads[app.idx(later.id).unwrap()].meta.folder, Some(folder));
        assert!(app.next_id > later.id);
        app.save_all();
        drop(app);

        let mut app = App::new(Pal::night(), launch, tx, Some(Store::at(db).unwrap()));
        let menu = app.folder_data(Folders::Open(folder), "Original chat");
        app.act(menu.items[0].act.clone(), None);
        let room = app.focused().unwrap();
        assert_eq!(room.meta.folder, Some(folder));
        assert!(matches!(&room.blocks[..], [Block::User(_), Block::Assistant(a)] if a == "original answer"));
    }

    #[tokio::test]
    async fn moving_chat_changes_neither_agent_session_directory_nor_time() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _) = test_app(tmp.path().to_path_buf());
        let mut meta = test_meta(1, "My chat", None, None);
        meta.cwd = tmp.path().to_path_buf();
        meta.session = Some("saved-provider-session".into());
        app.threads.push(Thread::new(meta, vec![Block::User("old question".into())], true));
        app.threads[0].updated = 200;
        app.add_folder("Notes".into(), None).unwrap();
        app.room_menu = Some(RoomMenu { room: 1, x: 0, y: 0, sel: 0, confirm: false });
        app.room_menu_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        app.menu_click(0);
        let room = &app.threads[0];
        assert_eq!(room.meta.folder, Some(app.folders[0].id));
        assert_eq!(room.meta.session.as_deref(), Some("saved-provider-session"));
        assert_eq!(room.meta.cwd, tmp.path());
        assert_eq!(room.updated, 200);
        assert!(matches!(&room.blocks[..], [Block::User(s)] if s == "old question"));

        app.remove_folder(app.folders[0].id);
        assert_eq!(app.threads[0].meta.folder, None);
        assert_eq!(app.threads.len(), 1);
    }

    #[tokio::test]
    async fn video_slash_discovers_repo_videos_and_opens_relative_to_focused_room() {
        let launch = tempfile::tempdir().unwrap();
        let room_repo = tempfile::tempdir().unwrap();
        std::fs::write(launch.path().join("wrong_repo.mp4"), b"123").unwrap();
        std::fs::create_dir_all(room_repo.path().join("clips")).unwrap();
        std::fs::create_dir_all(room_repo.path().join("assets")).unwrap();
        std::fs::create_dir_all(room_repo.path().join(".git")).unwrap();
        std::fs::write(room_repo.path().join("clips/intro.mp4"), b"abcdef").unwrap();
        std::fs::write(room_repo.path().join("assets/demo.mov"), b"123456").unwrap();
        std::fs::write(room_repo.path().join(".git/skip.mp4"), b"1").unwrap();

        let (mut app, _) = test_app(launch.path().to_path_buf());
        let mut meta = test_meta(1, "Repo chat", None, None);
        meta.cwd = room_repo.path().to_path_buf();
        app.threads.push(Thread::new(meta, vec![], true));

        app.input = "/video".into();
        let data = app.menu_data(&Menu::new(MenuKind::Slash));
        let labels: Vec<_> = data.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["/video", "assets/demo.mov", "clips/intro.mp4"]);

        app.input = "/video intro".into();
        let filtered = app.menu_data(&Menu::new(MenuKind::Slash));
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].label, "clips/intro.mp4");
        assert_eq!(app.resolve_video_path("clips/intro.mp4"), room_repo.path().join("clips/intro.mp4"));

        app.input.clear();
        app.slash("video");
        let Some(menu) = app.menu.as_ref() else { panic!("expected video picker menu") };
        assert_eq!(menu.kind, MenuKind::Video);
        let picker = app.menu_data(menu);
        assert_eq!(picker.items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["assets/demo.mov", "clips/intro.mp4"]);

        let mut custom_menu = Menu::new(MenuKind::Video);
        custom_menu.query = "~/Movies/custom.mp4".into();
        let custom = app.menu_data(&custom_menu);
        assert_eq!(custom.items.len(), 1);
        assert_eq!(custom.items[0].label, "Open ~/Movies/custom.mp4");
    }

    #[tokio::test]
    async fn reload_preserves_last_prompt_times_order_and_focuses_newest_room() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("kiln.db");
        let now = unix_now();
        let old_ts = now.saturating_sub(500 * 86_400);
        let mid_ts = now.saturating_sub(3_600);
        let new_ts = now.saturating_sub(45);
        {
            let mut s = Store::at(db_path.clone()).unwrap();
            s.save_at(&test_meta(1, "Very old chat", None, None), &[Block::User("old".into())], Some(0), old_ts).unwrap();
            s.save_at(&test_meta(2, "Middle chat", None, None), &[Block::User("mid".into())], Some(0), mid_ts).unwrap();
            s.save_at(&test_meta(3, "Latest chat", None, None), &[Block::User("new".into())], Some(0), new_ts).unwrap();
        }

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), tmp.path().to_path_buf(), tx, Some(Store::at(db_path.clone()).unwrap()));
        assert_eq!(app.threads.len(), 3);
        assert_eq!(app.threads[app.focus].meta.id, 3);
        assert_eq!(app.focus, 2);
        assert_eq!(app.threads[0].updated, old_ts);
        assert_eq!(app.threads[1].updated, mid_ts);
        assert_eq!(app.threads[2].updated, new_ts);

        app.save_all();
        let reloaded = Store::at(db_path).unwrap().load().unwrap();
        let got: Vec<(u64, u64)> = reloaded.into_iter().map(|(m, u)| (m.id, u)).collect();
        assert_eq!(got, vec![(1, old_ts), (2, mid_ts), (3, new_ts)]);
    }

    #[tokio::test]
    async fn unused_empty_rooms_auto_remove_on_switch_close_new_and_save() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.store = Some(Store::at(tmp.path().join("kiln.db")).unwrap());
        app.installed = vec![("claude".into(), true), ("agy".into(), true)];
        app.auth.insert("claude".into(), crate::connect::Status::Subscription);
        app.auth.insert("agy".into(), crate::connect::Status::External);

        let r0 = app.new_thread(Kind::Claude, None, false, false, None);
        app.threads[r0].push(Block::User("real chat".into()));
        app.save(r0);

        let _r1 = app.new_thread(Kind::Agy, None, false, false, None);
        app.use_model("agy", "gemini-4-hydrogen", Some("high".into()));
        assert_eq!(app.threads.len(), 2);
        app.set_focus(0);
        assert_eq!(app.threads.len(), 1);
        assert_eq!(app.threads[0].meta.kind, Kind::Claude);
        assert_eq!(app.store.as_ref().unwrap().load().unwrap().len(), 1);

        let r_draft = app.new_thread(Kind::Agy, None, false, false, None);
        assert_eq!(r_draft, 1);
        app.input = "wip prompt".into();
        app.set_focus(0);
        assert_eq!(app.threads.len(), 2);

        let r_close = app.new_thread(Kind::Agy, None, false, false, None);
        assert_eq!(r_close, 2);
        app.remove_room(r_close, true);
        assert_eq!(app.threads.len(), 2);
        assert!(app.store.as_ref().unwrap().archived().unwrap().is_empty());

        app.new_thread(Kind::Agy, None, false, false, None);
        assert_eq!(app.threads.len(), 3);
        app.click(Hit::NewMenu, 0, 0);
        assert_eq!(app.threads.len(), 2);

        app.new_thread(Kind::Agy, None, false, false, None);
        assert_eq!(app.threads.len(), 3);
        app.save_all();
        assert_eq!(app.threads.len(), 2);
        assert_eq!(app.store.as_ref().unwrap().load().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn archiving_a_side_chat_leaves_the_room() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("kiln.db");
        {
            let mut s = Store::at(db.clone()).unwrap();
            s.save(&test_meta(1, "room", None, None), &[Block::User("hello".into())], Some(0)).unwrap();
            s.save(&test_meta(2, "pricing notes", Some(1), None), &[Block::User("only the side".into())], Some(0)).unwrap();
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), tmp.path().to_path_buf(), tx, Some(Store::at(db.clone()).unwrap()));
        assert_eq!(app.threads.len(), 2);
        let lane = app.threads.iter().position(|t| t.meta.id == 2).unwrap();
        app.remove_room(lane, true);
        assert_eq!(app.threads.len(), 1);
        assert_eq!(app.threads[0].meta.id, 1);
        let archived = app.store.as_ref().unwrap().archived().unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].0, 2);
        assert!(archived[0].1.contains("pricing notes"), "{}", archived[0].1);
        let loaded = Store::at(db.clone()).unwrap().load().unwrap();
        assert!(loaded.iter().all(|(m, _)| m.id != 2));
        assert!(loaded.iter().any(|(m, _)| m.id == 1));
        app.restore_room(2);
        assert!(app.threads.iter().any(|t| t.meta.id == 1));
        let side = app.threads.iter().find(|t| t.meta.id == 2).unwrap();
        assert_eq!(side.meta.parent, Some(1));
        // A side chat archived on its own stays archived when the room comes back.
        let lane = app.threads.iter().position(|t| t.meta.id == 2).unwrap();
        app.remove_room(lane, true);
        let room = app.threads.iter().position(|t| t.meta.id == 1).unwrap();
        app.remove_room(room, true);
        app.restore_room(1);
        assert!(app.threads.iter().any(|t| t.meta.id == 1));
        assert!(app.threads.iter().all(|t| t.meta.id != 2));
    }

    #[test]
    fn video_command_reports_a_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.slash("video /no/such/clip.mp4");
        let msg = app.flash.as_ref().map(|f| f.0.as_str()).unwrap_or("");
        assert!(msg.contains("no such video"), "{msg}");
        assert!(app.video.is_none());
    }

    #[test]
    fn scene_commands_autocomplete_and_animate() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.motion_ok = true;

        app.input = "/scene".into();
        let bare = app.slash_data();
        for name in ["dusk", "dawn", "ember", "storm", "night", "aurora", "peaks", "dunes", "sea", "beach", "jungle", "city"] {
            let it = bare.items.iter().find(|it| it.label == name).unwrap_or_else(|| panic!("missing /scene swatch {name}"));
            assert!(it.dot.is_some(), "{name} has no colour");
        }
        let palette = app.palette_data(&Menu::new(MenuKind::Palette));
        assert!(palette.items.iter().any(|it| it.label.starts_with("Landscape")), "palette should open the skies");

        app.input = "/scene ".into();
        let data = app.slash_data();
        for name in ["dusk", "dawn", "ember", "storm", "night", "aurora", "peaks", "dunes", "sea", "beach", "jungle", "city", "next", "mix", "on", "off"] {
            assert!(data.items.iter().any(|it| it.label == name), "missing /scene completion {name}");
        }

        app.slash("scene aurora");
        assert!(app.scenery);
        assert_eq!(app.scene_pin, crate::scene::by_name("aurora"));
        assert!(app.art_moving());
        assert!(app.scene_paint(None).is_some());

        app.slash("scene next");
        assert_eq!(app.scene_pin, crate::scene::by_name("peaks"));
        app.slash("scene dunes");
        assert_eq!(app.scene_pin, crate::scene::by_name("dunes"));
        app.slash("scene sea");
        assert_eq!(app.scene_pin, crate::scene::by_name("sea"));
        app.slash("scene mix");
        assert!(app.scene_pin.is_none());

        app.slash("scene off");
        assert!(!app.scenery);
        assert!(app.art_moving());
        assert!(app.scene_paint(None).is_some());

        app.slash("scene on");
        assert!(app.scenery);
        assert!(app.art_moving());

        // Ambient room animation wakes tick while active even without busy agents.
        app.welcome = false;
        app.tick_look();
        assert!(app.animating());
    }

    #[test]
    fn a_second_scene_blends_from_the_sky_on_screen() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.scenery = true;
        app.motion_ok = true;
        app.welcome = false;
        let dusk = crate::scene::by_name("dusk").unwrap();
        let night = crate::scene::by_name("night").unwrap();
        app.scene_pin = Some(dusk);
        app.tick_look();
        app.scene_fade = None;

        app.slash("scene dawn");
        app.slash("scene night");

        let paint = app.scene_paint(None).expect("blend");
        assert_eq!(paint.look.variant, night);
        let from = paint.from.expect("sky-to-sky keeps the sky being left");
        assert_eq!(from.variant, dusk, "a second switch starts from the sky on screen, not the one just asked for");
        assert!(paint.mix < 0.05, "mix {}", paint.mix);
        assert!((paint.strength - 1.0).abs() < 0.001, "strength {}", paint.strength);
        assert!(app.art_moving());

        app.look_at = Instant::now() - Duration::from_millis(250);
        app.tick_look();
        let paint = app.scene_paint(None).expect("still blending");
        assert!(paint.mix > 0.5, "mix {}", paint.mix);
        assert!(paint.strength > 0.99, "strength {}", paint.strength);
        assert!(paint.from.is_some());
        assert_eq!(paint.look.variant, night);

        app.look_at = Instant::now() - Duration::from_millis(250);
        app.tick_look();
        assert!(app.scene_fade.is_none());
        let paint = app.scene_paint(None).expect("sky stays");
        assert!(paint.from.is_none());
        assert_eq!(paint.look.variant, night);
        assert!((paint.strength - 1.0).abs() < 0.001);
    }

    #[tokio::test]
    async fn weather_sync_drives_look_and_scene_menu_and_overrides_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.scenery = true;
        app.motion_ok = true;

        let live = crate::weather::LiveWeather {
            city: "Binghamton".into(),
            region: "New York".into(),
            lat: 42.1,
            lon: -75.9,
            condition: "Rain".into(),
            weather_code: 63,
            temp_c: 8.4,
            apparent_c: 5.0,
            cloud_cover: 0.9,
            precip_mm: 3.0,
            rain_mm: 3.0,
            snow_cm: 0.0,
            wind_kmh: 22.0,
            wind_deg: 270.0,
            visibility_m: 8000.0,
            is_day: true,
            utc_offset_secs: 0,
            sunrise_secs: 7 * 3600,
            sunset_secs: 17 * 3600,
            fetched_at: unix_now(),
        };
        app.weather_loc = Some("Binghamton".into());
        app.weather_in_flight = true;
        app.on_msg(Msg::Weather { query: None, result: Ok(live.clone()) });
        assert!(app.weather.is_none(), "an obsolete request cannot populate the location cache");
        assert_eq!(app.weather_refresh_in(), Some(Duration::ZERO));
        app.on_msg(Msg::Weather { query: app.weather_loc.clone(), result: Ok(live) });
        assert!(app.look.weather.is_some());
        assert!(app.look.weather.unwrap().rain_intensity > 0.5);

        app.input = "/scene ".into();
        let data = app.slash_data();
        let weather_item = data.items.iter().find(|it| it.label == "weather").unwrap();
        assert!(weather_item.detail.contains("Rain"));
        assert!(weather_item.detail.contains("Binghamton"));
        assert!(weather_item.dot.is_some());

        app.slash("scene aurora");
        assert!(!app.weather_sync());
        assert!(app.look.weather.is_none());

        app.slash("scene weather");
        assert!(app.weather_sync());
        assert!(app.scene_pin.is_none());
        assert!(app.look.weather.is_some());

        app.motion_ok = false;
        app.scene_fade = None;
        app.welcome = false;
        app.threads.push(Thread::new(test_meta(1, "Left", None, None), Vec::new(), true));
        app.threads.push(Thread::new(test_meta(2, "Right", None, None), Vec::new(), true));
        app.threads[1].shown = 12.0;
        app.tick_look();
        let left = app.scene_paint(Some(0)).unwrap();
        let right = app.scene_paint(Some(1)).unwrap();
        assert_ne!(left.look.variant, right.look.variant);
        assert_eq!(left.look.weather, right.look.weather);
        assert_eq!(right.look.pan, 12.0);
        app.slash("scene city");
        let pinned = app.scene_paint(Some(0)).unwrap();
        assert_eq!(crate::scene::name(pinned.look.variant), "city");
        assert!(pinned.look.weather.is_some());
        app.slash("scene mix");
        assert_eq!(app.scene_paint(Some(0)).unwrap().look.variant, left.look.variant);
        assert!(app.look.weather.is_some());
        app.weather_at = Some(Instant::now() - WEATHER_REFRESH);
        assert_eq!(app.weather_refresh_in(), Some(Duration::ZERO));
        app.slash("scene off");
        assert_eq!(app.weather_refresh_in(), None);
        assert!(app.scene_paint(Some(0)).is_none());

        let default_app = App::new(Pal::night(), tmp.path().to_path_buf(), tx_unused(), None);
        if std::env::var_os("KILN_SCENE").is_none() {
            assert!(default_app.weather_sync());
        }
    }

    fn tx_unused() -> tokio::sync::mpsc::UnboundedSender<Msg> {
        tokio::sync::mpsc::unbounded_channel().0
    }

    #[test]
    fn update_badge_preview_and_commands_work() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.motion_ok = true;

        app.input = "/update ".into();
        let data = app.slash_data();
        for sub in ["now", "check", "preview"] {
            assert!(data.items.iter().any(|it| it.label == sub), "missing /update {sub}");
        }

        app.on_msg(Msg::UpdateAvailable(crate::update::ReleaseInfo {
            tag: "v0.2.0".into(),
            version: "0.2.0".into(),
            url: "https://example.com/v0.2.0".into(),
            assets: Vec::new(),
        }));
        assert_eq!(app.update_available.as_ref().map(|r| r.version.as_str()), Some("0.2.0"));

        app.slash("update preview");
        assert!(app.update_preview);
        assert!(app.art_moving());
        let (_, _, title, _, _) = app.update_display().expect("preview display");
        assert!(title.contains("kiln"));

        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Esc));
        assert!(app.update_stage.is_none());
        assert!(app.update_dismissed);

        app.on_msg(Msg::UpdateStage(crate::update::Stage::Done {
            version: "0.2.0".into(),
            already_latest: false,
        }));
        assert!(app.update_available.is_none());
        app.on_key(crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Enter));
        assert!(app.update_restart);
        assert!(app.quit);
    }

    #[tokio::test]
    async fn clicking_the_room_keeps_the_todo_open_and_edit_stays_in_its_box() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.todo_db = Some(crate::todo::open(tmp.path()).unwrap());
        app.new_thread(Kind::Claude, None, false, false, None);
        app.add_todo("ship the release");
        app.open_todo();
        app.input = "do not send".into();
        app.set_focus(0);
        assert!(matches!(app.view, View::Todo { .. }));
        assert_eq!(app.input, "do not send");
        let id = app.todos[0].id;
        app.begin_todo_edit(id);
        app.todo_input = "shipped".into();
        app.commit_todo_box();
        assert_eq!(app.todos[0].text, "shipped");
        assert!(app.todos[0].due.is_none());
        assert_eq!(app.input, "do not send");
        assert!(matches!(app.view, View::Todo { .. }));
        app.add_todo("ping @10m");
        let due = app.todos.iter().find(|t| t.text == "ping").and_then(|t| t.due);
        assert!(due.is_some());
        let id = app.todos.iter().find(|t| t.text == "ping").unwrap().id;
        app.begin_todo_edit(id);
        app.todo_input = "pong".into();
        app.commit_todo_box();
        assert_eq!(app.todos.iter().find(|t| t.id == id).unwrap().due, due);
    }

    #[tokio::test]
    async fn effort_uses_reported_levels_and_reaches_a_live_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.catalog.insert(
            "codex".into(),
            vec![ModelInfo {
                id: "gpt".into(),
                label: "GPT".into(),
                desc: String::new(),
                efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                default_effort: Some("medium".into()),
            }],
        );
        app.new_thread(Kind::Codex, Some("gpt".into()), false, false, None);
        app.slash("effort high");
        assert_eq!(app.threads[0].meta.effort.as_deref(), Some("high"));
        app.slash("effort turbo");
        assert_eq!(app.threads[0].meta.effort.as_deref(), Some("high"));
        let (tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        app.threads[0].tx = Some(tx);
        app.slash("effort low");
        assert_eq!(app.threads[0].meta.effort.as_deref(), Some("low"));
        assert!(matches!(cmd_rx.try_recv(), Ok(Cmd::SetEffort(s)) if s == "low"));
        app.threads[0].meta.kind = Kind::Agy;
        app.threads[0].meta.model = None;
        app.catalog.remove("agy");
        app.installed = vec![("agy".into(), true), ("claude".into(), true), ("codex".into(), true), ("opencode".into(), true)];
        assert_eq!(app.picker_efforts("agy", ""), vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(app.picker_efforts("opencode", ""), vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(app.picker_efforts("claude", ""), vec!["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(app.picker_efforts("codex", "gpt"), vec!["low", "medium", "high", "xhigh"]);
        app.slash("effort high");
        assert_eq!(app.threads[0].meta.effort.as_deref(), Some("high"));
        app.open_menu(MenuKind::Model);
        let n = app.ready_agents().len();
        for tab in 0..=n {
            {
                let menu = app.menu.as_mut().unwrap();
                menu.tab = tab;
                menu.sel = 0;
            }
            let menu = app.menu.as_ref().unwrap();
            let data = app.menu_data(menu);
            assert!(!data.efforts.is_empty(), "tab {tab} has a reasoning selector: {:?}", data.efforts);
        }
    }

    #[tokio::test]
    async fn agent_start_uses_the_title_the_agent_chose() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.new_thread(Kind::Claude, None, false, false, None);
        app.threads[0].meta.orchestrate = true;
        let room = app.threads[0].meta.id;
        let v = app.delegate(&serde_json::json!({
            "op": "agent_start",
            "room": room,
            "agent": "codex",
            "task": "check the picker",
            "title": "Picker review",
        }));
        assert!(v.get("error").is_none(), "{v}");
        let lane = app.threads.iter().find(|t| t.meta.parent.is_some()).expect("side chat");
        assert_eq!(lane.meta.title, "Picker review");
        assert!(lane.renamed);
    }

    #[tokio::test]
    async fn side_chat_title_is_the_words_after_the_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        let (kind, title) = app.side_args(&["claude", "Review", "the", "API"]);
        assert_eq!(kind.unwrap().name(), "claude");
        assert_eq!(title, "Review the API");
        let (kind, title) = app.side_args(&["Review", "the", "API"]);
        assert!(kind.is_none());
        assert_eq!(title, "Review the API");
        app.threads.push(Thread::new(test_meta(1, "side 1", None, None), vec![], true));
        app.rename_lane(0, "Review the API");
        assert_eq!(app.threads[0].meta.title, "Review the API");
        assert!(app.threads[0].renamed);
    }

    #[tokio::test]
    async fn workspace_diff_does_not_replace_dock_tabs() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        app.new_thread(Kind::Claude, None, false, false, None);
        app.open_todo();
        app.open_diff();
        assert_eq!(app.dock_tabs, [DockTab::Todo]);
        assert_eq!(app.workspace_tab(), Some(WorkspaceTab::Changes));
    }

    #[tokio::test]
    async fn workspace_tabs_follow_the_focused_room_and_keep_its_draft() {
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git").args(["init", "-q"])
            .current_dir(project.path()).status().unwrap().success());
        let (mut app, _rx) = test_app(project.path().to_path_buf());
        let mut first = test_meta(1, "First room", None, None);
        first.cwd = project.path().to_path_buf();
        let mut second = test_meta(2, "Other room", None, None);
        second.cwd = other.path().to_path_buf();
        app.threads.push(Thread::new(first, vec![Block::User("first".into())], true));
        app.threads.push(Thread::new(second, vec![Block::User("second".into())], true));
        app.welcome = false;
        app.input = "draft for the first room".into();
        app.cursor = app.input.len();

        let forward = KeyEvent::new(KeyCode::Tab, KeyModifiers::CONTROL);
        let back = KeyEvent::new(KeyCode::BackTab, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        app.on_key(forward);
        let View::GitGraph(st) = &mut app.view else { panic!("expected Git Graph") };
        assert!(st.repo.is_some());
        st.query = "keep this filter".into();
        app.on_key(forward);
        assert!(matches!(app.view, View::Diff { tid: 1, .. }));
        app.on_key(back);
        assert!(matches!(&app.view, View::GitGraph(st) if st.query == "keep this filter"));
        app.on_key(back);
        assert!(matches!(app.view, View::Chat));
        assert_eq!(app.input, "draft for the first room");

        app.set_focus(1);
        app.on_key(forward);
        assert!(matches!(&app.view, View::GitGraph(st) if st.repo.is_none() && st.query.is_empty()));
        app.on_key(forward);
        assert!(matches!(app.view, View::Diff { tid: 2, .. }));
        app.on_key(forward);
        assert_eq!(app.workspace_tab(), Some(WorkspaceTab::Files));
        assert_eq!(app.explorer.root, other.path());
        app.on_key(forward);
        assert!(matches!(app.view, View::Chat));
        assert!(app.input.is_empty());
    }

    #[tokio::test]
    async fn git_graph_keeps_each_room_and_a_filtered_refresh_keeps_the_row() {
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git").args(["init", "-q"])
            .current_dir(project.path()).status().unwrap().success());
        let (mut app, _rx) = test_app(project.path().to_path_buf());
        let mut first = test_meta(1, "First room", None, None);
        first.cwd = project.path().to_path_buf();
        let mut second = test_meta(2, "Other room", None, None);
        second.cwd = other.path().to_path_buf();
        app.threads.push(Thread::new(first, vec![Block::User("first".into())], true));
        app.threads.push(Thread::new(second, vec![Block::User("second".into())], true));
        app.welcome = false;

        app.open_git_graph();
        let repo = match &app.view {
            View::GitGraph(st) => st.repo.clone().unwrap(),
            _ => panic!("expected Git Graph"),
        };
        if let View::GitGraph(st) = &mut app.view {
            st.query = "keep this filter".into();
            st.detail_open = false;
        }
        app.set_focus(1);
        assert!(matches!(&app.view, View::GitGraph(st) if st.repo.is_none() && st.query.is_empty()));
        app.set_focus(0);
        assert!(matches!(&app.view, View::GitGraph(st) if st.query == "keep this filter" && st.repo.as_ref() == Some(&repo)));

        app.select_workspace_tab(WorkspaceTab::Chat);
        app.set_focus(1);
        app.open_git_graph();
        assert!(matches!(&app.view, View::GitGraph(st) if st.repo.is_none() && st.query.is_empty()));
        app.set_focus(0);
        assert!(matches!(&app.view, View::GitGraph(st) if st.query == "keep this filter"));

        let commit = |hash: &str, subject: &str| crate::git::GraphCommit {
            hash: hash.into(),
            short: hash.chars().take(7).collect(),
            parents: Vec::new(),
            refs: Vec::new(),
            author: "Ada".into(),
            email: String::new(),
            time: 1,
            subject: subject.into(),
            uncommitted: 0,
        };
        if let View::GitGraph(st) = &mut app.view {
            st.query = "keep".into();
            st.detail_open = false;
            st.commits = vec![
                commit("aaa1111", "other"),
                commit("bbb2222", "keep first"),
                commit("ccc3333", "else"),
                commit("ddd4444", "keep second"),
            ];
            st.sel = 1;
            assert_eq!(st.filtered_commits(), vec![1, 3]);
        }
        let mut refreshed = vec![commit("www0000", "working tree")];
        refreshed.extend([
            commit("aaa1111", "other"),
            commit("bbb2222", "keep first"),
            commit("ccc3333", "else"),
            commit("ddd4444", "keep second"),
        ]);
        app.on_msg(Msg::GitGraph {
            repo,
            all_branches: true,
            hidden: std::collections::BTreeSet::new(),
            res: Ok((refreshed, Vec::new(), Vec::new())),
        });
        let View::GitGraph(st) = &app.view else { panic!("graph") };
        assert_eq!(st.filtered_commits(), vec![2, 4]);
        assert_eq!(st.sel, 1);
        assert_eq!(st.commits[st.filtered_commits()[st.sel]].hash, "ddd4444");
    }

    #[test]
    fn selection_text_keeps_wide_characters_and_joins_rows() {
        let screen = vec!["hello \u{4e16}\u{754c}".into(), "second line".into()];
        assert_eq!(selection_text(&screen, (0, 0), (4, 0), None), "hello");
        assert_eq!(selection_text(&screen, (6, 0), (7, 0), None), "\u{4e16}");
        let both = selection_text(&screen, (0, 0), (5, 1), None);
        assert!(both.starts_with("hello"));
        assert!(both.ends_with("second"));
        assert!(both.contains('\n'));
    }

    #[test]
    fn selection_text_in_orders_backwards_drag_and_stays_inside_bounds() {
        let screen = vec![
            "side|  alpha beta  |panel".into(),
            "side|  gamma delta |panel".into(),
            "side|  epsilon     |panel".into(),
        ];
        let bounds = Rect::new(7, 0, 11, 3);
        let down_left = selection_text(&screen, (13, 0), (9, 2), Some(bounds));
        let up_right = selection_text(&screen, (9, 2), (13, 0), Some(bounds));
        assert_eq!(down_left, "beta\ngamma delta\neps");
        assert_eq!(up_right, down_left);
    }

    #[tokio::test]
    async fn switching_chats_updates_open_right_panels_for_new_room_or_project() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let file_a = dir_a.path().join("a.txt");
        std::fs::write(&file_a, "alpha").unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir_a.path().to_path_buf(), tx, None);

        let mut meta_a = test_meta(1, "Room A", None, None);
        meta_a.cwd = dir_a.path().to_path_buf();
        let mut meta_a2 = test_meta(2, "Room A2", None, None);
        meta_a2.cwd = dir_a.path().to_path_buf();
        let mut meta_b = test_meta(3, "Room B", None, None);
        meta_b.cwd = dir_b.path().to_path_buf();

        app.threads.push(Thread::new(meta_a, vec![Block::User("a".into())], true));
        app.threads.push(Thread::new(meta_a2, vec![Block::User("a2".into())], true));
        app.threads.push(Thread::new(meta_b, vec![Block::User("b".into())], true));
        app.focus = 0;

        app.open_files();
        app.explorer.preview_path = Some(file_a.clone());
        app.set_focus(1);
        assert_eq!(app.explorer.root, dir_a.path());
        assert_eq!(app.explorer.preview_path, Some(file_a));

        app.set_focus(2);
        assert!(matches!(app.view, View::Files));
        assert_eq!(app.explorer.root, dir_b.path());
        assert_eq!(app.explorer.preview_path, None);

        app.set_focus(0);
        app.open_changes();
        assert!(matches!(app.view, View::Diff { tid: 1, .. }));
        app.set_focus(1);
        assert!(matches!(app.view, View::Diff { tid: 2, .. }));

        app.view = View::Docs { sel: 2, scroll: 4 };
        app.docs.root = dir_a.path().to_path_buf();
        app.docs.entries = Some(Vec::new());
        app.set_focus(2);
        assert!(matches!(app.view, View::Docs { sel: 0, scroll: 0 }));
        assert_eq!(app.docs.root, dir_b.path());
        assert!(app.docs.entries.is_none());
        assert!(app.docs.open.is_none());

        app.view = View::Todo { all: false, sel: 3, scroll: 2 };
        app.set_focus(0);
        assert!(matches!(app.view, View::Todo { all: false, sel: 0, scroll: 0 }));

        app.view = View::Worktrees {
            repo: Some(dir_a.path().to_path_buf()),
            items: Some(Vec::new()),
            sel: 1,
            scroll: 1,
            main_dirty: true,
            confirm_merge: None,
            confirm_remove: None,
            busy: false,
            error: None,
        };
        app.set_focus(2);
        assert!(matches!(app.view, View::Worktrees { repo: None, sel: 0, scroll: 0, .. }));

        app.open_git_graph();
        assert!(matches!(app.view, View::GitGraph(_)));
        assert_eq!(app.workspace_tab(), Some(WorkspaceTab::GitGraph));
        if let View::GitGraph(st) = &mut app.view {
            st.commits = vec![
                crate::git::GraphCommit {
                    hash: "aaaaaaa1111111".into(),
                    short: "aaaaaaa".into(),
                    parents: vec!["bbbbbbb2222222".into()],
                    refs: Vec::new(),
                    author: "Alice".into(),
                    email: "alice@example.com".into(),
                    time: 100,
                    subject: "first change".into(),
                    uncommitted: 0,
                },
                crate::git::GraphCommit {
                    hash: "bbbbbbb2222222".into(),
                    short: "bbbbbbb".into(),
                    parents: Vec::new(),
                    refs: Vec::new(),
                    author: "Bob".into(),
                    email: "bob@example.com".into(),
                    time: 50,
                    subject: "second change".into(),
                    uncommitted: 0,
                },
            ];
            st.query = "alice".into();
            assert_eq!(st.filtered_commits(), vec![0]);
            st.query.clear();
        }
        app.click(Hit::GraphJumpHash("bbbbbbb2222222".into()), 0, 0);
        assert!(matches!(&app.view, View::GitGraph(st) if st.sel == 1));
    }

    #[tokio::test]
    async fn auto_answer_approves_silently_without_notice_spam() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), PathBuf::from("/tmp"), tx, None);
        let mut meta = test_meta(1, "Auto", None, None);
        meta.kind = Kind::Agy;
        meta.auto = true;
        let mut t = Thread::new(meta, Vec::new(), true);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        t.tx = Some(cmd_tx);
        app.threads.push(t);
        let req = ApprovalReq {
            token: serde_json::json!(42),
            title: "antigravity wants to mcp tool edit · kiln".into(),
            detail: "src/app.rs".into(),
            choices: vec![Choice { key: 'y', label: "allow".into(), value: serde_json::json!(true) }],
            allow: Some(serde_json::json!("allow_once")),
        };
        app.on_agent(1, AgentEvent::Approval(req));
        assert!(app.threads[0].blocks.is_empty());
        assert!(app.threads[0].approvals.is_empty());
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(Cmd::Answer { token, value }) if token == serde_json::json!(42) && value == serde_json::json!("allow_once")
        ));
    }

    #[test]
    fn turn_summary_formats_creative_duration_and_tokens() {
        assert_eq!(format_turn_summary(0, 0.4, 1200, false), "cooked for 0.4s · 1.2k tok");
        assert_eq!(format_turn_summary(1, 18.0, 640, true), "brewed for 18s · ~640 tok");
        assert_eq!(format_turn_summary(2, 600.0, 12500, false), "forged for 10m · 12.5k tok");
        assert_eq!(format_turn_summary(3, 194.0, 0, false), "baked for 3m 14s");
        assert_eq!(format_turn_summary(4, 3900.0, 50, true), "crafted for 1h 5m · ~50 tok");
    }

    #[tokio::test]
    async fn turn_done_appends_summary_notice_across_providers() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _rx) = test_app(tmp.path().to_path_buf());
        let meta = test_meta(1, "Test", None, None);
        let mut t = Thread::new(meta, Vec::new(), true);
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        t.tx = Some(cmd_tx);
        t.resumable = true;
        app.threads.push(t);

        app.send_as(0, "explain this".into(), Vec::new(), None);
        app.on_agent(1, AgentEvent::TextDelta("All set, here is the summary.".into()));
        app.on_agent(1, AgentEvent::Spend { cost: 0.0, tokens: Some(1500) });
        app.on_agent(1, AgentEvent::TurnDone { usage: None });
        let last = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected summary notice, got {other:?}"),
        };
        assert!(last.contains(" for ") && last.ends_with(" · 1.5k tok"), "{last}");

        app.send_as(0, "second question".into(), Vec::new(), None);
        app.on_agent(1, AgentEvent::TextDelta("Done.".into()));
        app.on_agent(1, AgentEvent::TurnDone { usage: Some("420 tok out · 1.0s".into()) });
        let last = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected summary notice, got {other:?}"),
        };
        assert!(last.ends_with(" · 420 tok"), "{last}");

        app.send_as(0, "acp turn".into(), Vec::new(), None);
        app.on_agent(1, AgentEvent::TextDelta("abcdefgh".into()));
        app.on_agent(1, AgentEvent::TurnDone { usage: None });
        let last = match app.threads[0].blocks.last() {
            Some(Block::Notice(s)) => s.clone(),
            other => panic!("expected estimated notice, got {other:?}"),
        };
        assert!(last.ends_with(" · ~2 tok"), "{last}");

        let before = app.threads[0].blocks.len();
        app.send_as(0, "stop me".into(), Vec::new(), None);
        app.threads[0].interrupting = true;
        app.on_agent(1, AgentEvent::TurnDone { usage: None });
        assert_eq!(app.threads[0].blocks.len(), before + 2);
        assert!(matches!(app.threads[0].blocks.last(), Some(Block::Notice(s)) if s == "interrupted"));
    }
}

const TURN_VERBS: &[&str] = &[
    "cooked",
    "brewed",
    "forged",
    "baked",
    "crafted",
    "simmered",
    "stewed",
    "whisked",
];

fn format_turn_duration(secs: f32) -> String {
    let secs = secs.max(0.0);
    if secs < 1.0 {
        return format!("{:.1}s", secs.max(0.1));
    }
    let total = secs.round() as u64;
    if total < 60 {
        return format!("{total}s");
    }
    if total < 3600 {
        let (m, s) = (total / 60, total % 60);
        return if s == 0 { format!("{m}m") } else { format!("{m}m {s}s") };
    }
    let (h, m) = (total / 3600, (total % 3600) / 60);
    if m == 0 { format!("{h}h") } else { format!("{h}h {m}m") }
}

fn parse_usage_tokens(usage: Option<&str>) -> Option<u64> {
    let u = usage?.trim();
    let (num, rest) = u.split_once(' ')?;
    if !rest.starts_with("tok") {
        return None;
    }
    num.parse::<u64>().ok().filter(|&n| n > 0)
}

fn format_turn_summary(seed: usize, secs: f32, tokens: u64, estimated: bool) -> String {
    let verb = TURN_VERBS[seed % TURN_VERBS.len()];
    let time = format_turn_duration(secs);
    if tokens > 0 {
        let prefix = if estimated { "~" } else { "" };
        format!("{verb} for {time} · {prefix}{} tok", crate::usage::tokens(tokens))
    } else {
        format!("{verb} for {time}")
    }
}

fn resolve_login_cmd(agents: &HashMap<String, Vec<String>>, name: &str) -> Option<(String, &'static [&'static str])> {
    let (program, args) = crate::connect::login(name)?;
    let resolved = if name != "github" {
        agents
            .get(name)
            .and_then(|c| c.first())
            .filter(|cmd| Path::new(cmd.as_str()).file_name().is_some_and(|f| Some(f) == Path::new(program).file_name()))
            .filter(|cmd| provider::which(cmd))
            .map(String::as_str)
            .unwrap_or(program)
    } else {
        program
    };
    Some((resolved.to_string(), args))
}

/// Claude's output file for a background task, found by its session and task id.
fn claude_task_file(session: &str, task: &str) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata(std::env::var_os("HOME")?).ok()?.uid();
    let base = std::env::var_os("CLAUDE_CODE_TMPDIR").map(PathBuf::from).unwrap_or_else(|| {
        if cfg!(target_os = "macos") { PathBuf::from("/tmp") } else { std::env::temp_dir() }
    });
    let dir = base.join(format!("claude-{uid}"));
    std::fs::read_dir(dir).ok()?.flatten().map(|p| p.path().join(session).join("tasks").join(format!("{task}.output"))).find(|f| f.is_file())
}

/// Terminal colour codes out of a line of command output.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                while let Some(&n) = it.peek() {
                    it.next();
                    if n.is_ascii_alphabetic() { break; }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn read_json<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    let s = std::fs::read_to_string(crate::store::data_dir().join(name)).ok()?;
    serde_json::from_str(&s).ok()
}

fn write_json<T: serde::Serialize>(name: &str, v: &T) {
    let dir = crate::store::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(s) = serde_json::to_string(v) {
        let tmp = dir.join(format!(".{name}.tmp"));
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(tmp, dir.join(name));
        }
    }
}

fn prev_char_idx(s: &str, at: usize) -> usize {
    let at = floor_char(s, at);
    s[..at].chars().next_back().map_or(0, |c| at - c.len_utf8())
}

fn next_char_idx(s: &str, at: usize) -> usize {
    let at = floor_char(s, at);
    s[at..].chars().next().map_or(s.len(), |c| at + c.len_utf8())
}

fn set_archive_extension(input: &mut String, cursor: &mut usize, format_idx: usize) {
    let trimmed = input.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    let stem = if lower.ends_with(".tar.gz") {
        &trimmed[..trimmed.len() - 7]
    } else if lower.ends_with(".tgz") {
        &trimmed[..trimmed.len() - 4]
    } else if lower.ends_with(".zip") {
        &trimmed[..trimmed.len() - 4]
    } else if lower.ends_with(".tar") {
        &trimmed[..trimmed.len() - 4]
    } else {
        trimmed
    };
    let ext = if format_idx == 1 { ".tar.gz" } else { ".zip" };
    *input = format!("{stem}{ext}");
    *cursor = (*cursor).min(input.len());
}

fn parse_file_ref(raw: &str) -> Option<(String, Option<usize>)> {
    let s = raw.trim().trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'');
    if s.is_empty()
        || s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("mailto:")
        || s.starts_with("javascript:")
    {
        return None;
    }
    let s = if let Some(rest) = s.strip_prefix("file://localhost") {
        rest
    } else if let Some(rest) = s.strip_prefix("file://") {
        rest
    } else {
        s
    };
    let decoded = percent_decode_path(s);
    if let Some((path, frag)) = decoded.split_once('#') {
        let digits: String = frag
            .strip_prefix('L')
            .or_else(|| frag.strip_prefix('l'))
            .unwrap_or(frag)
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let line = digits.parse::<usize>().ok().filter(|&n| n > 0);
        return (!path.is_empty()).then(|| (path.to_string(), line));
    }
    if let Some((path, rest)) = decoded.rsplit_once(':')
        && !path.is_empty()
    {
        let first = rest.split(':').next().unwrap_or("");
        if !first.is_empty() && first.chars().all(|c| c.is_ascii_digit()) {
            let line = first.parse::<usize>().ok().filter(|&n| n > 0);
            return Some((path.to_string(), line));
        }
    }
    Some((decoded, None))
}

/// Byte index at or before `at` that starts a character.
fn floor_char(s: &str, at: usize) -> usize {
    if at >= s.len() {
        return s.len();
    }
    let mut i = at;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// `s[start..end]` in display columns. A wide character is kept whole.
pub(crate) fn slice_cols(s: &str, start: usize, end: usize) -> String {
    if start >= end {
        return String::new();
    }
    let mut out = String::new();
    let mut col = 0usize;
    for ch in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w == 0 {
            if col > start && col <= end {
                out.push(ch);
            }
            continue;
        }
        if col >= end {
            break;
        }
        if col + w > start {
            out.push(ch);
        }
        col += w;
    }
    out
}

pub(crate) fn selection_range(a: (u16, u16), b: (u16, u16), bounds: Option<Rect>) -> Option<((u16, u16), (u16, u16), u16, u16)> {
    let (left, right, top, bottom) = match bounds {
        Some(r) if r.width > 0 && r.height > 0 => (
            r.x,
            r.right().saturating_sub(1),
            r.y,
            r.bottom().saturating_sub(1),
        ),
        Some(_) => return None,
        None => (0, u16::MAX, 0, u16::MAX),
    };
    let clamp = |p: (u16, u16)| (p.0.clamp(left, right), p.1.clamp(top, bottom));
    let (a, b) = (clamp(a), clamp(b));
    if a == b {
        return None;
    }
    let (start, end) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
    Some((start, end, left, right))
}

pub(crate) fn selection_text(screen: &[String], a: (u16, u16), b: (u16, u16), bounds: Option<Rect>) -> String {
    let Some((start, end, left, right)) = selection_range(a, b, bounds) else {
        return String::new();
    };
    let right_excl = (right as usize).saturating_add(1);
    let mut lines = Vec::new();
    for y in start.1 as usize..=end.1 as usize {
        let Some(row) = screen.get(y) else { continue };
        let from = if y == start.1 as usize { start.0 as usize } else { left as usize };
        let to = if y == end.1 as usize { (end.0 as usize).saturating_add(1) } else { right_excl };
        lines.push(slice_cols(row, from, to).trim_end().to_string());
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    while lines.first().is_some_and(|l| l.is_empty()) {
        lines.remove(0);
    }
    lines.join("\n")
}

fn copy_text(text: &str) {
    osc52(text);
    #[cfg(not(test))]
    native_clipboard_copy(text);
}

#[cfg(not(test))]
fn native_clipboard_copy(text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if std::env::var_os("SSH_CONNECTION").is_some() {
        return;
    }
    let payload = text.to_string();
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        let candidates: &[(&str, &[&str])] = &[("/usr/bin/pbcopy", &[])];
        #[cfg(target_os = "linux")]
        let candidates: &[(&str, &[&str])] = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
        } else {
            &[("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
        };
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let candidates: &[(&str, &[&str])] = &[];
        for (cmd, args) in candidates {
            if let Ok(mut child) = Command::new(cmd).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(payload.as_bytes());
                }
                let _ = child.wait();
                break;
            }
        }
    });
}

/// Put text on the system clipboard through the terminal (OSC 52).
fn osc52(text: &str) {
    use base64::Engine;
    use std::io::Write;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let seq = if std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\")
    } else {
        format!("\x1b]52;c;{b64}\x07")
    };
    let mut o = std::io::stdout();
    let _ = o.write_all(seq.as_bytes());
    let _ = o.flush();
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn ago(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

fn short_id(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// Files, added and removed lines in a unified diff.
/// Per-file line counts from a unified diff, in the order git printed them.
/// A tool row that writes files: kiln's own, claude's native, codex's patches.
fn is_edit(title: &str) -> bool {
    let low = title.to_lowercase();
    low.starts_with("edit") || low.starts_with("write") || low.starts_with("multiedit") || low.contains("patch") || low == "notebookedit"
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiffKind {
    File,
    Hunk,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffTarget {
    pub kind: DiffKind,
    pub path: String,
    pub rename_from: Option<String>,
    pub rename_to: Option<String>,
    pub old_header: String,
    pub new_header: String,
    pub line: usize,
    pub end_line: usize,
}

impl DiffTarget {
    pub fn slice(&self, text: &str) -> String {
        text.lines()
            .skip(self.line)
            .take(self.end_line.saturating_sub(self.line))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn take_git_quoted_token(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            let unquoted = crate::git::unquote_git_path(&s[..=i]);
            return Some((unquoted, s[i + 1..].trim_start()));
        }
    }
    None
}

/// Parse the `a/<old> b/<new>` paths after `"diff --git "`, handling C-quoted
/// paths and unquoted filenames containing `" b/"`.
pub fn parse_diff_git_paths(rest: &str) -> (Option<String>, String) {
    let rest = rest.trim();
    if let Some((a_tok, rem)) = take_git_quoted_token(rest) {
        let a_path = a_tok.strip_prefix("a/").unwrap_or(&a_tok).to_string();
        let b_tok = if rem.starts_with('"') {
            take_git_quoted_token(rem).map(|(t, _)| t)
        } else if !rem.is_empty() {
            Some(rem.to_string())
        } else {
            None
        };
        let b_path = b_tok
            .as_deref()
            .map(|t| t.strip_prefix("b/").unwrap_or(t).to_string())
            .unwrap_or_else(|| a_path.clone());
        return (Some(a_path), b_path);
    }
    if let Some(idx) = rest.find(" \"b/") {
        let a_tok = &rest[..idx];
        let a_path = a_tok.strip_prefix("a/").unwrap_or(a_tok).to_string();
        if let Some((b_tok, _)) = take_git_quoted_token(&rest[idx + 1..]) {
            let b_path = b_tok.strip_prefix("b/").unwrap_or(&b_tok).to_string();
            return (Some(a_path), b_path);
        }
    }
    if let Some(a_rest) = rest.strip_prefix("a/") {
        for (idx, _) in a_rest.match_indices(" b/") {
            let candidate = &a_rest[..idx];
            if candidate == &a_rest[idx + 3..] {
                return (Some(candidate.to_string()), candidate.to_string());
            }
        }
    }
    if let Some((left, right)) = rest.rsplit_once(" b/") {
        let a_path = left.strip_prefix("a/").unwrap_or(left).to_string();
        return (Some(a_path), right.to_string());
    }
    (None, rest.to_string())
}

/// Parse a `--- ...` or `+++ ...` path argument, stripping `prefix` (`"a/"` or `"b/"`)
/// and unquoting git C-quoted paths. Returns `None` for `/dev/null`.
pub fn unquote_diff_header_path(raw: &str, prefix: &str) -> Option<String> {
    let raw = raw.trim();
    if raw == "/dev/null" {
        return None;
    }
    let unquoted = crate::git::unquote_git_path(raw);
    Some(unquoted.strip_prefix(prefix).unwrap_or(&unquoted).to_string())
}

/// Selectable files and hunks in a unified diff, in display order.
pub fn diff_targets(text: &str) -> Vec<DiffTarget> {
    let mut out: Vec<DiffTarget> = Vec::new();
    let mut cur_file: Option<usize> = None;
    let mut cur_hunk: Option<usize> = None;
    for (i, l) in text.lines().enumerate() {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            if let Some(hi) = cur_hunk.take() {
                out[hi].end_line = i;
            }
            if let Some(fi) = cur_file.take() {
                out[fi].end_line = i;
            }
            let (old_p, path) = parse_diff_git_paths(rest);
            let old_header = format!("--- a/{}", old_p.as_deref().unwrap_or(&path));
            let new_header = format!("+++ b/{path}");
            out.push(DiffTarget {
                kind: DiffKind::File,
                path,
                rename_from: None,
                rename_to: None,
                old_header,
                new_header,
                line: i,
                end_line: i + 1,
            });
            cur_file = Some(out.len() - 1);
        } else if l.starts_with("… diff truncated") {
            if let Some(hi) = cur_hunk.take() {
                out[hi].end_line = i;
            }
            if let Some(fi) = cur_file.take() {
                out[fi].end_line = i;
            }
        } else if let Some(fi) = cur_file {
            if cur_hunk.is_none() {
                if let Some(from) = l.strip_prefix("rename from ") {
                    out[fi].rename_from = Some(crate::git::unquote_git_path(from.trim()));
                } else if let Some(to) = l.strip_prefix("rename to ") {
                    let p = crate::git::unquote_git_path(to.trim());
                    out[fi].rename_to = Some(p.clone());
                    out[fi].path = p;
                } else if l.starts_with("--- ") {
                    out[fi].old_header = l.to_string();
                } else if let Some(raw) = l.strip_prefix("+++ ") {
                    out[fi].new_header = l.to_string();
                    if let Some(p) = unquote_diff_header_path(raw, "b/") {
                        out[fi].path = p;
                    }
                } else if l.starts_with("@@") {
                    let target = DiffTarget {
                        kind: DiffKind::Hunk,
                        path: out[fi].path.clone(),
                        rename_from: out[fi].rename_from.clone(),
                        rename_to: out[fi].rename_to.clone(),
                        old_header: out[fi].old_header.clone(),
                        new_header: out[fi].new_header.clone(),
                        line: i,
                        end_line: i + 1,
                    };
                    out.push(target);
                    cur_hunk = Some(out.len() - 1);
                }
            } else if l.starts_with("@@") {
                if let Some(hi) = cur_hunk.take() {
                    out[hi].end_line = i;
                }
                let target = DiffTarget {
                    kind: DiffKind::Hunk,
                    path: out[fi].path.clone(),
                    rename_from: out[fi].rename_from.clone(),
                    rename_to: out[fi].rename_to.clone(),
                    old_header: out[fi].old_header.clone(),
                    new_header: out[fi].new_header.clone(),
                    line: i,
                    end_line: i + 1,
                };
                out.push(target);
                cur_hunk = Some(out.len() - 1);
            }
            if let Some(hi) = cur_hunk {
                out[hi].end_line = i + 1;
            }
            out[fi].end_line = i + 1;
        }
    }
    out
}

/// Format a selected file or hunk diff snippet for the room composer.
pub fn format_diff_quote(path: &str, snippet: &str) -> String {
    const MAX_LINES: usize = 120;
    let mut lines = snippet.lines();
    let mut body: Vec<&str> = lines.by_ref().take(MAX_LINES).collect();
    if lines.next().is_some() {
        body.push("… (truncated)");
    }
    format!("In `{path}`:\n```diff\n{}\n```\n", body.join("\n"))
}

pub fn file_stats(text: &str) -> Vec<(String, usize, usize)> {
    let mut out: Vec<(String, usize, usize)> = Vec::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            let (_, path) = parse_diff_git_paths(rest);
            out.push((path, 0, 0));
        } else if let Some(to) = l.strip_prefix("rename to ") {
            if let Some(f) = out.last_mut() {
                f.0 = crate::git::unquote_git_path(to.trim());
            }
        } else if l.starts_with("Binary files") {
            // Caches and build output say nothing in a review list.
            out.pop();
        } else if let Some(f) = out.last_mut() {
            if l.starts_with('+') && !l.starts_with("+++") {
                f.1 += 1;
            } else if l.starts_with('-') && !l.starts_with("---") {
                f.2 += 1;
            }
        }
    }
    out
}

/// Who kiln saw edit this file: (agent, how) pairs, the room's own edits first.
pub fn touched_by(t: &Thread, path: &str) -> Vec<(Kind, u8)> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut out: Vec<(Kind, u8)> = Vec::new();
    for (p, k, w) in &t.touched {
        // Paths arrive absolute (claude), relative (kiln tools) or bare names (codex).
        let hit = p.ends_with(path) || p == name || p.split(", ").any(|q| q == name || q.ends_with(&format!("/{path}")));
        if hit && !out.iter().any(|(a, b)| a == k && b == w) {
            out.push((k.clone(), *w));
        }
    }
    out.sort_by_key(|o| o.1);
    out
}

pub fn diff_stat(text: &str) -> (usize, usize, usize) {
    let (mut f, mut a, mut d) = (0, 0, 0);
    for l in text.lines() {
        if l.starts_with("diff --git") {
            f += 1;
        } else if l.starts_with('+') && !l.starts_with("+++") {
            a += 1;
        } else if l.starts_with('-') && !l.starts_with("---") {
            d += 1;
        }
    }
    (f, a, d)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DState {
    Asking,
    Running,
    Declined,
    Done,
    Failed,
}

/// Work one agent asked another to do (agent_start), tracked until its reply comes back.
struct Deleg {
    room: ThreadId,
    kind: Kind,
    task: String,
    /// The model and reasoning level the asking agent chose (None: the agent's default).
    model: Option<String>,
    effort: Option<String>,
    /// Name for the side chat, when the asking agent passed one.
    title: Option<String>,
    state: DState,
    thread: Option<ThreadId>,
    text: String,
    /// The asking agent has the result (agent_wait got it, or kiln sent it on).
    delivered: bool,
    /// Octopus worker this handoff is bound to, when the room has workers.
    worker: Option<String>,
}

/// One connection from `kiln mcp`: a JSON line in, a JSON line out. agent_wait polls
/// the app once a second here, so the app never blocks and nothing ticks when idle.
async fn serve_link(stream: tokio::net::UnixStream, out: UnboundedSender<Msg>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (r, mut w) = stream.into_split();
    let mut line = String::new();
    if BufReader::new(r).read_line(&mut line).await.is_err() {
        return;
    }
    let Ok(mut req) = serde_json::from_str::<serde_json::Value>(&line) else { return };
    let ask = |req: serde_json::Value| {
        let out = out.clone();
        async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            if out.send(Msg::Delegate(req, tx)).is_err() {
                return serde_json::json!({"error": "kiln is closing"});
            }
            rx.await.unwrap_or_else(|_| serde_json::json!({"error": "kiln is closing"}))
        }
    };
    let reply = if req["op"] == "agent_wait" {
        let secs = req["args"]["seconds"].as_u64().unwrap_or(40).clamp(1, 45);
        req["op"] = "agent_status".into();
        let until = Instant::now() + Duration::from_secs(secs);
        loop {
            let r = ask(req.clone()).await;
            if r.get("error").is_some() || r["done"] == true || Instant::now() >= until {
                break r;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    } else {
        ask(req).await
    };
    let mut s = reply.to_string();
    s.push('\n');
    let _ = w.write_all(s.as_bytes()).await;
}

/// A permission line that only repeats a tool call. Handoffs ("wants claude to help") stay.
pub(crate) fn permission_notice(text: &str) -> bool {
    let t = text.trim();
    if t.starts_with("auto-allowed · ") {
        return t.contains(" wants to ");
    }
    t.contains(" wants to ") && (t.ends_with("; allow") || t.ends_with("; allow once") || t.contains("; always "))
}

/// Tool, thought, or the permission line that sits beside a tool. These are one stretch of work.
pub(crate) fn work_block(b: &Block) -> bool {
    match b {
        Block::Tool { .. } | Block::Thinking(_) => true,
        Block::Notice(t) if permission_notice(t) => true,
        _ => false,
    }
}

/// The step head that covers block `k`: the first tool in this stretch of work.
pub(crate) fn fold_anchor(blocks: &[Block], k: usize) -> usize {
    if k >= blocks.len() || !work_block(&blocks[k]) {
        return k;
    }
    let mut a = k;
    while a > 0 && work_block(&blocks[a - 1]) {
        a -= 1;
    }
    let mut end = a;
    while end < blocks.len() && work_block(&blocks[end]) {
        end += 1;
    }
    let mut i = a;
    while i < end {
        if matches!(blocks[i], Block::Tool { .. }) {
            return i;
        }
        i += 1;
    }
    a
}

/// `run mcp_kiln_read`, `mcp__kiln__read`, `kiln__read`, or a `use_tool` whose detail is that name.
pub(crate) fn kiln_name_in<'a>(title: &'a str, detail: &'a str) -> Option<&'a str> {
    if matches!(title, "use_tool" | "search_tool") {
        let d = detail.trim();
        if d.is_empty() || d.contains(' ') || d.contains('/') || d.contains('\\') {
            return None;
        }
        return strip_kiln(d);
    }
    strip_kiln(title.trim())
}

fn strip_kiln(s: &str) -> Option<&str> {
    const PREFIXES: &[&str] = &[
        "run mcp kiln ",
        "run mcp_kiln_",
        "run mcp__kiln__",
        "mcp__kiln__",
        "mcp_kiln_",
        "kiln__",
        "kiln.",
        "kiln_",
    ];
    for p in PREFIXES {
        if let Some(rest) = s.strip_prefix(p) {
            let name = rest.split(|c: char| c.is_whitespace() || c == '.').next().unwrap_or(rest);
            if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Some(name);
            }
        }
    }
    None
}

/// Short name for one of kiln's own tools. Unknown names stay as the caller wrote them.
pub(crate) fn kiln_label(name: &str) -> Option<&'static str> {
    Some(match name {
        "agent_start" => "hand off to",
        "agent_wait" => "waiting on helper",
        "side_chat" => "open side chat",
        "todo_add" => "add todo",
        "todo_list" => "read todos",
        "todo_done" => "tick todo",
        "remind" => "set reminder",
        "python" => "python",
        "read" => "Read",
        "write" => "Write",
        "edit" => "Edit",
        "bash" => "Bash",
        "grep" => "Grep",
        "glob" => "Glob",
        "ls" => "LS",
        "web_fetch" => "fetch",
        "web_search" => "search",
        "connect" => "connections",
        "card" => "card",
        "memory_manage" => "memory",
        "skill_manage" => "skill",
        "octopus" => "octopus",
        _ => return None,
    })
}

/// kiln's own MCP tools under a person's words instead of `mcp__kiln__agent_start`.
fn kiln_tool_label(title: String, detail: String) -> (String, String) {
    let Some(name) = kiln_name_in(&title, &detail) else {
        return (title, detail);
    };
    let Some(label) = kiln_label(name) else {
        return (title, detail);
    };
    let detail = if matches!(title.as_str(), "use_tool" | "search_tool") || name == "agent_wait" {
        String::new()
    } else {
        detail
    };
    (label.to_string(), detail)
}
