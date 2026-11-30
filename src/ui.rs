//! Drawing. The screen is a view down from a crane cab: the street of agent
//! lanes on top (each with a light trail of its recent activity, and a lamp
//! that beats out a rhythm when it needs you), the focused thread up close
//! below, and the composer at the bottom.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block as WBlock, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Block, Thread, ToolState, View};
use crate::md;
use crate::provider::one_line;
use crate::theme::{mix, Pal};

/// Drum patterns, 16 steps of STEP_MS (a two-second bar).
const NEEDS: u16 = 0b1010_0000_1010_0000;
const FAILED: u16 = 0b1111_0000_0000_0000;
const DONE: u16 = 0b1000_0000_0000_0000;

fn beat(pat: u16, step: u64) -> bool {
    (pat >> (15 - (step % 16))) & 1 == 1
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let pal = app.pal.clone();
    f.render_widget(WBlock::new().style(Style::new().bg(pal.ground).fg(pal.ink)), area);
    if area.height < 8 || area.width < 30 {
        f.render_widget(Paragraph::new("tama needs a bigger window"), area);
        return;
    }

    let street_rows = if app.threads.is_empty() { 0 } else { app.threads.len().min(8) as u16 };
    let approval = approval_lines(app, area.width);
    let (input_lines, cursor) = composer_lines(app, area.width.saturating_sub(4));
    let input_h = (input_lines.len() as u16).clamp(1, 6);

    let mut y = area.y;
    let header = Rect::new(area.x, y, area.width, 1);
    y += 1;
    let street = Rect::new(area.x, y, area.width, street_rows);
    y += street_rows;
    let rule = Rect::new(area.x, y, area.width, 1);
    y += 1;
    let bottom_h = approval.len() as u16 + 1 + input_h + 1;
    let body_h = area.height.saturating_sub(y - area.y + bottom_h);
    let body = Rect::new(area.x, y, area.width, body_h);
    y += body_h;
    let appr = Rect::new(area.x, y, area.width, approval.len() as u16);
    y += appr.height;
    let status = Rect::new(area.x, y, area.width, 1);
    y += 1;
    let input = Rect::new(area.x, y, area.width, input_h);
    y += input_h;
    let hint = Rect::new(area.x, y, area.width, 1);

    draw_header(f.buffer_mut(), header, app, &pal);
    draw_street(f.buffer_mut(), street, app, &pal);
    f.buffer_mut().set_string(rule.x, rule.y, "─".repeat(rule.width as usize), Style::new().fg(pal.haze));
    app.body_h = body.height;
    match app.view {
        View::Chat => draw_chat(f.buffer_mut(), body, app, &pal),
        View::Diff { .. } => draw_diff(f.buffer_mut(), body, app, &pal),
    }
    f.render_widget(Paragraph::new(approval), appr);
    draw_status(f.buffer_mut(), status, app, &pal);

    // Composer: show the tail when the text is taller than the box.
    let skip = input_lines.len().saturating_sub(input_h as usize);
    let shown: Vec<Line> = input_lines.into_iter().skip(skip).collect();
    f.render_widget(Paragraph::new(shown), input);
    let pending = app.focused().is_some_and(|t| t.needs_you()) && !app.deferred;
    if !pending {
        let (cx, cy) = cursor;
        let cy = cy.saturating_sub(skip as u16);
        f.set_cursor_position(Position::new(input.x + 2 + cx, input.y + cy.min(input_h - 1)));
    }
    draw_hint(f.buffer_mut(), hint, app, &pal);
}

fn draw_header(buf: &mut Buffer, r: Rect, app: &App, pal: &Pal) {
    buf.set_string(r.x + 1, r.y, "tama", Style::new().fg(pal.ink).add_modifier(Modifier::BOLD));
    let where_ = app
        .focused()
        .map(|t| t.meta.cwd.clone())
        .unwrap_or_else(|| app.cwd.clone())
        .to_string_lossy()
        .replace(&dirs::home_dir().map(|h| h.to_string_lossy().to_string()).unwrap_or_default(), "~");
    let max = (r.width as usize).saturating_sub(40);
    buf.set_string(r.x + 7, r.y, tail(&where_, max), Style::new().fg(pal.dim));

    let working = app.threads.iter().filter(|t| t.busy).count();
    let needs = app.threads.iter().filter(|t| t.needs_you()).count();
    let mut spans: Vec<Span> = Vec::new();
    if needs > 0 {
        spans.push(Span::styled(format!("{needs} need you"), Style::new().fg(pal.signal).add_modifier(Modifier::BOLD)));
    }
    if working > 0 {
        if !spans.is_empty() {
            spans.push(Span::styled("  ", Style::new()));
        }
        spans.push(Span::styled(format!("{working} working"), Style::new().fg(pal.dim)));
    }
    let w: usize = spans.iter().map(|s| s.content.width()).sum();
    let x = r.right().saturating_sub(w as u16 + 1);
    buf.set_line(x, r.y, &Line::from(spans), w as u16);
}

