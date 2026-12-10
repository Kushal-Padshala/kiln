//! One floating list, three uses: slash-command autocomplete, the model
//! picker and the command palette (ctrl-k). Search, selection, scroll and a
//! footer; it draws inside the normal frame and adds no ticks of its own.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::theme::{mix, Pal};

/// Every slash command: name, alias, argument hint, what it does.
/// The popup, `/help` and the dispatcher all read this table.
pub const COMMANDS: &[(&str, &str, &str, &str)] = &[
    ("new", "n", "[agent] [wt] [bili] [model]", "start a new room"),
    ("folder", "", "[new|move]", "organize chats or open a chat in a project"),
    ("model", "m", "[name]", "pick a model and reasoning level"),
    ("effort", "", "[level|default]", "set reasoning effort for this room"),
    ("research", "", "<question> · or --agent claude|codex <question>", "research the public web in a read-only room, with citations"),
    ("side", "", "[agent] [title]", "open a side chat, on this agent or another"),
    ("fork", "", "[agent] [title]", "branch this conversation, on this agent or another"),
    ("handoff", "h", "<agent> [note]", "pass this conversation to another agent"),
    ("import", "", "", "open a claude or codex session from this project"),
    ("export", "", "[md|json]", "save this room as Markdown or JSON"),
    ("image", "img", "<path>", "attach an image to the next message"),
    ("split", "", "", "another room beside this one"),
    ("open", "", "", "side chat, fork, changes beside the room"),
    ("copy", "", "", "copy the last reply"),
    ("diff", "d", "", "review this room's changes"),
    ("files", "", "", "browse files in the current workspace"),
    ("cost", "usage", "", "spend by project, agent and model"),
    ("welcome", "start", "", "pick an agent and start fresh"),
    ("loop", "", "[10m] [x5] <prompt>", "send a prompt again and again"),
    ("agent", "", "fixer · every 30m [agent] <job> · run · pause · autopilot · stop", "a standing agent that checks on schedule and brings you cards"),
    ("connect", "", "linear <key> · slack <webhook> · mcp <name>", "GitHub, Linear, Slack and your MCP servers"),
    ("account", "", "agy [reload]", "switch Antigravity accounts or reload your CLI login"),
    ("goal", "", "[x8] <goal> [check: cmd]", "keep going until a goal is met"),
    ("delegate", "", "", "toggle handing big tasks to subagents"),
    ("orchestrate", "", "", "main agent only plans and delegates; workers do the work"),
    ("python", "", "", "one tool: the agent works in a persistent Python kernel"),
    ("octopus", "octopus-mode", "[on|off|show|done <id>|ceiling <tools>]", "opt-in kiln kernel: triggers that fire, workers with a ceiling, goals that verify"),
    ("native", "", "", "use the CLI's own tools and prompt instead of kiln's"),
    ("auto", "", "", "full access: agents in this room ask for nothing"),
    ("evolve", "", "[history|rollback <rev>]", "harness revisions; the room already learns"),
    ("memory", "", "[list|show|add <key> <text>|rm <key>]", "view or edit durable project and user memory"),
    ("skills", "", "[list]", "list evolved skills available in this project"),
    ("todo", "", "[add text @10m]", "your todo list and reminders"),
    ("remind", "", "10m|15:30 text", "ring a reminder at a time"),
    ("commit", "c", "<message>", "commit the changes"),
    ("push", "", "", "push the branch"),
    ("pr", "", "", "push and open a pull request"),
    ("worktrees", "wt", "", "inspect, merge and prune room worktrees"),
    ("bili", "", "on|off", "route through billion-context"),
    ("stop", "", "", "stop the current turn"),
    ("rename", "", "<title>", "rename this room"),
    ("close", "x", "", "archive this room or side chat (⌘W); /archived brings it back"),
    ("archived", "", "", "reopen an archived room (⌘E)"),
    ("search", "find", "[query]", "search active and archived transcripts"),
    ("delete", "", "", "delete this room and its history for good"),
    ("day", "", "", "light theme"),
    ("scene", "", "[dusk|dawn|ember|storm|night|aurora|peaks|dunes|sea|mix|next]", "landscape: toggle, pin one, or one per room"),
    ("video", "", "[path]", "play a video in this room (esc stops)"),
    ("update", "", "[now|check|preview]", "check for updates, preview forge, or upgrade kiln"),
    ("night", "", "", "dark theme"),
    ("help", "", "", "every command and key"),
    ("quit", "q", "", "leave"),
];

