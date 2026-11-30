//! App state: threads ("rooms" around the courtyard), the composer, and how
//! input and agent events change them. Rendering lives in `ui.rs`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::Line;
use tokio::sync::mpsc::UnboundedSender;

use crate::event::{AgentEvent, ApprovalReq, Cmd, Msg, ThreadId};
use crate::git;
use crate::provider::{self, Kind, Spec};
use crate::store::Store;
use crate::theme::Pal;

pub const BUCKET_MS: u64 = 500;
const TRAIL_LEN: usize = 16;
pub const STEP_MS: u64 = 125;

#[derive(Clone, Debug)]
pub struct ThreadMeta {
    pub id: ThreadId,
    pub title: String,
    pub kind: Kind,
    pub model: Option<String>,
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub session: Option<String>,
    pub bili: bool,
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
    pub meta: ThreadMeta,
    pub blocks: Vec<Block>,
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
    /// Process stopped after sitting idle; the next message wakes it with resume.
    pub asleep: bool,
    sent_at: Option<Instant>,
    first_at: Option<Instant>,
    out_bytes: usize,
    /// Target scroll (lines up from the bottom) and the eased position drawn.
    pub scroll: usize,
    pub shown: f32,
    pub queue: Vec<(String, Vec<String>)>,
    /// Models the agent offered, for `/model`.
    pub models: Vec<String>,
    /// Context window fill (used, size) when the agent reports it.
    pub ctx: Option<(u64, u64)>,
    /// Last time any token or tool event arrived.
    pub heard: Instant,
    pub since: Instant,
    /// An interrupt was sent; the error that ends this turn is expected.
    interrupting: bool,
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
    fn new(meta: ThreadMeta, blocks: Vec<Block>, loaded: bool) -> Thread {
        let n = blocks.len();
        Thread {
            meta,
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
            asleep: false,
            sent_at: None,
            first_at: None,
            out_bytes: 0,
            scroll: 0,
            shown: 0.0,
            queue: Vec::new(),
            models: Vec::new(),
            ctx: None,
            heard: Instant::now(),
            since: Instant::now(),
            interrupting: false,
        }
    }

    /// Install blocks read from the store.
    pub fn set_blocks(&mut self, blocks: Vec<Block>) {
        let n = blocks.len();
        self.blocks = blocks;
        self.vers = vec![0; n];
        self.cache = vec![None; n];
        self.heights = vec![(u64::MAX, 0, 0); n];
        self.cached = 0;
        self.loaded = true;
    }

    fn push(&mut self, b: Block) {
        // The streamed reply is complete: render it once in full.
        if let Some(c) = self.stream.take() {
            if c.block < self.vers.len() {
                self.vers[c.block] += 1;
            }
        }
        self.dirty_from = self.dirty_from.min(self.blocks.len());
        self.blocks.push(b);
        self.vers.push(0);
        self.cache.push(None);
        self.heights.push((u64::MAX, 0, 0));
    }

