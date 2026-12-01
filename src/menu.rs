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
    ("model", "m", "[name]", "pick a model and reasoning level"),
    ("side", "", "", "open a side chat beside this room"),
    ("fork", "", "", "branch this conversation into a side chat"),
    ("handoff", "h", "<agent> [note]", "pass this conversation to another agent"),
    ("import", "", "", "open a claude or codex session from this project"),
    ("export", "", "[md|json]", "save this room as Markdown or JSON"),
    ("image", "img", "<path>", "attach an image to the next message"),
    ("split", "", "", "another room beside this one"),
    ("open", "", "", "side chat, fork, changes beside the room"),
    ("copy", "", "", "copy the last reply"),
    ("diff", "d", "", "review this room's changes"),
    ("cost", "usage", "", "spend by project, agent and model"),
    ("loop", "", "[10m] [x5] <prompt>", "send a prompt again and again"),
    ("goal", "", "[x8] <goal> [check: cmd]", "keep going until a goal is met"),
    ("delegate", "", "", "toggle handing big tasks to subagents"),
    ("todo", "", "[add text @10m]", "your todo list and reminders"),
    ("remind", "", "10m|15:30 text", "ring a reminder at a time"),
    ("commit", "c", "<message>", "commit the changes"),
    ("push", "", "", "push the branch"),
    ("pr", "", "", "push and open a pull request"),
    ("bili", "", "on|off", "route through billion-context"),
    ("stop", "", "", "stop the current turn"),
    ("rename", "", "<title>", "rename this room"),
    ("close", "x", "", "close this room"),
    ("day", "", "", "light theme"),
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
    /// Open a native session: index into the import list.
    Import(usize),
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
}

impl Menu {
    pub fn new(kind: Kind) -> Menu {
        Menu { kind, query: String::new(), sel: 0, top: 0, tab: 0, effort: None }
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

pub fn draw(buf: &mut Buffer, bounds: Rect, anchor_y: u16, m: &mut Menu, v: &Data, pal: &Pal) -> Vec<(Rect, usize)> {
    let model = m.kind == Kind::Model;
    let search = m.kind != Kind::Slash;
    let extras = v.info.len() as u16 + u16::from(!v.efforts.is_empty()) * 2;
    let chrome = 2 + u16::from(model) * 2 + u16::from(search) * 2 + extras + u16::from(extras > 0) + 1;
    let room = anchor_y.saturating_sub(bounds.y);
    let want = v.items.len().max(1) as u16;
    let list_h = want.min(if model { 9 } else { 10 }).min(room.saturating_sub(chrome)).max(1);
    let h = (list_h + chrome).min(room);
    if h < 4 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let w = bounds.width.saturating_sub(2).min(if m.kind == Kind::Slash { 64 } else { 72 }).max(20);
    let r = Rect::new(bounds.x + 1, anchor_y - h, w, h);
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
        let empty = if m.kind == Kind::Model && m.tab == 0 && m.query.is_empty() { "nothing starred yet · ctrl-s on any model stars it" } else { "nothing matches" };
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
        let avail = inner.right().saturating_sub(x + hint_w + 1) as usize;
        let lab_st = if on { st.fg(pal.ink).add_modifier(Modifier::BOLD) } else { st.fg(pal.ink) };
        let label = fit(&it.label, avail);
        buf.set_string(x, y, &label, lab_st);
        let used = label.width() as u16;
        if !it.detail.is_empty() && (used as usize) + 3 < avail {
            let d = fit(&it.detail, avail - used as usize - 2);
            buf.set_string(x + used + 2, y, d, st.fg(pal.dim));
        }
        let mut hx = inner.right() - hint_w;
        if !it.hint.is_empty() {
            buf.set_string(hx, y, &it.hint, st.fg(if on { pal.ink } else { pal.dim }));
            hx += it.hint.width() as u16 + 1;
        }
        if it.star {
            buf.set_string(hx, y, "★", st.fg(pal.beacon));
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

fn fit(s: &str, w: usize) -> String {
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
        assert_eq!(command("nope"), None);
    }
}