/// Canonical name for a typed command or alias.
pub fn command(name: &str) -> Option<&'static str> {
    COMMANDS.iter().find(|c| c.0 == name || (!c.1.is_empty() && c.1 == name)).map(|c| c.0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Slash,
    Model,
    Palette,
    Import,
    Archived,
    Search,
    Video,
    Folders(Folders),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Folders {
    List,
    New,
    Open(i64),
    Agents(i64),
    Move(u64),
    Name(Option<i64>),
    Path(Option<i64>),
    Remove(i64),
}

#[derive(Clone, Debug)]
pub enum Act {
    /// Put this text in the composer and keep typing.
    Complete(String),
    /// Run this slash line (without the slash).
    Run(String),
    /// Use a model: agent name, model id.
    Model(String, String),
    Focus(usize),
    OpenModels,
    Folders(Folders),
    FolderName(Option<i64>, String),
    FolderPath(Option<i64>, String),
    FolderStart(i64, String),
    FolderCollect(i64),
    FolderMove(u64, Option<i64>),
    FolderToggle(i64),
    FolderRemove(i64),
    /// Open a native session: index into the import list.
    Import(usize),
    /// Bring an archived room back.
    Restore(u64),
    /// Jump to a matched block in a room or lane (restoring if archived).
    SearchHit { thread_id: u64, seq: usize, archived: bool, parent: Option<u64> },
}

#[derive(Clone, Debug)]
pub struct Item {
    pub dot: Option<Color>,
    pub label: String,
    pub detail: String,
    /// Right-aligned: a key hint, a value, or a star.
    pub hint: String,
    pub star: bool,
    pub act: Act,
}

impl Item {
    pub fn new(label: impl Into<String>, detail: impl Into<String>, act: Act) -> Item {
        Item { dot: None, label: label.into(), detail: detail.into(), hint: String::new(), star: false, act }
    }
    pub fn hint(mut self, h: impl Into<String>) -> Item {
        self.hint = h.into();
        self
    }
    pub fn dot(mut self, c: Color) -> Item {
        self.dot = Some(c);
        self
    }
}

pub struct Menu {
    pub kind: Kind,
    /// Search text (the slash popup searches the composer instead).
    pub query: String,
    pub sel: usize,
    pub top: usize,
    /// Model picker: which agent tab is showing (0 is favourites).
    pub tab: usize,
    /// Model picker: reasoning level chosen for the selected model.
    pub effort: Option<String>,
    pub anchor: Option<Rect>,
}

impl Menu {
    pub fn new(kind: Kind) -> Menu {
        Menu { kind, query: String::new(), sel: 0, top: 0, tab: 0, effort: None, anchor: None }
    }

    pub fn step(&mut self, d: isize, len: usize) {
        if len == 0 {
            self.sel = 0;
            return;
        }
        self.sel = (self.sel as isize + d).rem_euclid(len as isize) as usize;
    }
}

/// Lower is better; `None` is no match. Prefix, then word start, then
/// substring, then letters in order.
pub fn score(hay: &str, q: &str) -> Option<u32> {
    if q.is_empty() {
        return Some(0);
    }
    let h = hay.to_lowercase();
    let q = q.to_lowercase();
    if h.starts_with(&q) {
        return Some(0);
    }
    if h.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&q)) {
        return Some(1);
    }
    if let Some(p) = h.find(&q) {
        return Some(2 + p as u32);
    }
    let mut it = h.chars();
    let mut gaps = 0u32;
    for c in q.chars() {
        let mut n = 0;
        loop {
            match it.next() {
                Some(x) if x == c => break,
                Some(_) => n += 1,
                None => return None,
            }
        }
        gaps += n;
    }
    Some(100 + gaps)
}