    fn touch(&mut self, i: usize) {
        self.vers[i] += 1;
        self.dirty_from = self.dirty_from.min(i);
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

pub enum View {
    Chat,
    Diff { tid: ThreadId, text: String, scroll: usize, cache: Option<(u16, Vec<Line<'static>>)> },
}

pub struct App {
    idle_after: Option<Duration>,
    pub pal: Pal,
    pub threads: Vec<Thread>,
    pub focus: usize,
    pub input: String,
    pub cursor: usize,
    pub out: UnboundedSender<Msg>,
    store: Option<Store>,
    pub cwd: PathBuf,
    start: Instant,
    pub dirty: bool,
    pub quit: bool,
    quit_armed: Option<Instant>,
    pub view: View,
    pub deferred: bool,
    pub flash: Option<(String, Instant)>,
    next_id: ThreadId,
    agents: HashMap<String, Vec<String>>,
    history: Vec<String>,
    hist: Option<usize>,
    last_step: u64,
    pub body_h: u16,
    pub installed: Vec<(String, bool)>,
    /// Images waiting to go with the next message.
    pub attach: Vec<String>,
    /// Second transcript pane (split view); input always goes to `focus`.
    pub split: Option<ThreadId>,
    /// Screen areas from the last frame, for the mouse: transcript panes and rooms.
    pub panes: Vec<(Rect, usize)>,
    pub rooms: Vec<(Rect, usize)>,
}

impl App {
    pub fn new(pal: Pal, cwd: PathBuf, out: UnboundedSender<Msg>, store: Option<Store>) -> App {
        let mut threads = Vec::new();
        if let Some(s) = &store {
            if let Ok(saved) = s.load() {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                for (m, updated) in saved {
                    let mut t = Thread::new(m, Vec::new(), false);
                    // Room clocks continue from when the thread last changed, not from launch.
                    let ago = Duration::from_secs(now.saturating_sub(updated));
                    t.since = Instant::now().checked_sub(ago).unwrap_or(t.since);
                    threads.push(t);
                }
            }
        }
        let next_id = threads.iter().map(|t| t.meta.id).max().unwrap_or(0) + 1;
        let focus = threads.len().saturating_sub(1);
        let mut installed: Vec<(String, bool)> =
            Kind::all().iter().map(|k| (k.name().to_string(), provider::which(k.name()))).collect();
        installed.extend(provider::installed_presets().into_iter().map(|n| (n.to_string(), true)));
        let idle_after = match std::env::var("HOSH_IDLE_MIN").ok().and_then(|v| v.parse::<f64>().ok()) {
            Some(m) if m <= 0.0 => None,
            Some(m) => Some(Duration::from_secs_f64(m * 60.0)),
            None => Some(Duration::from_secs(600)),
        };
        let mut app = App {
            idle_after,
            pal,
            threads,
            focus,
            input: String::new(),
            cursor: 0,
            out,
            store,
            cwd,
            start: Instant::now(),
            dirty: true,
            quit: false,
            quit_armed: None,
            view: View::Chat,
            deferred: false,
            flash: None,
            next_id,
            agents: load_agents(),
            history: Vec::new(),
            hist: None,
            last_step: 0,
            body_h: 20,
            installed,
            attach: Vec::new(),
            split: None,
            panes: Vec::new(),
            rooms: Vec::new(),
        };
        app.ensure_loaded(app.focus);
        app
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
    pub fn animating(&self) -> bool {
        let b = self.bucket();
        self.flash.is_some()
            || self.motion()
            || self.threads.iter().any(|t| t.busy || t.starting || t.needs_you() || t.trail.lit(b, 4))
    }

    /// Something is gliding (eased scroll): tick at frame rate, not step rate.
    pub fn motion(&self) -> bool {
        self.threads.iter().any(|t| (t.shown - t.scroll as f32).abs() > 0.01)
    }

    pub fn on_tick(&mut self) {
        for t in &mut self.threads {
            let target = t.scroll as f32;
            let d = target - t.shown;
            if d.abs() > 0.01 {
                // Critically-damped-ish glide; snaps when close.
                t.shown = if d.abs() < 0.6 { target } else { t.shown + d * 0.35 };
                self.dirty = true;
            }
        }
        let s = self.step();
        if s != self.last_step {
            self.last_step = s;
            self.dirty = true;
        }
        if let Some((_, at)) = &self.flash {
            if at.elapsed() > Duration::from_secs(4) {
                self.flash = None;
                self.dirty = true;
            }
        }
    }

    fn say(&mut self, s: impl Into<String>) {
        self.flash = Some((s.into(), Instant::now()));
    }

    /// Persist thread `i`: its row, plus only the blocks changed since the last save.
    fn save(&mut self, i: usize) {
        if let (Some(store), Some(t)) = (self.store.as_mut(), self.threads.get_mut(i)) {
            let from = if t.loaded { Some(t.dirty_from.min(t.blocks.len())) } else { None };
            if store.save(&t.meta, &t.blocks, from).is_ok() {
                t.dirty_from = usize::MAX;
            }
        }
    }

    /// Stop agent processes idle longer than `HOSH_IDLE_MIN` (default 10) whose
    /// sessions resume, freeing their memory; returns when the next one falls due.
    /// A one-shot deadline, so an idle hosh still wakes zero times per second.
    pub fn reap(&mut self) -> Option<Duration> {
        let after = self.idle_after?;
        let mut next: Option<Duration> = None;
        for t in &mut self.threads {
            if t.tx.is_none() || t.busy || t.starting || !t.resumable || !t.approvals.is_empty() || !t.queue.is_empty() {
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
    pub fn ensure_loaded(&mut self, i: usize) {
        let Some(t) = self.threads.get_mut(i) else { return };
        if t.loaded {
            return;
        }
        let blocks = self.store.as_ref().and_then(|s| s.blocks(t.meta.id).ok()).unwrap_or_default();
        t.set_blocks(blocks);
    }

    pub fn save_all(&mut self) {
        for i in 0..self.threads.len() {
            self.save(i);
        }
    }

    // ---------------------------------------------------------------- agents

    pub fn on_msg(&mut self, msg: Msg) {
        self.dirty = true;
        match msg {
            Msg::Agent(id, ev) => self.on_agent(id, ev),
            Msg::Diff(id, text) => {
                if self.focused().map(|t| t.meta.id) == Some(id) {
                    self.view = View::Diff { tid: id, text, scroll: 0, cache: None };
                }
            }
            Msg::GitDone(id, res) => {
                if let Some(i) = self.idx(id) {
                    let t = &mut self.threads[i];
                    match res {
                        Ok(s) => t.push(Block::Notice(s)),
                        Err(e) => t.push(Block::Error(e)),
                    }
                    self.save(i);
                }
                if let View::Diff { tid, .. } = self.view {
                    if tid == id {
                        self.open_diff();
                    }
                }
            }
        }
    }

    fn on_agent(&mut self, id: ThreadId, ev: AgentEvent) {
        let Some(i) = self.idx(id) else { return };
        self.ensure_loaded(i);
        let bucket = self.bucket();
        let focused = i == self.focus;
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
                t.push(Block::Tool { id, title, detail, state: ToolState::Running, output: String::new() });
            }
            AgentEvent::ToolEnd { id, ok, output } => {
                t.trail.add(bucket, 30.0);
                if let Some(j) = t.blocks.iter().rposition(|b| matches!(b, Block::Tool { id: bid, .. } if *bid == id)) {
                    if let Block::Tool { state, output: o, .. } = &mut t.blocks[j] {
                        *state = if ok { ToolState::Ok } else { ToolState::Failed };
                        *o = output;
                    }
                    t.touch(j);
                }
            }
            AgentEvent::Approval(req) => {
                t.trail.add(bucket, 80.0);
                t.approvals.push_back(req);
                if focused {
                    self.deferred = false;
                } else {
                    bell();
                }
            }
            AgentEvent::ApprovalGone => t.approvals.clear(),
            AgentEvent::TurnDone { usage } => {
                crate::perf::mark("done", id);
                if std::mem::take(&mut t.interrupting) {
                    t.push(Block::Notice("interrupted".into()));
                }
                t.busy = false;
                t.since = Instant::now();
                if let (Some(sent), Some(first)) = (t.sent_at.take(), t.first_at.take()) {
                    let secs = t.since.duration_since(first).as_secs_f32();
                    // ~4 bytes per token: an estimate, labelled as one.
                    let rate = if secs > 0.3 { format!(" · ~{:.0} tok/s", t.out_bytes as f32 / 4.0 / secs) } else { String::new() };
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
                let next = (!t.queue.is_empty()).then(|| t.queue.remove(0));
                self.save(i);
                if let Some((text, images)) = next {
                    self.send_prompt(i, text, images);
                }
            }
            AgentEvent::Quota(q) => t.quota = Some(q),
            AgentEvent::Context { used, size } => t.ctx = Some((used, size)),
            AgentEvent::Models(m) => t.models = m,
            AgentEvent::Notice(s) => t.push(Block::Notice(s)),
            AgentEvent::Error(e) => {
                if !t.interrupting {
                    t.failed = true;
                    t.push(Block::Error(e));
                }
            }
            AgentEvent::Exited(why) => {
                // A restarted thread already has a live sender; this exit is the old process.
                if t.tx.as_ref().is_some_and(|tx| !tx.is_closed()) {
                    return;
                }
                t.tx = None;
                t.busy = false;
                t.starting = false;
                t.approvals.clear();
                if why != "stopped" {
                    t.failed = true;
                    t.push(Block::Error(format!("{} {why}", t.meta.kind.name())));
                }
                self.save(i);
            }
        }
    }

    fn ensure_running(&mut self, i: usize) {
        let t = &mut self.threads[i];
        if t.tx.is_some() {
            return;
        }
        let spec = Spec {
            kind: t.meta.kind.clone(),
            cwd: t.meta.cwd.clone(),
            model: t.meta.model.clone(),
            bili: t.meta.bili,
            resume: t.meta.session.clone(),
        };
        t.starting = true;
        t.asleep = false;
        if !t.busy {
            t.since = Instant::now();
        }
        crate::perf::mark("spawn", t.meta.id);
        t.tx = Some(provider::spawn(t.meta.id, spec, self.out.clone()));
    }

    fn send_prompt(&mut self, i: usize, text: String, images: Vec<String>) {
        self.ensure_running(i);
        let bucket = self.bucket();
        let t = &mut self.threads[i];
        if t.meta.title.starts_with("new ") {
            t.meta.title = provider::one_line(&text, 40);
        }
        t.failed = false;
        t.interrupting = false;
        t.busy = true;
        t.since = Instant::now();
        t.sent_at = Some(t.since);
        t.first_at = None;
        t.out_bytes = 0;
        t.scroll = 0;
        t.heard = Instant::now();
        t.trail.add(bucket, 20.0);
        t.push(Block::User(text.clone()));
        for p in &images {
            t.push(Block::Image(p.clone()));
        }
        if let Some(tx) = &t.tx {
            let _ = tx.send(Cmd::Prompt { text, images });
        }
        crate::perf::mark("send", t.meta.id);
        self.save(i);
        crate::perf::mark("saved", 0);
    }

    fn new_thread(&mut self, kind: Kind, model: Option<String>, worktree: bool, bili: bool, cwd: Option<PathBuf>) -> usize {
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
                None => self.say("not a git repo — worktree skipped"),
            }
        }
        let meta = ThreadMeta {
            id,
            title: format!("new {}", kind.name()),
            kind,
            model,
            cwd,
            branch,
            session: None,
            bili,
        };
        let mut t = Thread::new(meta, Vec::new(), true);
        if bili && !provider::which("bili") {
            t.push(Block::Error("bili not found — install with: npm install -g billion-context --prefix=~/.local".into()));
        } else if bili && t.meta.kind == Kind::Claude {
            t.push(Block::Notice("routing through billion-context; Claude Remote Control is unavailable in this mode".into()));
        }
        self.threads.push(t);
        let i = self.threads.len() - 1;
        self.set_focus(i);
        self.ensure_running(i);
        self.save(i);
        i
    }

    fn set_focus(&mut self, i: usize) {
        if i < self.threads.len() {
            // The thread leaving input keeps its place in the other pane.
            if self.split.is_some() && i != self.focus {
                let leaving = self.threads.get(self.focus).map(|t| t.meta.id);
                if self.split == Some(self.threads[i].meta.id) {
                    self.split = leaving;
                }
            }
            self.focus = i;
            self.ensure_loaded(i);
            self.threads[i].unread = false;
            self.deferred = false;
            self.view = View::Chat;
        }
    }

    /// Jump to the lane that most needs the user, else cycle.
    fn focus_step(&mut self, dir: isize) {
        let n = self.threads.len();
        if n == 0 {
            return;
        }
        let i = (self.focus as isize + dir).rem_euclid(n as isize) as usize;
        self.set_focus(i);
    }

    fn answer(&mut self, key: char) -> bool {
        let Some(t) = self.threads.get_mut(self.focus) else { return false };
        let Some(req) = t.approvals.front() else { return false };
        let Some(choice) = req.choices.iter().find(|c| c.key == key).cloned() else { return false };
        let req = t.approvals.pop_front().unwrap();
        if let Some(tx) = &t.tx {
            let _ = tx.send(Cmd::Answer { token: req.token, value: choice.value });
        }
        t.push(Block::Notice(format!("{} — {}", req.title, choice.label)));
        true
    }

    fn open_diff(&mut self) {
        let Some(t) = self.focused() else { return };
        let (id, dir, out) = (t.meta.id, t.meta.cwd.clone(), self.out.clone());
        tokio::task::spawn_blocking(move || {
            let _ = out.send(Msg::Diff(id, git::diff(&dir)));
        });
    }

    fn git_job(&mut self, f: impl FnOnce(&std::path::Path) -> Result<String, String> + Send + 'static) {
        let Some(t) = self.focused() else { return };
        let (id, dir, out) = (t.meta.id, t.meta.cwd.clone(), self.out.clone());
        tokio::task::spawn_blocking(move || {
            let _ = out.send(Msg::GitDone(id, f(&dir)));
        });
    }

    // ----------------------------------------------------------------- input

    pub fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k),
            Event::Paste(s) => {
                let s = s.replace("\r\n", "\n").replace('\r', "\n");
                // Dragging files into the terminal pastes their paths; images become attachments.
                let paths = image_paths(&s);
                if !paths.is_empty() {
                    let n = paths.len();
                    self.attach.extend(paths);
                    self.say(format!("{n} image{} attached — backspace on an empty line removes", if n > 1 { "s" } else { "" }));
                } else {
                    self.input.insert_str(self.cursor, &s);
                    self.cursor += s.len();
                }
            }
            Event::Mouse(m) => {
                let hit = |r: &Rect| m.column >= r.x && m.column < r.x + r.width && m.row >= r.y && m.row < r.y + r.height;
                match m.kind {
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let d = if m.kind == MouseEventKind::ScrollUp { 3 } else { -3 };
                        match self.panes.iter().find(|(r, _)| hit(r)).map(|p| p.1) {
                            Some(i) if matches!(self.view, View::Chat) => {
                                if let Some(t) = self.threads.get_mut(i) {
                                    t.scroll = (t.scroll as isize + d).max(0) as usize;
                                }
                            }
                            _ => self.scroll(d),
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let Some(i) = self.rooms.iter().chain(self.panes.iter()).find(|(r, _)| hit(r)).map(|p| p.1) else { return };
                        self.set_focus(i);
                    }
                    _ => return,
                }
            }
            Event::Resize(..) => {}
            _ => return,
        }
        self.dirty = true;
    }

    fn scroll(&mut self, d: isize) {
        match &mut self.view {
            View::Diff { scroll, .. } => *scroll = (*scroll as isize - d).max(0) as usize,
            View::Chat => {
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.scroll = (t.scroll as isize + d).max(0) as usize;
                }
            }
        }
    }

    fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);