fn draw_street(buf: &mut Buffer, r: Rect, app: &App, pal: &Pal) {
    if r.height == 0 {
        return;
    }
    let n = app.threads.len();
    let rows = r.height as usize;
    let first = if app.focus >= rows { app.focus + 1 - rows } else { 0 };
    let bucket = app.bucket();
    let step = app.step();
    for (row, i) in (first..n.min(first + rows)).enumerate() {
        let t = &app.threads[i];
        let y = r.y + row as u16;
        let focused = i == app.focus;
        let (bg, fg) = if focused { (pal.ink, pal.ground) } else { (pal.ground, pal.ink) };
        let base = Style::new().bg(bg).fg(fg);
        buf.set_string(r.x, y, " ".repeat(r.width as usize), base);

        // Lamp.
        let hue = pal.hue(&t.meta.kind);
        let (glyph, color) = if t.needs_you() {
            ("●", if beat(NEEDS, step) { pal.signal } else { mix(pal.signal, bg, 0.75) })
        } else if t.failed {
            ("●", if beat(FAILED, step) { pal.signal } else { mix(pal.signal, bg, 0.6) })
        } else if t.unread {
            ("●", if beat(DONE, step) { pal.beacon } else { mix(pal.beacon, bg, 0.45) })
        } else if t.busy || t.starting {
            ("●", hue)
        } else {
            ("○", mix(fg, bg, 0.55))
        };
        buf.set_string(r.x + 1, y, glyph, Style::new().bg(bg).fg(color));

        // Columns adapt to width: title | agent·model | trail | state.
        let wide = r.width >= 90;
        let title_w = if wide { 26 } else { 18 };
        let kind_w: u16 = if r.width >= 70 { 18 } else { 0 };
        let state = state_text(t);
        let state_w = 16u16;
        let mut x = r.x + 3;
        let title_style = if focused { base.add_modifier(Modifier::BOLD) } else { base };
        buf.set_string(x, y, fit(&t.meta.title, title_w as usize - 1), title_style);
        x += title_w;
        if kind_w > 0 {
            let model = t.meta.model.as_deref().unwrap_or("");
            let mut k = t.meta.kind.name().to_string();
            if !model.is_empty() {
                k = format!("{k}·{model}");
            }
            if t.meta.bili {
                k.push_str(" ⇣");
            }
            buf.set_string(x, y, fit(&k, kind_w as usize - 1), Style::new().bg(bg).fg(mix(hue, bg, 0.0)));
            x += kind_w;
        }
        let trail_w = r.right().saturating_sub(x + state_w + 1);
        draw_trail(buf, Rect::new(x, y, trail_w, 1), t, bucket, step, hue, (bg, fg), pal);
        let sx = r.right().saturating_sub(state_w);
        let sstyle = if t.needs_you() || t.failed {
            Style::new().bg(bg).fg(if focused { pal.ground } else { pal.signal }).add_modifier(Modifier::BOLD)
        } else {
            Style::new().bg(bg).fg(mix(fg, bg, 0.3))
        };
        buf.set_string(sx, y, fit(&state, state_w as usize - 1), sstyle);
    }
}