/// Keep matching items, best first (ties keep their order).
pub fn filter(items: Vec<Item>, q: &str) -> Vec<Item> {
    let mut scored: Vec<(u32, usize, Item)> = items
        .into_iter()
        .enumerate()
        .filter_map(|(i, it)| {
            // Descriptions only count on a plain substring hit; letters-in-order
            // across a sentence matches almost anything.
            let s = score(&it.label, q).or_else(|| score(&it.detail, q).filter(|s| *s < 100).map(|s| s + 50))?;
            Some((s, i, it))
        })
        .collect();
    scored.sort_by_key(|(s, i, _)| (*s, *i));
    scored.into_iter().map(|(_, _, it)| it).collect()
}

/// What the frame needs to draw a menu, gathered by the app.
#[derive(Default)]
pub struct Data {
    pub items: Vec<Item>,
    /// Agent tabs for the model picker: (name, colour).
    pub tabs: Vec<(String, Color)>,
    pub placeholder: String,
    /// Rows under the list: (label, value).
    pub info: Vec<(String, String)>,
    /// Reasoning levels for the selected model.
    pub efforts: Vec<String>,
    pub keys: Vec<(String, String)>,
}

/// Panel surface: a step lighter than the ground, with a rounded border.
fn surface(pal: &Pal) -> (Color, Color) {
    (mix(pal.ground, pal.ink, 0.07), mix(pal.ground, pal.ink, 0.28))
}

/// Draw the menu docked just above `anchor` (the composer rule), inside `bounds`.
/// Returns screen rows of items, for the mouse.
/// Click targets beyond the list rows: picker tab `TAB + i`, reasoning level `EFFORT + i`.
pub const TAB: usize = 1 << 20;
pub const EFFORT: usize = 1 << 21;
pub const CLOSE: usize = 1 << 22;