        if !(ctrl && k.code == KeyCode::Char('c')) {
            self.quit_armed = None;
        }

        // Approval capture: plain keys answer the signal.
        let pending = self.focused().is_some_and(|t| t.needs_you());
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

        match k.code {
            KeyCode::Char('c') if ctrl => self.ctrl_c(),
            KeyCode::Char('d') if ctrl => match self.view {
                View::Diff { .. } => self.view = View::Chat,
                View::Chat => self.open_diff(),
            },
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
            KeyCode::Char('y') if ctrl => self.copy_last(),
            KeyCode::Char('\\') if ctrl => self.toggle_split(),
            KeyCode::Char('4') if ctrl => self.toggle_split(), // some terminals send ctrl-\\ as ctrl-4
            KeyCode::Char('o') if ctrl => {
                if let Some(other) = self.split.and_then(|id| self.idx(id)) {
                    self.set_focus(other);
                }
            }
            KeyCode::Enter if alt || shift => self.insert('\n'),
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
                if matches!(self.view, View::Diff { .. }) {
                    self.view = View::Chat;
                } else if let Some(t) = self.threads.get_mut(self.focus) {
                    if t.scroll == 0 && self.split.is_some() {
                        self.split = None;
                    }
                    t.scroll = 0;
                }
            }
            _ => {}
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
        if let Some(t) = self.threads.get_mut(self.focus) {
            if t.busy {
                if let Some(tx) = &t.tx {
                    let _ = tx.send(Cmd::Interrupt);
                }
                t.interrupting = true;
                // Stop means stop: queued messages come back to the composer instead of sending.
                let queued: Vec<(String, Vec<String>)> = t.queue.drain(..).collect();
                if !queued.is_empty() && self.input.is_empty() {
                    let (texts, imgs): (Vec<String>, Vec<Vec<String>>) = queued.into_iter().unzip();
                    self.input = texts.join("\n");
                    self.cursor = self.input.len();
                    self.attach.extend(imgs.into_iter().flatten());
                    self.say("stopping — your queued message is back in the composer");
                } else {
                    self.say("interrupt sent");
                }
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
            self.say(format!("ctrl-c again to quit — {working} still working"));
        } else {
            self.quit = true;
        }
    }