/// The light trail: each cell is one time bucket, newest on the right.
/// Brightness is how much the agent did then; age fades it into the street.
#[allow(clippy::too_many_arguments)]
fn draw_trail(buf: &mut Buffer, r: Rect, t: &Thread, bucket: u64, step: u64, hue: Color, (bg, fg): (Color, Color), pal: &Pal) {
    if r.width < 4 {
        return;
    }
    // While busy the last cell is the moving head; history sits left of it.
    let w = r.width as usize - usize::from(t.busy);
    // Push the hue toward the row's text colour so it holds contrast on
    // both the pale street and the dark spotlit lane.
    let lit = mix(hue, fg, if fg == pal.ground { 0.4 } else { 0.15 });
    let mut glow = 0.0f32;
    for c in 0..w {
        let age = w - 1 - c;
        let e = t.trail.at(bucket, age);
        let x = r.x + c as u16;
        let level = ((1.0 + e).ln() / (1.0 + 200.0f32).ln()).clamp(0.0, 1.0);
        // Afterglow: a burst keeps exposing the plate as it decays, so
        // activity reads as a continuous streak of light, not dashes.
        glow = level.max(glow * 0.9);
        let fade = age as f32 / w as f32;
        let (ch, color) = if glow < 0.05 {
            // Lane markings drift with time like a road seen from above.
            let abs = bucket as i64 - age as i64;
            if abs.rem_euclid(6) == 0 {
                ("·", mix(pal.haze, bg, 0.2))
            } else {
                (" ", bg)
            }
        } else {
            let ch = if glow > 0.3 { "━" } else { "─" };
            (ch, mix(lit, bg, ((1.0 - glow) * 0.7 + fade * 0.3).min(0.85)))
        };
        if let Some(cell) = buf.cell_mut((x, r.y)) {
            cell.set_symbol(ch).set_fg(color).set_bg(bg);
        }
    }
    if t.busy {
        // The moving light at the head of the trail.
        let head = if (step / 2) % 2 == 0 { "◆" } else { "◇" };
        if let Some(cell) = buf.cell_mut((r.right() - 1, r.y)) {
            cell.set_symbol(head).set_fg(lit).set_bg(bg);
        }
    }
}

fn state_text(t: &Thread) -> String {
    let secs = t.since.elapsed().as_secs();
    let clock = if secs < 60 { format!("{secs}s") } else if secs < 3600 { format!("{}m", secs / 60) } else { format!("{}h", secs / 3600) };
    if t.needs_you() {
        let extra = if t.approvals.len() > 1 { format!(" ×{}", t.approvals.len()) } else { String::new() };
        format!("needs you{extra}")
    } else if t.starting {
        "starting".into()
    } else if t.busy {
        format!("working {clock}")
    } else if t.failed {
        "failed".into()
    } else if t.unread {
        "done · unread".into()
    } else if t.tx.is_none() && t.blocks.is_empty() {
        "new".into()
    } else {
        format!("idle {clock}")
    }
}

fn draw_chat(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    if r.height == 0 {
        return;
    }
    let focus = app.focus;
    let installed = app.installed.clone();
    let Some(t) = app.threads.get_mut(focus) else {
        draw_empty(buf, r, pal, &installed);
        return;
    };
    let margin = 2u16;
    let width = r.width.saturating_sub(margin * 2).max(10);
    let hue = pal.hue(&t.meta.kind);

    // Heights of all blocks (cached renders), with spacing rules.
    let n = t.blocks.len();
    let mut heights = Vec::with_capacity(n);
    for i in 0..n {
        let gap = gap_before(&t.blocks, i);
        let h = t.lines(i, width, |b| render_block(b, width, pal, hue)).len() + gap;
        heights.push(h);
    }
    let total: usize = heights.iter().sum();
    let view = r.height as usize;
    let max_scroll = total.saturating_sub(view);
    t.scroll = t.scroll.min(max_scroll);
    let end = total - t.scroll; // exclusive line index at the bottom of the view
    let start = end.saturating_sub(view);

    // Walk blocks, drawing only those that intersect [start, end).
    let mut line_no = 0usize;
    let mut y = r.y + if total < view { (view - total) as u16 } else { 0 };
    for i in 0..n {
        let h = heights[i];
        if line_no + h <= start {
            line_no += h;
            continue;
        }
        if line_no >= end {
            break;
        }
        let gap = gap_before(&t.blocks, i);
        let lines = t.lines(i, width, |b| render_block(b, width, pal, hue));
        for k in 0..h {
            let ln = line_no + k;
            if ln < start || ln >= end {
                continue;
            }
            if k >= gap {
                buf.set_line(r.x + margin, y, &lines[k - gap], width);
            }
            y += 1;
        }
        line_no += h;
    }
    if t.scroll > 0 {
        let s = format!(" ↓ {} more · esc ", t.scroll);
        let x = r.right().saturating_sub(s.width() as u16 + 1);
        buf.set_string(x, r.bottom() - 1, s, Style::new().fg(pal.ground).bg(pal.dim));
    }
}

fn gap_before(blocks: &[Block], i: usize) -> usize {
    if i == 0 {
        return 0;
    }
    let tool = |b: &Block| matches!(b, Block::Tool { .. } | Block::Thinking(_) | Block::Notice(_));
    if tool(&blocks[i]) && tool(&blocks[i - 1]) {
        0
    } else {
        1
    }
}