pub fn draw(buf: &mut Buffer, bounds: Rect, anchor_y: u16, m: &mut Menu, v: &Data, pal: &Pal) -> Vec<(Rect, usize)> {
    if m.kind == Kind::Model { return draw_models(buf, bounds, m, v, pal); }
    let model = false;
    let search = m.kind != Kind::Slash;
    let extras = v.info.len() as u16 + u16::from(!v.efforts.is_empty()) * 2;
    let chrome = 2 + u16::from(model) * 2 + u16::from(search) * 2 + extras + u16::from(extras > 0) + 1;
    let room = if m.anchor.is_some() { bounds.height } else { anchor_y.saturating_sub(bounds.y) };
    let want = v.items.len().max(1) as u16;
    let list_h = want.min(if model { 9 } else { 10 }).min(room.saturating_sub(chrome)).max(1);
    let h = (list_h + chrome).min(room);
    let (rx, ry, w) = if m.kind == Kind::Slash {
        (bounds.x, anchor_y.saturating_sub(h), bounds.width)
    } else {
        let w_want = bounds.width.saturating_sub(2).min(if m.kind == Kind::Search { 88 } else { 72 }).max(20).min(bounds.width);
        if let Some(btn) = m.anchor {
            let right_x = btn.right().saturating_add(1);
            let right_w = bounds.right().saturating_sub(right_x);
            if right_w >= 36 {
                let w = w_want.min(right_w);
                let ry = btn.y.clamp(bounds.y, bounds.bottom().saturating_sub(h).max(bounds.y));
                (right_x, ry, w)
            } else {
                let rx = btn.x.min(bounds.right().saturating_sub(w_want)).max(bounds.x);
                let ry = if btn.bottom().saturating_add(h) <= bounds.bottom() {
                    btn.bottom()
                } else if btn.y >= bounds.y.saturating_add(h) {
                    btn.y - h
                } else {
                    bounds.bottom().saturating_sub(h).max(bounds.y)
                };
                (rx, ry, w_want)
            }
        } else {
            (bounds.x + 1, anchor_y.saturating_sub(h), w_want)
        }
    };
    if h < 4 || w < 12 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let r = Rect::new(rx, ry, w, h);
    let (bg, edge) = surface(pal);
    let base = Style::new().bg(bg).fg(pal.ink);
    // Wipe what's underneath, wide glyphs included.
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.reset();
            }
        }
    }
    buf.set_style(r, base);
    // Border.
    let line = |l: &str, mid: &str, rr: &str| format!("{l}{}{rr}", mid.repeat(r.width as usize - 2));
    buf.set_string(r.x, r.y, line("╭", "─", "╮"), base.fg(edge));
    buf.set_string(r.x, r.bottom() - 1, line("╰", "─", "╯"), base.fg(edge));
    for y in r.y + 1..r.bottom() - 1 {
        buf.set_string(r.x, y, "│", base.fg(edge));
        buf.set_string(r.right() - 1, y, "│", base.fg(edge));
    }
    let inner = Rect::new(r.x + 2, r.y + 1, r.width - 4, r.height - 2);
    let mut y = inner.y;
    let sep = |buf: &mut Buffer, y: u16| {
        buf.set_string(r.x, y, line("├", "─", "┤"), base.fg(edge));
    };

    if model {
        // Agent tabs: the active one bold, in its colour, underlined by a bar.
        let mut x = inner.x;
        for (i, (name, c)) in v.tabs.iter().enumerate() {
            let label = if i == 0 { "★ starred".to_string() } else { name.clone() };
            let wdt = label.width() as u16;
            if x + wdt > inner.right() {
                break;
            }
            let on = i == m.tab;
            let st = if on { base.fg(*c).add_modifier(Modifier::BOLD) } else { base.fg(pal.dim) };
            buf.set_string(x, y, &label, st);
            if on {
                buf.set_string(x, y + 1, "▔".repeat(wdt as usize), base.fg(*c));
            }
            rows.push((Rect::new(x, y, wdt, 2), TAB + i));
            x += wdt + 3;
        }
        y += 2;
    }
    if search {
        let q = &m.query;
        buf.set_string(inner.x, y, "⌕ ", base.fg(pal.dim));
        if q.is_empty() {
            buf.set_string(inner.x + 3, y, fit(&v.placeholder, inner.width as usize - 3), base.fg(pal.dim));
        } else {
            buf.set_string(inner.x + 2, y, fit(q, inner.width as usize - 3), base.fg(pal.ink));
        }
        // A block cursor at the end of the query.
        let cx = inner.x + 2 + (q.width() as u16).min(inner.width - 3);
        buf.set_string(cx, y, " ", Style::new().bg(pal.ink));
        y += 1;
        sep(buf, y);
        y += 1;
    }

    // The list.
    let n = v.items.len();
    if m.sel >= n {
        m.sel = n.saturating_sub(1);
    }
    let lh = list_h as usize;
    if m.sel < m.top {
        m.top = m.sel;
    } else if m.sel >= m.top + lh {
        m.top = m.sel + 1 - lh;
    }
    m.top = m.top.min(n.saturating_sub(lh));
    if n == 0 {
        let empty = if m.kind == Kind::Model && m.tab == 0 && m.query.is_empty() {
            "nothing starred yet · ctrl-s on any model stars it"
        } else if m.kind == Kind::Search && m.query.trim().is_empty() {
            "type to search active and archived transcripts"
        } else {
            "nothing matches"
        };
        buf.set_string(inner.x, y, empty, base.fg(pal.dim));
    }
    let sel_bg = mix(pal.ground, pal.ink, 0.16);
    for (k, it) in v.items.iter().enumerate().skip(m.top).take(lh) {
        let on = k == m.sel;
        let row = Rect::new(r.x + 1, y, r.width - 2, 1);
        let st = if on { base.bg(sel_bg) } else { base };
        buf.set_style(row, st);
        if on {
            buf.set_string(r.x + 1, y, "▌", st.fg(pal.signal));
        }
        let mut x = inner.x;
        if let Some(c) = it.dot {
            buf.set_string(x, y, "●", st.fg(c));
            x += 2;
        }
        let hint_w = it.hint.width() as u16 + if it.star { 2 } else { 0 };
        let max_w = inner.right().saturating_sub(x) as usize;
        let avail = inner.right().saturating_sub(x).saturating_sub(hint_w + 1) as usize;
        let lab_st = if on { st.fg(pal.ink).add_modifier(Modifier::BOLD) } else { st.fg(pal.ink) };
        let label = fit(&it.label, if avail > 0 { avail } else { max_w });
        buf.set_string(x, y, &label, lab_st);
        let used = label.width() as u16;
        if !it.detail.is_empty() && (used as usize) + 3 < avail {
            let d = fit(&it.detail, avail - used as usize - 2);
            buf.set_string(x + used + 2, y, d, st.fg(pal.dim));
        }
        let mut hx = inner.right().saturating_sub(hint_w);
        if hx >= x + used + 1 {
            if !it.hint.is_empty() {
                buf.set_string(hx, y, &it.hint, st.fg(if on { pal.ink } else { pal.dim }));
                hx += it.hint.width() as u16 + 1;
            }
            if it.star {
                buf.set_string(hx, y, "★", st.fg(pal.beacon));
            }
        }
        rows.push((row, k));
        y += 1;
    }
    // Scroll position, as a thin rail on the right border.
    if n > lh {
        let list_y = rows.first().map(|(rr, _)| rr.y).unwrap_or(y);
        let thumb = ((m.top * lh) / n) as u16;
        let len = ((lh * lh) / n).max(1) as u16;
        for t in 0..len.min(list_h) {
            buf.set_string(r.right() - 1, list_y + thumb + t, "┃", base.fg(pal.dim));
        }
    }
    y = y.max(inner.y + (if model { 2 } else { 0 }) + (if search { 2 } else { 0 }) + list_h);

    if !v.info.is_empty() || !v.efforts.is_empty() {
        sep(buf, y);
        y += 1;
    }
    for (k, val) in &v.info {
        buf.set_string(inner.x, y, k, base.fg(pal.ink));
        let vw = val.width() as u16;
        buf.set_string(inner.right().saturating_sub(vw), y, fit(val, inner.width as usize / 2), base.fg(pal.dim));
        y += 1;
    }
    if !v.efforts.is_empty() {
        buf.set_string(inner.x, y, "REASONING", base.fg(pal.dim));
        y += 1;
        let cur = m.effort.clone().unwrap_or_default();
        let mut spans = Vec::new();
        let mut ex = inner.x;
        for (i, e) in v.efforts.iter().enumerate() {
            let ew = e.width() as u16 + 2;
            if ex + ew <= inner.right() {
                rows.push((Rect::new(ex, y, ew, 1), EFFORT + i));
            }
            ex += ew + 1;
            let on = *e == cur;
            if on {
                spans.push(Span::styled(format!(" {e} "), Style::new().bg(pal.beacon).fg(pal.on_light).add_modifier(Modifier::BOLD)));
            } else {
                spans.push(Span::styled(format!(" {e} "), base.fg(pal.dim)));
            }
            spans.push(Span::styled(" ", base));
        }
        buf.set_line(inner.x, y, &Line::from(spans), inner.width);
        y += 1;
    }
    // Keys.
    let mut spans = Vec::new();
    for (k, d) in &v.keys {
        spans.push(Span::styled(k.clone(), base.fg(pal.ink)));
        spans.push(Span::styled(format!(" {d}   "), base.fg(pal.dim)));
    }
    if y < r.bottom() - 1 {
        buf.set_line(inner.x, r.bottom() - 2, &Line::from(spans), inner.width);
    }
    rows
}