    fn submit(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() && self.attach.is_empty() {
            return;
        }
        let text = if text.is_empty() { "What is in this image?".to_string() } else { text };
        self.input.clear();
        self.cursor = 0;
        self.hist = None;
        self.history.push(text.clone());
        if let Some(cmd) = text.strip_prefix('/') {
            self.slash(cmd);
            return;
        }
        if self.threads.is_empty() {
            let kind = self.default_kind();
            self.new_thread(kind, None, false, false, None);
        }
        let i = self.focus;
        let images = std::mem::take(&mut self.attach);
        if self.threads[i].busy {
            self.threads[i].queue.push((text, images));
            let n = self.threads[i].queue.len();
            self.say(format!("queued ({n}) — sends when this turn ends"));
        } else {
            self.send_prompt(i, text, images);
        }
    }

    fn toggle_split(&mut self) {
        if self.split.take().is_some() {
            return;
        }
        let n = self.threads.len();
        if n < 2 {
            self.say("split needs two threads — /new another agent first");
            return;
        }
        // Pair with whichever other thread most wants attention, else the previous one.
        let other = (0..n)
            .filter(|&j| j != self.focus)
            .max_by_key(|&j| {
                let t = &self.threads[j];
                (t.needs_you(), t.busy, t.unread, j)
            })
            .unwrap();
        self.split = Some(self.threads[other].meta.id);
    }