fn render_block(b: &Block, width: u16, pal: &Pal, hue: Color) -> Vec<Line<'static>> {
    let w = width as usize;
    match b {
        Block::User(text) => {
            let band = mix(pal.ground, hue, 0.10);
            let st = Style::new().fg(pal.ink).bg(band);
            let mut out = Vec::new();
            for para in text.split('\n') {
                let spans = vec![Span::styled(para.to_string(), st)];
                out.extend(md::wrap(
                    &spans,
                    w.saturating_sub(1),
                    Span::styled(if out.is_empty() { "› " } else { "  " }, Style::new().fg(hue).bg(band).add_modifier(Modifier::BOLD)),
                    Span::styled("  ", st),
                ));
            }
            // Pad to a full-width band.
            for l in out.iter_mut() {
                let lw: usize = l.spans.iter().map(|s| s.content.width()).sum();
                if lw < w {
                    l.spans.push(Span::styled(" ".repeat(w - lw), st));
                }
            }
            out
        }
        Block::Assistant(text) => md::render(text, w, pal),
        Block::Thinking(text) => {
            let flat = one_line(text, 100_000);
            let room = w.saturating_sub(12);
            let shown = tail(&flat, room);
            vec![Line::from(vec![
                Span::styled("∴ thinking ", Style::new().fg(pal.dim)),
                Span::styled(shown, Style::new().fg(pal.dim).add_modifier(Modifier::ITALIC)),
            ])]
        }
        Block::Tool { title, detail, state, output, .. } => {
            let (g, c) = match state {
                ToolState::Running => ("◌", pal.beacon),
                ToolState::Ok => ("✓", pal.ok),
                ToolState::Failed => ("✕", pal.signal),
            };
            let head = format!("{title}  ");
            let room = w.saturating_sub(head.width() + 3);
            let mut out = vec![Line::from(vec![
                Span::styled(format!("{g} "), Style::new().fg(c)),
                Span::styled(head, Style::new().fg(pal.ink).add_modifier(Modifier::BOLD)),
                Span::styled(fit(detail, room), Style::new().fg(pal.dim)),
            ])];
            let keep = match state {
                ToolState::Failed => 8,
                ToolState::Ok if title == "run" || title == "bash" => 2,
                _ => 0,
            };
            let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
            for l in &lines[lines.len().saturating_sub(keep)..] {
                out.push(Line::from(vec![
                    Span::styled("  │ ", Style::new().fg(pal.haze)),
                    Span::styled(fit(l, w.saturating_sub(4)), Style::new().fg(pal.dim)),
                ]));
            }
            out
        }
        Block::Notice(text) => {
            let spans = vec![Span::styled(text.clone(), Style::new().fg(pal.dim))];
            md::wrap(&spans, w, Span::styled("— ", Style::new().fg(pal.haze)), Span::raw("  "))
        }
        Block::Error(text) => {
            let spans = vec![Span::styled(text.clone(), Style::new().fg(pal.signal))];
            md::wrap(&spans, w, Span::styled("✕ ", Style::new().fg(pal.signal).add_modifier(Modifier::BOLD)), Span::raw("  "))
        }
    }
}

fn draw_empty(buf: &mut Buffer, r: Rect, pal: &Pal, installed: &[(String, bool)]) {
    let x = r.x + 3;
    let mut y = r.y + r.height / 4;
    let big = Style::new().fg(pal.ink).add_modifier(Modifier::BOLD);
    buf.set_string(x, y, "nobody on the street yet.", big);
    y += 2;
    let mut cx = x;
    for (name, ok) in installed {
        let cmd = format!("/new {name}");
        let col = (cmd.width() as u16 + 4).max(16);
        if cx + col > r.right() {
            cx = x;
            y += 3;
        }
        if y + 1 >= r.bottom() {
            break;
        }
        buf.set_string(cx, y, &cmd, Style::new().fg(pal.ink));
        let (mark, c) = if *ok { ("installed", pal.ok) } else { ("not installed", pal.dim) };
        buf.set_string(cx, y + 1, fit(mark, col as usize - 2), Style::new().fg(c));
        cx += col;
    }
    y += 3;
    for l in [
        "add  wt  for its own git worktree, bili to route through billion-context compression,",
        "or a model name:  /new codex wt gpt-5.2   ·   /new claude opus",
        "or just type — the first installed agent picks it up.",
    ] {
        buf.set_string(x, y, fit(l, r.width.saturating_sub(4) as usize), Style::new().fg(pal.dim));
        y += 1;
    }
}