/// Full model browser with a provider rail and a discrete reasoning slider.
fn draw_models(buf: &mut Buffer, bounds: Rect, m: &mut Menu, v: &Data, pal: &Pal) -> Vec<(Rect, usize)> {
    let mut hits = Vec::new();
    if bounds.width < 28 || bounds.height < 10 { return hits; }
    let w = bounds.width.saturating_sub(4).min(106);
    let h = bounds.height.saturating_sub(2).min(28);
    let r = Rect::new(bounds.x + (bounds.width-w)/2, bounds.y + (bounds.height-h)/2, w, h);
    let base = Style::new().bg(pal.wall).fg(pal.ink);
    for y in r.y..r.bottom() {
        for x in r.x..r.right() { buf[(x,y)].reset(); }
    }
    buf.set_style(r, base);

    buf.set_string(r.right()-9,r.y+1,"× Close",base.fg(pal.dim));
    hits.push((Rect::new(r.right()-9,r.y+1,8,1),CLOSE));
    let query = if m.query.is_empty() { "Search every model…".to_string() } else { m.query.clone() };

    let rail = if w >= 60 { 19 } else { 0 };
    let list_x = r.x + rail + 2;
    let list_w = w - rail - 4;
    let top = r.y+5;
    let controls = h >= 16;
    let count = h.saturating_sub(if controls {12} else {8}).max(1) as usize;
    if rail > 0 {
        buf.set_style(Rect::new(r.x, r.y, rail, h),base.bg(pal.ground));
        buf.set_string(r.x+2,r.y+1,"PROVIDERS",base.bg(pal.ground).fg(pal.beacon).add_modifier(Modifier::BOLD));
        let first = m.tab.saturating_sub(count-1);
        for (k,(name,color)) in v.tabs.iter().enumerate().skip(first).take(count) {
            let y = top + (k-first) as u16;
            let st = if k==m.tab { base.bg(*color).fg(pal.on_light).add_modifier(Modifier::BOLD) } else { base.bg(pal.ground).fg(pal.dim) };
            buf.set_style(Rect::new(r.x+1,y,17,1),st);
            buf.set_string(r.x+2,y,fit(&format!("{} {name}",if k==m.tab {"▸"}else{" "}),16),st);
            hits.push((Rect::new(r.x+1,y,17,1),TAB+k));
        }
    }
    buf.set_string(list_x,r.y+1,if rail > 0 { "MODELS" } else { "CHOOSE MODEL" },base.fg(pal.ink).add_modifier(Modifier::BOLD));
    buf.set_string(list_x,r.y+3,fit(&format!("⌕  {query}"),list_w as usize),base.fg(pal.beacon));
    let n=v.items.len();
    m.sel=m.sel.min(n.saturating_sub(1));
    if m.sel<m.top {m.top=m.sel;}
    if m.sel>=m.top+count {m.top=m.sel+1-count;}
    m.top=m.top.min(n.saturating_sub(count));
    for (k,item) in v.items.iter().enumerate().skip(m.top).take(count) {
        let y=top+(k-m.top) as u16;
        let accent=item.dot.unwrap_or(pal.beacon);
        let st=if k==m.sel {base.bg(mix(pal.wall,accent,0.22)).add_modifier(Modifier::BOLD)}else{base};
        let rect=Rect::new(list_x,y,list_w,1);
        buf.set_style(rect,st);
        buf.set_string(list_x,y,if k==m.sel { "▌" } else { " " },st.fg(accent));
        let label=fit(&item.label,list_w.saturating_sub(14) as usize);
        buf.set_string(list_x+1,y,label,st);
        buf.set_string(rect.right()-12,y,fit(&item.hint,12),st.fg(pal.dim));
        hits.push((rect,k));
    }
    let footer=r.bottom()-6;
    if !controls {
        // Compact terminals devote the available rows to model selection.
    } else if v.efforts.is_empty() {
        buf.set_string(list_x,footer,fit("No reasoning levels reported",list_w as usize),base.fg(pal.dim));
    } else {
        let selected=m.effort.as_ref().and_then(|e|v.efforts.iter().position(|x|x==e)).unwrap_or(0);
        buf.set_string(list_x,footer,fit(&format!("REASONING   {}",v.efforts[selected]),list_w as usize),base.fg(pal.ink).add_modifier(Modifier::BOLD));
        let steps=v.efforts.len();
        let span=list_w.min((steps*14) as u16);
        for (k,effort) in v.efforts.iter().enumerate() {
            let start=(k as u16*span)/steps as u16;
            let end=((k+1) as u16*span)/steps as u16;
            let width=end-start;
            let on=k==selected;
            let st=if on {base.bg(pal.signal).fg(pal.on_light).add_modifier(Modifier::BOLD)}else{base.bg(pal.ground).fg(pal.dim)};
            let rect=Rect::new(list_x+start,footer+1,width.saturating_sub(1).max(1),3);
            buf.set_style(rect,st);
            let meter="▰".repeat((k+1).min(rect.width.saturating_sub(2) as usize));
            buf.set_string(rect.x+1,rect.y,meter,st.fg(if on {pal.on_light}else{pal.beacon}));
            let label=fit(effort,rect.width.saturating_sub(2) as usize);
            buf.set_string(rect.x+1,rect.y+1,label,st);
            if on {
                buf.set_string(rect.x+rect.width/2,rect.y+2,"▴",st);
            }
            hits.push((Rect::new(rect.x,rect.y,width,3),EFFORT+k));
        }
    }
    buf.set_string(r.x+2,r.bottom()-1,fit(&format!("{} models   ↑↓ browse   Enter choose   Esc close",n),w as usize-4),base.fg(pal.dim));
    hits
}