    /// Copy the latest assistant reply to the system clipboard (OSC 52), since
    /// mouse capture stops plain terminal selection.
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
        self.say(format!("copied reply ({} chars) — shift-drag also selects text", text.chars().count()));
    }

    fn default_kind(&self) -> Kind {
        Kind::all().into_iter().find(|k| provider::which(k.name())).unwrap_or(Kind::Claude)
    }

    fn parse_kind(&self, s: &str) -> Option<Kind> {
        Kind::parse(s)
            .or_else(|| self.agents.get(s).map(|cmd| Kind::Acp { name: s.to_string(), cmd: cmd.clone() }))
            .or_else(|| provider::preset(s))
    }

    fn slash(&mut self, line: &str) {
        let mut parts = line.split_whitespace();
        let cmd = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        let rest = line[cmd.len()..].trim().to_string();
        match cmd {
            "new" | "n" => {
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
            "model" | "m" => {
                let offered = self.focused().map(|t| t.models.clone()).unwrap_or_default();
                let Some(m) = args.first() else {
                    let list = if offered.is_empty() {
                        "usage: /model <name> — this agent hasn't listed its models".to_string()
                    } else {
                        let l: Vec<String> = offered.iter().enumerate().map(|(n, m)| format!("{} {m}", n + 1)).collect();
                        format!("models: {}  — /model <number|name>", l.join("   "))
                    };
                    match self.threads.get_mut(self.focus) {
                        Some(t) => t.push(Block::Notice(list)),
                        None => self.say(list),
                    }
                    return;
                };
                let m = match m.parse::<usize>() {
                    Ok(n) if n >= 1 && n <= offered.len() => offered[n - 1].as_str(),
                    _ => m,
                };
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.meta.model = Some(m.to_string());
                    match &t.tx {
                        Some(tx) => {
                            let _ = tx.send(Cmd::SetModel(m.to_string()));
                        }
                        None => t.push(Block::Notice(format!("model → {m}"))),
                    }
                    self.save(self.focus);
                }
            }
            "bili" => {
                let on = args.first().map(|a| *a != "off").unwrap_or(true);
                if let Some(t) = self.threads.get_mut(self.focus) {
                    t.meta.bili = on;
                    t.tx = None; // restart lazily on next prompt, resuming the session
                    t.busy = false;
                    let msg = if on {
                        "billion-context on — the agent restarts through bili on your next message"
                    } else {
                        "billion-context off — next message talks to the provider directly"
                    };
                    t.push(Block::Notice(msg.into()));
                    self.save(self.focus);
                }
            }
            "handoff" | "h" => {
                let Some(k) = args.first().and_then(|a| self.parse_kind(a)) else {
                    self.say("usage: /handoff <claude|codex|agy|opencode|…> [note]");
                    return;
                };
                let Some(src) = self.focused() else { return };
                let note = args[1..].join(" ");
                let ctx = transcript(src, 12_000);
                let from = src.meta.kind.name().to_string();
                let cwd = src.meta.cwd.clone();
                let i = self.new_thread(k, None, false, false, Some(cwd));
                self.threads[i].meta.title = format!("← {from}: {}", if note.is_empty() { "continue" } else { &note });
                let prompt = format!(
                    "You are taking over a coding session from another agent ({from}). Transcript so far:\n\n{ctx}\n\n{}",
                    if note.is_empty() { "Continue from where it left off.".to_string() } else { note }
                );
                self.send_prompt(i, prompt, Vec::new());
            }
            "diff" | "d" => self.open_diff(),
            "image" | "img" => {
                let paths = image_paths(&rest);
                if paths.is_empty() {
                    self.say("usage: /image <path.png|jpg|gif|webp> — or drag the file into the terminal");
                } else {
                    self.attach.extend(paths);
                }
            }
            "split" => self.toggle_split(),
            "copy" => self.copy_last(),
            "commit" | "c" => {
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
                    self.save(self.focus);
                }
            }
            "close" | "x" => {
                if self.threads.is_empty() {
                    return;
                }
                let t = self.threads.remove(self.focus);
                if let Some(s) = self.store.as_mut() {
                    let _ = s.delete(t.meta.id);
                }
                self.focus = self.focus.min(self.threads.len().saturating_sub(1));
                self.ensure_loaded(self.focus);
                if self.split == Some(t.meta.id) || self.threads.len() < 2 {
                    self.split = None;
                }
                self.view = View::Chat;
            }
            "night" => self.pal = Pal::night(),
            "day" => self.pal = Pal::day(),
            "quit" | "q" => self.quit = true,
            _ => {
                let more = provider::installed_presets().join("|");
                let help = format!("/new [claude|codex|agy|opencode|{more}] [wt] [bili] [model]   /model [n|name]   \
                            /handoff <agent> [note]   /image <path>   /split   /copy   /bili on|off   /diff   \
                            /commit <msg>   /push   /pr   /rename <title>   /close   /day   /night   /quit\n\
                            tab next room · enter send · alt-enter newline · ctrl-c stop · ctrl-y copy reply · \
                            ctrl-\\ split · ctrl-o other pane · ctrl-d diff · ctrl-g answer a deferred request · pgup/pgdn dig");
                match self.threads.get_mut(self.focus) {
                    Some(t) => t.push(Block::Notice(help)),
                    None => self.say("/new claude · /new codex · /new agy · /new opencode"),
                }
            }
        }
        // Invalidate every cached render after a palette switch.
        if cmd == "night" || cmd == "day" {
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
    let ok = |p: &String| {
        let l = p.to_lowercase();
        [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| l.ends_with(e)) && std::path::Path::new(p).is_file()
    };
    if !out.is_empty() && out.iter().all(ok) {
        out
    } else {
        Vec::new()
    }
}

/// Extra ACP agents from ~/.config/hosh/agents.json (or the old tama path):
/// {"name": ["cmd", "arg"]}.
fn load_agents() -> HashMap<String, Vec<String>> {
    // README documents ~/.config/hosh; also accept the platform config dir, the data dir
    // ($HOSH_DATA, used by the benchmarks) and the pre-rename tama location.
    let mut paths = vec![crate::store::data_dir().join("agents.json")];
    if let Some(h) = dirs::home_dir() {
        paths.push(h.join(".config/hosh/agents.json"));
    }
    if let Some(d) = dirs::config_dir() {
        paths.push(d.join("hosh/agents.json"));
        paths.push(d.join("tama/agents.json"));
    }
    paths
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let dir = std::env::temp_dir().join("hosh test dir");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.png");
        std::fs::write(&f, b"x").unwrap();
        let fs = f.to_string_lossy().to_string();
        assert_eq!(image_paths(&fs.replace(' ', "\\ ")), vec![fs.clone()]);
        assert_eq!(image_paths(&format!("'{fs}'")), vec![fs.clone()]);
        assert!(image_paths("hello world").is_empty());
        assert!(image_paths(&format!("{fs} and text")).is_empty());
    }
}