fn draw_diff(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    let View::Diff { text, scroll, cache, .. } = &mut app.view else { return };
    let w = r.width.saturating_sub(4);
    if cache.as_ref().is_none_or(|(cw, _)| *cw != w) {
        let lines = text
            .lines()
            .map(|l| {
                let style = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") {
                    Style::new().fg(pal.ink).add_modifier(Modifier::BOLD)
                } else if l.starts_with('+') {
                    Style::new().fg(pal.ok).bg(mix(pal.ground, pal.ok, 0.08))
                } else if l.starts_with('-') {
                    Style::new().fg(pal.signal).bg(mix(pal.ground, pal.signal, 0.07))
                } else if l.starts_with("@@") {
                    Style::new().fg(pal.code_fg)
                } else {
                    Style::new().fg(pal.dim)
                };
                let s = fit(&l.replace('\t', "    "), w as usize);
                let pad = (w as usize).saturating_sub(s.width());
                Line::from(Span::styled(format!("{s}{}", " ".repeat(pad)), style))
            })
            .collect();
        *cache = Some((w, lines));
    }
    let lines = &cache.as_ref().unwrap().1;
    *scroll = (*scroll).min(lines.len().saturating_sub(r.height as usize));
    for (k, l) in lines.iter().skip(*scroll).take(r.height as usize).enumerate() {
        buf.set_line(r.x + 2, r.y + k as u16, l, w);
    }
}

fn approval_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let pal = &app.pal;
    let Some(t) = app.focused() else { return vec![] };
    let Some(req) = t.approvals.front() else { return vec![] };
    let w = width as usize;
    if app.deferred {
        return vec![Line::from(vec![
            Span::styled(" ● ", Style::new().fg(pal.signal)),
            Span::styled(fit(&req.title, w.saturating_sub(26)), Style::new().fg(pal.signal)),
            Span::styled("  ctrl-g to answer", Style::new().fg(pal.dim)),
        ])];
    }
    let band = mix(pal.ground, pal.signal, 0.07);
    let head = format!("━━ {} ", req.title);
    let mut out = vec![Line::from(vec![
        Span::styled(head.clone(), Style::new().fg(pal.signal).add_modifier(Modifier::BOLD)),
        Span::styled("━".repeat(w.saturating_sub(head.width())), Style::new().fg(pal.signal)),
    ])];
    let body = Style::new().fg(pal.ink).bg(band);
    let mut detail: Vec<Line<'static>> = Vec::new();
    for l in req.detail.lines() {
        let spans = vec![Span::styled(l.to_string(), body)];
        detail.extend(md::wrap(&spans, w.saturating_sub(2), Span::styled("  ", body), Span::styled("  ", body)));
    }
    let more = detail.len().saturating_sub(8);
    for mut l in detail.into_iter().take(8) {
        let lw: usize = l.spans.iter().map(|s| s.content.width()).sum();
        l.spans.push(Span::styled(" ".repeat(w.saturating_sub(lw)), body));
        out.push(l);
    }
    if more > 0 {
        out.push(Line::styled(format!("  … {more} more lines"), Style::new().fg(pal.dim)));
    }
    let mut choices = vec![Span::raw(" ")];
    for c in &req.choices {
        choices.push(Span::styled(format!(" {} ", c.key), Style::new().fg(pal.ground).bg(pal.signal).add_modifier(Modifier::BOLD)));
        choices.push(Span::styled(format!(" {}    ", c.label), Style::new().fg(pal.ink)));
    }
    choices.push(Span::styled("esc later", Style::new().fg(pal.dim)));
    if t.approvals.len() > 1 {
        choices.push(Span::styled(format!("   +{} queued", t.approvals.len() - 1), Style::new().fg(pal.dim)));
    }
    out.push(Line::from(choices));
    out
}

fn draw_status(buf: &mut Buffer, r: Rect, app: &App, pal: &Pal) {
    buf.set_string(r.x, r.y, "─".repeat(r.width as usize), Style::new().fg(pal.haze));
    let Some(t) = app.focused() else { return };
    let mut parts = vec![t.meta.kind.name().to_string()];
    if let Some(m) = &t.meta.model {
        parts.push(m.clone());
    }
    if let Some(b) = &t.meta.branch {
        parts.push(format!("⑂ {b}"));
    }
    if t.meta.bili {
        parts.push("bili ⇣".into());
    }
    let left = format!(" {} ", parts.join(" · "));
    buf.set_string(r.x + 1, r.y, &left, Style::new().fg(pal.hue(&t.meta.kind)).bg(pal.ground));
    let right: Vec<String> = [t.usage.clone(), t.quota.clone()].into_iter().flatten().collect();
    if !right.is_empty() {
        let s = format!(" {} ", right.join(" · "));
        let x = r.right().saturating_sub(s.width() as u16 + 1);
        if x > r.x + left.width() as u16 + 2 {
            buf.set_string(x, r.y, s, Style::new().fg(pal.dim).bg(pal.ground));
        }
    }
}