pub(crate) fn fit(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        assert_eq!(score("model", "mo"), Some(0));
        assert!(score("handoff", "off").unwrap() < score("handoff", "hof").unwrap());
        assert_eq!(score("split", "zz"), None);
        let items = vec![
            Item::new("commit", "", Act::Run("commit".into())),
            Item::new("copy", "", Act::Run("copy".into())),
            Item::new("close", "", Act::Run("close".into())),
        ];
        let got: Vec<String> = filter(items, "cop").into_iter().map(|i| i.label).collect();
        assert_eq!(got[0], "copy");
    }

    #[test]
    fn aliases_resolve() {
        assert_eq!(command("m"), Some("model"));
        assert_eq!(command("x"), Some("close"));
        assert_eq!(command("search"), Some("search"));
        assert_eq!(command("find"), Some("search"));
        assert_eq!(command("wt"), Some("worktrees"));
        assert_eq!(command("evolve"), Some("evolve"));
        assert_eq!(command("memory"), Some("memory"));
        assert_eq!(command("skills"), Some("skills"));
        assert_eq!(command("nope"), None);
    }

    #[test]
    fn evolve_commands_present_in_catalog() {
        let find = |name: &str| COMMANDS.iter().find(|c| c.0 == name).copied();
        let ev = find("evolve").expect("evolve command");
        assert!(ev.2.contains("rollback <rev>"));
        let mem = find("memory").expect("memory command");
        assert!(mem.2.contains("add <key> <text>"));
        let sk = find("skills").expect("skills command");
        assert!(sk.2.contains("list"));
    }
}