/// Composer lines with a hard wrap at `w`; returns the cursor (col, row).
fn composer_lines(app: &App, w: u16) -> (Vec<Line<'static>>, (u16, u16)) {
    let pal = &app.pal;
    let w = w.max(8) as usize;
    let prompt = Style::new().fg(app.focused().map(|t| pal.hue(&t.meta.kind)).unwrap_or(pal.ink)).add_modifier(Modifier::BOLD);
    if app.input.is_empty() {
        let who = app.focused().map(|t| t.meta.kind.name().to_string()).unwrap_or_else(|| "an agent".into());
        let busy = app.focused().is_some_and(|t| t.busy);
        let ph = if busy { format!("{who} is working — type to queue the next message") } else { format!("message {who} — or /help") };
        return (
            vec![Line::from(vec![Span::styled("› ", prompt), Span::styled(ph, Style::new().fg(pal.dim))])],
            (0, 0),
        );
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut row = String::new();
    let mut col = 0usize;
    let mut cursor = (0u16, 0u16);
    let text_style = Style::new().fg(pal.ink);
    let push_row = |row: &mut String, lines: &mut Vec<Line<'static>>| {
        let p = if lines.is_empty() { "› " } else { "  " };
        lines.push(Line::from(vec![Span::styled(p, prompt), Span::styled(std::mem::take(row), text_style)]));
    };
    for (bi, ch) in app.input.char_indices() {
        if bi == app.cursor {
            cursor = (col as u16, lines.len() as u16);
        }
        if ch == '\n' {
            push_row(&mut row, &mut lines);
            col = 0;
            continue;
        }
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if col + cw > w {
            push_row(&mut row, &mut lines);
            col = 0;
        }
        row.push(ch);
        col += cw;
    }
    if app.cursor >= app.input.len() {
        if col >= w {
            push_row(&mut row, &mut lines);
            col = 0;
        }
        cursor = (col as u16, lines.len() as u16);
    }
    push_row(&mut row, &mut lines);
    (lines, cursor)
}

fn draw_hint(buf: &mut Buffer, r: Rect, app: &App, pal: &Pal) {
    let text = if let Some((s, _)) = &app.flash {
        return buf.set_string(r.x + 2, r.y, fit(s, r.width as usize - 3), Style::new().fg(pal.ink).add_modifier(Modifier::BOLD));
    } else if matches!(app.view, View::Diff { .. }) {
        "diff · /commit <msg> · /push · /pr · ctrl-d or esc back · pgup/pgdn".to_string()
    } else {
        let mut s = "enter send · alt-enter newline · tab next lane · ctrl-d diff · ctrl-c stop · /help".to_string();
        if let Some(t) = app.focused() {
            if !t.queue.is_empty() {
                s = format!("{} queued · {s}", t.queue.len());
            }
        }
        // Point at another lane that is signalling.
        if let Some(o) = app.threads.iter().enumerate().find(|(i, t)| *i != app.focus && t.needs_you()) {
            s = format!("tab → {} needs you · {s}", fit(&o.1.meta.title, 24));
        }
        s
    };
    buf.set_string(r.x + 2, r.y, fit(&text, r.width as usize - 3), Style::new().fg(pal.dim));
}

/// Truncate to `w` columns with an ellipsis.
fn fit(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut cw = 0;
    for ch in s.chars() {
        let c = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if cw + c + 1 > w {
            break;
        }
        out.push(ch);
        cw += c;
    }
    out.push('…');
    out
}

/// Keep the last `w` columns, with a leading ellipsis.
fn tail(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut cw = 0;
    for ch in chars.iter().rev() {
        let c = unicode_width::UnicodeWidthChar::width(*ch).unwrap_or(0);
        if cw + c + 1 > w {
            break;
        }
        out.push(*ch);
        cw += c;
    }
    out.reverse();
    format!("…{}", out.into_iter().collect::<String>())
}
