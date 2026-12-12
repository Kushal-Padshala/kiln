//! Terminal drawing: a welcome list, a room for each agent, and visible
//! controls for the work. The left column keeps attention and live state in
//! view; narrow windows give the conversation the available width.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Block, Hit, Thread, ToolState, View, WorkspaceTab};
use crate::menu::Folders;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crate::md;
use crate::provider::one_line;
use crate::theme::{mix, Pal};

const SIDE_W: u16 = 30;
const WIDE: u16 = 120;
/// Total width below which a panel falls back to a full-screen lane.
const PANEL_MIN: u16 = 110;
const SPIN: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let pal = app.pal.clone();
    {
        let buf = f.buffer_mut();
        buf.set_style(area, Style::new().bg(pal.ground).fg(pal.ink));
    }
    if area.height < 8 || area.width < 30 {
        f.buffer_mut().set_string(area.x, area.y, "kiln needs a bigger window", Style::new().fg(pal.ink));
        return;
    }
    app.tick_look();
    app.panes.clear();
    app.rooms.clear();
    app.side_list = None;
    app.diff_list = None;
    app.explorer.tree_area = None;
    app.explorer.preview_area = None;
    app.video_area = None;
    app.hits.clear();
    app.sel_regions.clear();
    app.todo_caret = None;
    if let Some(sf) = &mut app.side_file {
        sf.caret = None;
        sf.area = None;
    }

    app.menu_rows.clear();
    if app.welcome {
        if area.height < 16 {
            put(f.buffer_mut(), area, "Enlarge to 30 × 16 for setup", Style::new().fg(pal.ink));
            return;
        }
        draw_welcome(f.buffer_mut(), area, app, &pal);
        // The entrance: the kiln fires centre stage, then settles into its
        // emblem while the welcome fades in around it.
        let t = app.entrance_t();
        let settle = crate::pix::ease((t - crate::entrance::SETTLE_AT + 0.1) / (crate::entrance::DURATION - crate::entrance::SETTLE_AT));
        if settle < 1.0 {
            fade_cells(f.buffer_mut(), area, pal.ground, settle);
        }
        if let Some(scene) = app.scene_paint(None) {
            if app.connection.is_none() {
                // Composer first: the sky fills the screen, the card is glass.
                let blend = scene.from.map(|from| (from, scene.mix));
                crate::scene::paint_prose(f.buffer_mut(), area, &pal, scene.look, 0.62, area, None, blend, |_, _| settle * scene.strength);
                let g = app.glass.clone();
                glass(f.buffer_mut(), &g, &pal, 0.78 * settle);
            } else {
                paint_welcome(f.buffer_mut(), area, scene.look, &pal, settle * scene.strength, scene.from.map(|from| (from, scene.mix)), app.emblem);
            }
        }
        draw_kiln(f.buffer_mut(), area, app, &pal, t, settle);
        if !app.sel_moved && let Some(button) = app.hovered_control() {
            let progress = (app.hover_since.elapsed().as_secs_f32()/0.18).min(1.0);
            for y in button.top()..button.bottom() {
                for x in button.left()..button.right() {
                    if let Some(cell) = f.buffer_mut().cell_mut((x,y)) {
                        cell.set_bg(mix(cell.bg,pal.ink,progress*0.12));
                        cell.modifier.insert(Modifier::BOLD);
                    }
                }
            }
        }
        if app.secret_for.is_some() {
            draw_secret(f, area, app, &pal);
        }
        draw_update_overlay(f.buffer_mut(), area, app, &pal);
        present(f, app, area);
        if !crate::theme::truecolor() { downsample(f.buffer_mut(), area); }
        return;
    }
    app.resolve_diff_jump();
    let workspace = match app.workspace_tab() {
        Some(WorkspaceTab::GitGraph) => Some(Body::GitGraph),
        Some(WorkspaceTab::Changes) => Some(Body::Diff),
        Some(WorkspaceTab::Files) => Some(Body::Files),
        Some(WorkspaceTab::File) => Some(Body::File),
        _ => None,
    };
    let wide = area.width >= WIDE;
    // Two columns need room for two readable transcripts.
    let two = area.width >= PANEL_MIN && !app.threads.is_empty() && workspace.is_none();
    let panel = if two { app.panel() } else { None };
    let side_view = two && !matches!(app.view, View::Chat);
    let mut main = area;
    let mut inline_cards = false;
    if app.side_hidden && !app.threads.is_empty() {
        // Folded away: a slim rail keeps one mark per room and the way back.
        let side = Rect::new(area.x, area.y, 4, area.height);
        draw_rail(f.buffer_mut(), side, app, &pal);
        main = Rect::new(area.x + 4, area.y, area.width - 4, area.height);
    } else if wide && ((panel.is_none() && !side_view) || area.width >= 160) {
        let cw = (area.width / 5).clamp(SIDE_W, 34);
        let side = Rect::new(area.x, area.y, cw, area.height);
        draw_side(f.buffer_mut(), side, app, &pal);
        main = Rect::new(area.x + cw, area.y, area.width - cw, area.height);
    } else if !app.threads.is_empty() || !app.folders.is_empty() {
        draw_strip(f.buffer_mut(), Rect::new(area.x, area.y, area.width, 1), app, &pal);
        main = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
        inline_cards = area.height >= 20 && matches!(app.view, View::Chat);
    }
    if !app.threads.is_empty() {
        draw_workspace_tabs(f.buffer_mut(), Rect::new(main.x, main.y, main.width, 1), app, &pal);
        main.y += 1;
        main.height -= 1;
    }
    // No sidebar: the newest card sits above the room.
    if inline_cards {
        let cw = main.width.saturating_sub(4).min(64);
        let r = Rect::new(main.x + (main.width - cw) / 2, main.y + 1, cw, (main.height / 2).min(12));
        let end = draw_cards(f.buffer_mut(), r, app, &pal, pal.ground);
        if end > r.y {
            main = Rect::new(main.x, end, main.width, main.bottom().saturating_sub(end));
        }
    }
    let toolbar_rows = u16::from(matches!(app.view, View::Chat) && app.threads.is_empty());
    let hint = Rect::new(main.x, main.bottom()-toolbar_rows, main.width, toolbar_rows);
    let attention = app.threads.iter().enumerate().find(|(i,t)| (workspace.is_some() || *i != app.focus) && t.needs_you());
    let notice = app.flash.as_ref().map(|(s,_)| (s.clone(), None))
        .or_else(|| attention.map(|(i,t)| (format!("{} needs you →", t.meta.title), Some(i))));
    let notice_rows = u16::from(notice.is_some() && main.height >= 12);
    if let Some((label, room)) = notice.filter(|_| notice_rows > 0) {
        let line = Rect::new(main.x, main.y, main.width, 1);
        f.buffer_mut().set_string(line.x + 1, line.y, fit(&label, line.width as usize - 2), Style::new().fg(pal.signal));
        if let Some(i) = room {
            app.hits.push((line, if workspace.is_some() { Hit::ChatFocus(i) } else { Hit::Focus(i) }));
        }
    }
    let mut work = Rect::new(main.x, main.y + notice_rows, main.width, main.height - toolbar_rows - notice_rows);

    // A dedicated run sheet makes live state visible alongside the conversation.
    // A user-opened split always has priority over this summary.
    app.sheet_clock = app.focused().is_some_and(|_| !app.threads[app.root_of(app.focus)].procs.is_empty());
    if app.focused().is_some() {
        // First look at a room this session: ask git once what it has changed.
        let r = app.root_of(app.focus);
        if !app.threads[r].rail_seen {
            app.threads[r].rail_seen = true;
            app.scan_touched(r);
            let id = app.threads[r].meta.id;
            app.refresh_live(id);
        }
    }
    if area.width >= 134 && work.height >= 16 && matches!(app.view, View::Chat)
        && !app.launcher && panel.is_none() && app.focused().is_some() && !app.sheet_hidden && sheet_has_work(app) {
        let width = compact_panel_width(work.width);
        let rail = Rect::new(work.right() - width, work.y, width, work.height);
        work.width -= width;
        draw_run_sheet(f.buffer_mut(), rail, app, &pal);
    }
    let mut cursor = None;
    if let Some(body) = workspace {
        column(f, work, app, &pal, None, body, false);
    } else if panel.is_some() || side_view {
        // The room on the left, the panel on the right; sides never swap.
        let lw = (u32::from(work.width) * u32::from(app.split_percent) / 100) as u16;
        let a = Rect::new(work.x, work.y, lw, work.height);
        let b = Rect::new(work.x + lw + 1, work.y, work.width - lw - 1, work.height);
        for y in work.top()..work.bottom() {
            f.buffer_mut().set_string(work.x + lw, y, "│", Style::new().fg(pal.haze).bg(pal.ground));
        }
        app.hits.push((Rect::new(work.x + lw, work.y, 1, work.height), Hit::ResizePane {
            x: work.x, width: work.width,
        }));
        if work.height > 4 {
            f.buffer_mut().set_string(work.x+lw,work.y+work.height/2,"↔",Style::new().fg(pal.beacon));
        }
        let left = if side_view { app.focus } else { panel.map_or(app.focus, |p| p.0) };
        // The side panel's tab strip: what's open, + for the Open list, × to close.
        let b = if b.height > 6 {
            draw_dock_tabs(f.buffer_mut(), Rect::new(b.x, b.y, b.width, 1), app, &pal, side_view, panel.and_then(|p| p.1));
            Rect::new(b.x, b.y + 1, b.width, b.height - 1)
        } else {
            b
        };
        let lbody = if panel.is_some() { Body::Room(left, Tabs::Chip) } else { Body::Room(left, Tabs::Lanes) };
        cursor = column(f, a, app, &pal, Some(Some(left)), lbody, true);
        let right = match (side_view, panel.and_then(|p| p.1)) {
            (true, _) if matches!(app.view, View::Todo { .. }) => column(f, b, app, &pal, None, Body::Todo, true),
            (true, _) if matches!(app.view, View::Docs { .. }) => column(f, b, app, &pal, None, Body::Docs, true),
            (true, _) if matches!(app.view, View::File) => column(f, b, app, &pal, None, Body::File, true),
            (true, _) if matches!(app.view, View::Worktrees { .. }) => column(f, b, app, &pal, None, Body::Worktrees, true),
            (true, _) => column(f, b, app, &pal, None, Body::Usage, true),
            (false, Some(j)) => column(f, b, app, &pal, Some(Some(j)), Body::Room(j, Tabs::Panel), true),
            (false, None) => column(f, b, app, &pal, None, Body::Launcher(left), true),
        };
        cursor = cursor.or(right);
    } else if app.launcher && !app.threads.is_empty() {
        let root = app.root_of(app.focus);
        column(f, work, app, &pal, None, Body::Launcher(root), false);
    } else {
        let body = match app.view {
            View::Files => Body::Files,
            View::File => Body::File,
            View::Usage { .. } => Body::Usage,
            View::Todo { .. } => Body::Todo,
            View::Docs { .. } => Body::Docs,
            View::Worktrees { .. } => Body::Worktrees,
            View::GitGraph(_) => Body::GitGraph,
            _ if app.threads.is_empty() => Body::Empty,
            View::Chat => Body::Room(app.focus, Tabs::Lanes),
            View::Diff { .. } => Body::Diff,
        };
        let stack = if app.threads.is_empty() { None } else { Some(app.focus) };
        cursor = column(f, work, app, &pal, Some(stack), body, false);
    }
    if toolbar_rows > 0 {
        let buf = f.buffer_mut();
        let hh = draw_hint(buf, hint, app, &pal, false);
        app.hits.extend(hh);
    }
    if let Some(mut menu) = app.menu.take() {
        if menu.kind == crate::menu::Kind::Search {
            app.ensure_search_fresh(&menu.query);
        }
        let data = app.menu_data(&menu);
        app.menu_rows = crate::menu::draw(f.buffer_mut(), area, area.bottom(), &mut menu, &data, &pal);
        app.menu = Some(menu);
    }
    if !app.sel_moved && let Some(button) = app.hovered_control() {
        let progress = (app.hover_since.elapsed().as_secs_f32()/0.18).min(1.0);
        // Sky half-blocks under a highlight would turn into bright bars: flatten them first.
        flatten_sky(f.buffer_mut(), button);
        if app.menu.is_some() {
            f.buffer_mut().set_style(button, Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED));
        } else {
            f.buffer_mut().set_style(button, Style::new().fg(pal.ink).bg(mix(pal.wall,pal.beacon,progress*0.24)).add_modifier(Modifier::BOLD));
        }
    }
    if app.image_popup.is_none()
        && app.video.is_none()
        && let Some(c) = cursor
    {
        f.set_cursor_position(c);
    }
    if app.room_menu.is_some() {
        draw_room_menu(f.buffer_mut(), area, app, &pal);
    }
    if app.file_menu.is_some() {
        draw_file_menu(f.buffer_mut(), area, app, &pal);
    }
    if app.branches_dropdown.is_some() {
        draw_branches_dropdown(f.buffer_mut(), area, app, &pal);
    }
    if app.branch_menu.is_some() {
        if let Some(c) = draw_branch_menu(f.buffer_mut(), area, app, &pal) {
            f.set_cursor_position(c);
        }
    }
    if app.rekindling() {
        draw_rekindle(f.buffer_mut(), area, &pal, app.rekindle_t());
    }
    draw_video(f.buffer_mut(), area, app, &pal);
    draw_image_popup(f.buffer_mut(), area, app, &pal);
    draw_update_overlay(f.buffer_mut(), area, app, &pal);
    if app.secret_for.is_some() {
        draw_secret(f, area, app, &pal);
    }
    if let Some(d) = app.doc_drag.as_ref().filter(|d| d.moved) {
        // The document follows the pointer; the message box lights up as the target.
        let name = d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let over = app.hits.iter().rev().find(|(r, _)| r.contains(ratatui::layout::Position::new(d.at.0, d.at.1))).map(|p| p.1.clone());
        let on_target = matches!(over, Some(Hit::Composer { .. }));
        for (r, h) in &app.hits {
            if matches!(h, Hit::Composer { .. }) {
                f.buffer_mut().set_style(*r, Style::new().bg(mix(pal.wall, pal.beacon, if on_target { 0.35 } else { 0.15 })));
            }
        }
        let chip = format!(" {} {} ", attach_icon(&name), fit(&name, 28));
        let hint = if on_target { " release to attach " } else { " drop on the message box " };
        let w = (chip.width() + hint.width()) as u16;
        let x = d.at.0.saturating_add(1).min(area.right().saturating_sub(w));
        let y = d.at.1.saturating_add(1).min(area.bottom().saturating_sub(1));
        let buf = f.buffer_mut();
        buf.set_string(x, y, &chip, Style::new().fg(pal.on_light).bg(pal.beacon).add_modifier(Modifier::BOLD));
        buf.set_string(x + chip.width() as u16, y, hint, Style::new().fg(pal.ink).bg(pal.wall));
    }
    present(f, app, area);
    if !crate::theme::truecolor() {
        downsample(f.buffer_mut(), area);
    }
}

fn compact_panel_width(width: u16) -> u16 {
    (width / 4).clamp(26, 34)
}

fn draw_workspace_tabs(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    let active = app.workspace_tab();
    let rail = Style::new().bg(mix(pal.ground, pal.wall, 0.60)).fg(pal.dim);
    buf.set_style(r, rail);
    let icons = r.width >= 45;
    let padding = r.width >= 36;
    let mut x = r.x + u16::from(icons);
    for tab in WorkspaceTab::ALL {
        let (icon, name) = match tab {
            WorkspaceTab::Chat => ("◉", "Chat"),
            WorkspaceTab::GitGraph => ("⎇", if r.width < 28 { "Graph" } else { "Git Graph" }),
            WorkspaceTab::Changes => ("Δ", "Changes"),
            WorkspaceTab::Files => ("▤", "Files"),
            WorkspaceTab::File => ("▤", "File"),
        };
        let label = if icons { format!(" {icon} {name} ") }
            else if padding { format!(" {name} ") }
            else { name.to_string() };
        let style = if active == Some(tab) {
            Style::new().bg(mix(pal.wall, pal.beacon, 0.18)).fg(pal.ink)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            rail
        };
        let w = label.width() as u16;
        buf.set_string(x, r.y, label, style);
        app.hits.push((Rect::new(x, r.y, w, 1), Hit::WorkspaceTab(tab)));
        x += w + 1;
    }
    if let Some(sf) = &app.side_file
        && x + 10 < r.right()
    {
        let fname = sf.path.file_name().and_then(|n| n.to_str()).unwrap_or("File");
        let shown = fit(fname, (r.right().saturating_sub(x) as usize).saturating_sub(8).min(20));
        let label = if icons { format!(" ▤ {shown} ") } else { format!(" {shown} ") };
        let style = if active == Some(WorkspaceTab::File) {
            Style::new().bg(mix(pal.wall, pal.beacon, 0.18)).fg(pal.ink)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            rail.fg(pal.ink)
        };
        let w = label.width() as u16;
        buf.set_string(x, r.y, label, style);
        app.hits.push((Rect::new(x, r.y, w, 1), Hit::WorkspaceTab(WorkspaceTab::File)));
        x += w;
        if x + 3 < r.right() {
            buf.set_string(x, r.y, " × ", style.fg(pal.dim));
            app.hits.push((Rect::new(x, r.y, 3, 1), Hit::FileSideClose));
            x += 4;
        }
    }
    if !app.threads.is_empty() {
        let i = app.focus.min(app.threads.len() - 1);
        let cwd = app.threads[i].meta.cwd.clone();
        let lane_none = app.threads[i].meta.lane.is_none();
        let drive_none = app.threads[app.root_of(i)].meta.drive.is_none();
        let project = app.project_for(&cwd);
        let open = app.todo_open(&project);
        let ringing = app.ringing.iter().any(|id| app.todos.iter().any(|td| td.id == *id && td.project == project));
        let run = |cmd: &str| Hit::Run(cmd.into());
        let todo_lbl = if open > 0 { format!("Todo ({open})") } else { "Todo".to_string() };
        let panel_lbl = if app.split.is_some() || app.launcher { "Close panel" } else { "Details" };
        let mut actions: Vec<(String, Hit)> = Vec::new();
        if lane_none {
            actions.extend([("Side chat".into(), run("side")), ("Fork".into(), run("fork"))]);
            if drive_none {
                actions.extend([("Loop".into(), Hit::Type("/loop ".into())), ("Goal".into(), Hit::Type("/goal ".into()))]);
            }
        }
        actions.push((todo_lbl, run("todo")));
        if app.sheet_hidden && matches!(app.view, View::Chat) && !app.launcher && app.split.is_none() && sheet_has_work(app) {
            actions.push(("Activity".into(), Hit::RunSheet));
        }
        actions.push((panel_lbl.into(), Hit::Key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL))));
        let gap = if r.width >= 96 { 2 } else { 1 };
        let mut rx = r.right().saturating_sub(1);
        for (label, hit) in actions.into_iter().rev() {
            let w = label.width() as u16;
            if rx < x + w + 1 {
                break;
            }
            rx -= w;
            let on = match &hit {
                Hit::Run(cmd) if cmd == "todo" => matches!(app.view, View::Todo { .. }),
                Hit::Key(k) if k.code == KeyCode::Char('\\') => app.split.is_some() || app.launcher,
                _ => false,
            };
            let st = if ringing && matches!(&hit, Hit::Run(cmd) if cmd == "todo") {
                rail.fg(pal.signal).add_modifier(Modifier::BOLD)
            } else if on {
                rail.fg(pal.beacon).add_modifier(Modifier::BOLD)
            } else {
                rail.fg(mix(pal.dim, pal.ink, 0.7))
            };
            buf.set_string(rx, r.y, label, st);
            app.hits.push((Rect::new(rx, r.y, w, 1), hit));
            rx = rx.saturating_sub(gap);
        }
    }
}

/// The hidden key field: a small sheet over whatever is on screen. Shows only a
/// count of dots; the key itself is never drawn.
fn draw_secret(f: &mut Frame, area: Rect, app: &mut App, pal: &Pal) {
    let Some(svc) = app.secret_for else { return };
    let (what, where_) = crate::integrations::key_prompt(svc);
    let title = if svc == "linear" { "Connect Linear" } else { "Connect Slack" };
    let w = area.width.saturating_sub(4).min(62);
    let h = 9u16.min(area.height);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 3;
    let buf = f.buffer_mut();
    let sheet = Style::new().bg(pal.wall).fg(pal.ink);
    let r = Rect::new(x, y, w, h);
    for yy in r.top()..r.bottom() {
        for xx in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((xx, yy)) { c.reset(); c.set_style(sheet); }
        }
    }
    let hue = pal.beacon;
    buf.set_string(x, y, "━".repeat(w as usize), Style::new().fg(hue).bg(pal.wall));
    let inner = w.saturating_sub(4);
    let line = |buf: &mut Buffer, dy: u16, s: &str, st: Style| put(buf, Rect::new(x + 2, y + dy, inner, 1), s, st);
    line(buf, 1, title, sheet.add_modifier(Modifier::BOLD));
    line(buf, 2, &format!("Paste your {what}."), sheet.fg(pal.dim));
    // The field: dots only, capped so a long token doesn't run off the sheet.
    let field = Rect::new(x + 2, y + 4, inner, 1);
    buf.set_style(field, Style::new().bg(pal.ground).fg(pal.ink));
    let n = app.secret_buf.chars().count();
    let dots = "•".repeat(n.min(inner.saturating_sub(6) as usize));
    let shown = if n == 0 { "paste or type…".to_string() } else { dots };
    buf.set_string(x + 3, y + 4, "› ", Style::new().fg(hue).bg(pal.ground).add_modifier(Modifier::BOLD));
    buf.set_string(x + 5, y + 4, &shown, Style::new().fg(if n == 0 { pal.dim } else { pal.ink }).bg(pal.ground));
    let cx = (x + 5 + if n == 0 { 0 } else { shown.chars().count() as u16 }).min(field.right().saturating_sub(1));
    f.set_cursor_position((cx, y + 4));
    let buf = f.buffer_mut();
    line(buf, 5, &format!("Find it in {where_}"), sheet.fg(pal.dim));
    line(buf, 6, "Saved in your macOS keychain. Agents never see it.", sheet.fg(pal.dim));
    let keys = "enter connect · esc cancel";
    line(buf, 7, keys, sheet.fg(pal.dim));
    let _ = app;
}

/// Remember the frame's text, then mark a drag selection. The todo box caret wins over the composer.
fn present(f: &mut Frame, app: &mut App, area: Rect) {
    snapshot_screen(f.buffer_mut(), area, app);
    paint_selection(f.buffer_mut(), app);
    if app.todo_box {
        if let Some(c) = app.todo_caret {
            f.set_cursor_position(c);
        }
    } else if matches!(app.view, View::File)
        && let Some(c) = app.side_file.as_ref().and_then(|sf| sf.caret)
    {
        f.set_cursor_position(c);
    }
}

fn snapshot_screen(buf: &Buffer, area: Rect, app: &mut App) {
    let h = area.bottom() as usize;
    let mut rows = vec![String::new(); h];
    for y in area.y..area.bottom() {
        let mut s = " ".repeat(area.x as usize);
        let mut x = area.x;
        while x < area.right() {
            let Some(cell) = buf.cell((x, y)) else { break };
            let sym = cell.symbol();
            if sym.is_empty() {
                x += 1;
                continue;
            }
            if sym.starts_with('\u{10EEEE}') {
                s.push(' ');
                x = x.saturating_add(1);
                continue;
            }
            let w = UnicodeWidthStr::width(sym).max(1) as u16;
            s.push_str(sym);
            x = x.saturating_add(w);
        }
        if (y as usize) < rows.len() {
            rows[y as usize] = s;
        }
    }
    app.screen = rows;
}

fn paint_selection(buf: &mut Buffer, app: &App) {
    let (Some(a), Some(b)) = (app.sel_anchor, app.sel_at) else { return };
    let bounds = app.sel_bounds.map(|r| r.intersection(buf.area)).or(Some(buf.area));
    let Some((start, end, left, right)) = crate::app::selection_range(a, b, bounds) else { return };
    for y in start.1..=end.1 {
        let from = if y == start.1 { start.0 } else { left };
        let to = if y == end.1 { end.0 } else { right };
        for x in from..=to {
            if let Some(cell) = buf.cell_mut((x, y)) {
                mark_selected(cell);
            }
        }
    }
}

/// A warm plate behind real text. The sky is half-blocks and braille; reverse
/// video swaps those into a white slab, so a drag only veils the clouds.
fn mark_selected(cell: &mut ratatui::buffer::Cell) {
    const PLATE: Color = Color::Rgb(0x3A, 0x2A, 0x1C);
    const INK: Color = Color::Rgb(0xF3, 0xE6, 0xD4);
    cell.modifier = cell.modifier.difference(Modifier::REVERSED);
    let (fg, bg) = (cell.fg, cell.bg);
    if landscape_cell(cell.symbol()) {
        cell.set_fg(mix(fg, PLATE, 0.28)).set_bg(mix(bg, PLATE, 0.28));
    } else {
        cell.set_bg(mix(bg, PLATE, 0.82)).set_fg(INK);
    }
}

fn landscape_cell(sym: &str) -> bool {
    let mut chars = sym.chars();
    let Some(ch) = chars.next() else { return false };
    if chars.next().is_some() {
        return false;
    }
    matches!(ch, '▀' | '▄' | '█' | '▌' | '▐' | '▖'..='▟' | '⡇' | '⡆' | '⠉' | '⠒')
        || ('⠀'..='⣿').contains(&ch)
}

/// Map 24-bit colours to the 256 palette for terminals without truecolor.
fn downsample(buf: &mut Buffer, area: Rect) {
    let map = |c: Color| match c {
        Color::Rgb(r, g, b) => Color::Indexed(crate::theme::to_256(r, g, b)),
        c => c,
    };
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                let (fg, bg) = (map(cell.fg), map(cell.bg));
                cell.set_fg(fg).set_bg(bg);
            }
        }
    }
}

// ───────────────────────────── windows ─────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Light {
    Dark,
    Glow,
    Lit(f32),
    Hot(bool),
    Ember,
}

fn light(t: &Thread, app: &App) -> Light {
    if t.needs_you() {
        Light::Hot((app.step() / 3) % 2 == 0)
    } else if t.failed {
        Light::Ember
    } else if t.busy || t.starting {
        let b = app.bucket();
        let e: f32 = (0..4).map(|a| t.trail.at(b, a)).sum();
        Light::Lit(((1.0 + e).ln() / 50f32.ln()).clamp(0.0, 1.0))
    } else if t.unread {
        Light::Glow
    } else {
        Light::Dark
    }
}

/// A room's state as one coloured glyph on its own background: a turning
/// spinner while it works, a pulsing ! when it needs you, ✕ failed, ● unread.
fn state_mark(t: &crate::app::Thread, step: u64, pal: &Pal, base: Style) -> (&'static str, Style) {
    if t.needs_you() {
        let on = step % 8 < 5;
        ("!", base.fg(if on { pal.signal } else { pal.beacon }).add_modifier(Modifier::BOLD))
    } else if t.busy || t.starting {
        (SPIN[(step % 8) as usize], base.fg(pal.beacon))
    } else if t.failed {
        ("✕", base.fg(pal.ember))
    } else if t.unread {
        ("●", base.fg(pal.glow))
    } else {
        ("·", base.fg(pal.haze))
    }
}

/// Window colours: (background, text) for a light level.
fn window(pal: &Pal, l: Light) -> (Color, Color) {
    match l {
        Light::Dark => (pal.wall, pal.dim),
        Light::Glow => (pal.glow, pal.ink),
        Light::Lit(e) => (mix(mix(pal.wall, pal.beacon, 0.72), pal.beacon, e), pal.on_light),
        Light::Hot(true) => (pal.signal, pal.on_light),
        Light::Hot(false) => (mix(pal.wall, pal.signal, 0.45), pal.on_light),
        Light::Ember => (pal.ember, pal.signal_text()),
    }
}

impl Pal {
    fn signal_text(&self) -> Color {
        mix(self.ink, self.signal, 0.5)
    }
}

/// Words to lines of at most `w` columns (long words are cut).
fn words(s: &str, w: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let word = fit(word, w);
        if !cur.is_empty() && cur.width() + 1 + word.width() > w {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Open cards as a stack: who asks and when, the question, the facts, what they'd
/// do, and the four answers as buttons. Returns the row below the stack.
fn draw_cards(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal, side: Color) -> u16 {
    let now = crate::todo::now();
    let open: Vec<usize> = (0..app.cards.len()).filter(|&k| app.cards[k].open(now)).collect();
    if open.is_empty() || r.height < 6 || r.width < 20 {
        return r.y;
    }
    let w = r.width as usize;
    let card_bg = pal.wall;
    let base = Style::new().bg(card_bg).fg(pal.ink);
    let mut y = r.y;
    let head = Style::new().bg(side).fg(pal.dim);
    buf.set_string(r.x, y, "FOR YOU", head);
    let n = format!("{}", open.len());
    buf.set_string(r.x + 8, y, n, Style::new().bg(side).fg(pal.signal).add_modifier(Modifier::BOLD));
    y += 1;
    let mut shown = 0;
    for &k in &open {
        let c = app.cards[k].clone();
        let (who, kind) = app
            .threads
            .iter()
            .find(|t| t.meta.id == c.room)
            .map(|t| (t.meta.title.trim_start_matches("⟳ ").to_string(), Some(t.meta.kind.clone())))
            .unwrap_or_else(|| ("agent".into(), None));
        let q = words(&c.question, w - 2);
        let q = &q[..q.len().min(3)];
        let facts: Vec<String> = c.bullets.iter().take(4).map(|b| fit(&format!("· {b}"), w - 2)).collect();
        let rec = (!c.recommend.trim().is_empty()).then(|| fit(&format!("→ {}", c.recommend.trim()), w - 2));
        let h = 1 + q.len() + facts.len() + usize::from(rec.is_some()) + 2 + 1;
        if y as usize + h > r.bottom() as usize {
            break;
        }
        let top = y;
        buf.set_style(Rect::new(r.x, y, r.width, h as u16 - 1), base);
        // Who and when, clickable to open their room.
        let age = clock((now - c.at).max(0) as u64);
        let mark = kind.as_ref().map_or("◦", |k| agent_mark(k, false, 0));
        let who = fit(&format!("{mark} {who}"), w.saturating_sub(age.width() + 3));
        buf.set_string(r.x + 1, y, &who, base.fg(pal.dim));
        buf.set_string(r.x + r.width - 1 - age.width() as u16, y, &age, base.fg(pal.haze));
        app.hits.push((Rect::new(r.x, y, r.width, 1), Hit::Card(c.id, "open")));
        y += 1;
        for l in q {
            buf.set_string(r.x + 1, y, l, base.fg(pal.ink).add_modifier(Modifier::BOLD));
            y += 1;
        }
        for f in &facts {
            buf.set_string(r.x + 1, y, f, base.fg(pal.dim));
            y += 1;
        }
        if let Some(rec) = &rec {
            buf.set_string(r.x + 1, y, rec, base.fg(pal.glow));
            y += 1;
        }
        y += 1;
        // The four answers, spread across the card: no and reply on the left, later and yes on the right.
        let replying = app.replying == Some(c.id);
        let btns: [(&str, &'static str); 4] = [("← no", "no"), ("↑ reply", "reply"), ("↓ later", "later"), ("yes →", "yes")];
        let total: usize = btns.iter().map(|b| b.0.width()).sum();
        // Tight cards lose the side padding before the buttons touch.
        let pad = usize::from(w >= total + 3 + 2);
        let gap = (w.saturating_sub(2 * pad + total) / 3).max(1);
        let mut bx = r.x + pad as u16;
        for (i, (lbl, what)) in btns.iter().enumerate() {
            let st = match *what {
                "yes" => base.fg(pal.ok).add_modifier(Modifier::BOLD),
                "reply" if replying => base.fg(pal.signal).add_modifier(Modifier::BOLD),
                "no" => base.fg(pal.ink),
                _ => base.fg(pal.dim),
            };
            let bw = lbl.width() as u16;
            let at = if i == 3 { (r.x + r.width - pad as u16 - bw).max(bx) } else { bx };
            buf.set_string(at, y, lbl, st);
            app.hits.push((Rect::new(at, y, bw, 1), Hit::Card(c.id, what)));
            bx = at + bw + gap as u16;
        }
        y += 1;
        let _ = top;
        y += 1; // a breath between cards
        shown += 1;
        if shown == 2 {
            break;
        }
    }
    if open.len() > shown && y < r.bottom() {
        let more = format!("+{} more", open.len() - shown);
        buf.set_string(r.x, y, more, Style::new().bg(side).fg(pal.dim));
        y += 1;
    }
    y + 1
}

fn clock(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

// ───────────────────────────── the sidebar ─────────────────────────────

/// Where a room sits in the sidebar: what needs you first, then what is working.
fn shelf(app: &App, i: usize) -> usize {
    let t = &app.threads[i];
    let lanes = app.lanes(t.meta.id);
    let in_folder = app.folders.iter().any(|f| Some(f.id) == t.meta.folder);
    if t.needs_you() || lanes.iter().any(|&j| app.threads[j].needs_you()) {
        0
    } else if in_folder && t.meta.standing.is_none() {
        4
    } else if t.busy || t.starting || app.comparisons.contains_key(&t.meta.id) || lanes.iter().any(|&j| app.threads[j].busy) {
        1
    } else if t.unread || t.failed {
        2
    } else if t.meta.standing.is_some() {
        3
    } else {
        4
    }
}

enum SideRow {
    Shelf(usize, usize),
    Folder(usize),
    Room(usize, bool),
}

/// The left column at ≥120 columns: a button to start a room, then every room on
/// shelves (Needs you, Working, Done, Rooms), then buttons for what is everywhere.
fn draw_side(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    app.sel_regions.push(Rect::new(r.x, r.y, r.width.saturating_sub(1), r.height));
    let side = mix(pal.ground, pal.wall, 0.45);
    let base = Style::new().bg(side).fg(pal.ink);
    buf.set_style(Rect::new(r.x, r.y, r.width - 1, r.height), base);
    for y in r.top()..r.bottom() {
        buf.set_string(r.right() - 1, y, "│", Style::new().fg(pal.haze).bg(pal.ground));
    }
    let w = r.width - 1;
    let x = r.x + 1;
    let inner = w.saturating_sub(2) as usize;
    let mut y = r.y + 1;
    // Masthead: the word, and a quiet "+ New" that never competes with heat.
    buf.set_string(x, y, "kiln", base.fg(pal.ink).add_modifier(Modifier::BOLD));
    let new_lbl = if app.new_open { " × close " } else { " + new " };
    let nw = new_lbl.width() as u16;
    let button = Rect::new(r.x + w - nw - 1, y, nw, 1);
    buf.set_string(button.x, y, new_lbl, Style::new().bg(pal.wall).fg(pal.ink).add_modifier(Modifier::BOLD));
    app.hits.push((button, Hit::NewMenu));
    // Fold the sidebar away (⌘B).
    if button.x > x + 8 {
        let fold = Rect::new(button.x - 3, y, 2, 1);
        buf.set_string(fold.x, y, "«", base.fg(pal.dim));
        app.hits.push((fold, Hit::Sidebar));
    }
    y += 2;
    // Where you are: the project by name, its branch beside it.
    let cwd = app.focused().map(|t| t.meta.cwd.clone()).unwrap_or_else(|| app.cwd.clone());
    let name = cwd.file_name().and_then(|n| n.to_str()).unwrap_or("~").to_string();
    let branch = app.focused().and_then(|t| t.meta.branch.clone());
    let folder_x = r.x + w - 10;
    let project_w = folder_x.saturating_sub(x + 1) as usize;
    buf.set_string(x, y, fit(&name, project_w), base.fg(pal.ink).add_modifier(Modifier::BOLD));
    if let Some(b) = branch {
        let used = name.width().min(project_w) + 2;
        if used + 4 < project_w {
            buf.set_string(x + used as u16, y, fit(&format!("⑂ {b}"), project_w - used), base.fg(pal.dim));
        }
    }
    buf.set_string(folder_x, y, " + folder ", base.bg(pal.wall).fg(pal.ink));
    app.hits.push((Rect::new(folder_x, y, 10, 1), Hit::Folders(Folders::New)));
    y += 2;
    if app.new_open {
        // One button per agent; the first ready one is what typing would start.
        buf.set_string(x, y, "START A ROOM WITH", base.fg(pal.dim));
        y += 1;
        let agents: Vec<(String, bool)> = app.installed.clone();
        for (name, ok) in agents {
            if y + 2 >= r.bottom() {
                break;
            }
            let st = if ok { base.fg(pal.ink) } else { base.fg(pal.haze) };
            let lbl = format!(" ▸ {name}");
            buf.set_string(x, y, format!("{:<inner$}", lbl), st);
            if !ok {
                buf.set_string(x + inner as u16 - 13, y, "not installed", base.fg(pal.haze));
            } else {
                app.hits.push((Rect::new(x, y, inner as u16, 1), Hit::Run(format!("new {name}"))));
            }
            y += 1;
        }
        y += 1;
        for (lbl, cmd) in [(" ▸ in a new git worktree", "new wt"), (" ↧ import a session", "import")] {
            if y + 2 < r.bottom() {
                buf.set_string(x, y, lbl, base.fg(pal.dim));
                app.hits.push((Rect::new(x, y, inner as u16, 1), Hit::Run(cmd.into())));
                y += 1;
            }
        }
        if y + 2 < r.bottom() {
            buf.set_string(x, y, " ⟳ a standing agent", base.fg(pal.dim));
            app.hits.push((Rect::new(x, y, inner as u16, 1), Hit::Type("/agent every 30m ".into())));
            y += 1;
        }
        y += 1;
    }

    // Cards: decisions agents brought you, above everything else.
    y = draw_cards(buf, Rect::new(x, y, inner as u16, r.bottom().saturating_sub(y + 8)), app, pal, side);

    let now = crate::app::unix_now();
    // Rooms by shelf.
    let tops = app.top();
    let mut order: Vec<(usize, usize)> = tops.iter().map(|&i| (shelf(app, i), i)).collect();
    order.sort_by_key(|&(s, i)| (s, std::cmp::Reverse(app.threads[i].updated), std::cmp::Reverse(app.threads[i].since)));
    let footer = side_footer_items(app, pal);
    let footer_rows = {
        let mut rows_n = 1u16;
        let mut fx = x;
        for (lbl, _) in &footer {
            let lw = lbl.width() as u16;
            if fx > x && fx + lw > r.x + w {
                rows_n += 1;
                fx = x;
            }
            fx += lw;
        }
        rows_n.min(r.height.saturating_sub(4).max(1))
    };
    let list_end = r.bottom().saturating_sub(footer_rows + 1);
    let avail = list_end.saturating_sub(y);
    let names = ["Needs you", "In progress", "Ready to review", "Standing agents", "Conversations"];
    let root = app.root_of(app.focus);
    let mut rows = Vec::new();
    for s in 0..4 {
        let rooms = order.iter().filter(|o| o.0 == s);
        let count = rooms.clone().count();
        if count > 0 {
            rows.push(SideRow::Shelf(s, count));
            rows.extend(rooms.map(|&(_, i)| SideRow::Room(i, false)));
        }
    }
    let idle: Vec<_> = order.iter().filter_map(|&(s, i)| (s == 4).then_some(i)).collect();
    if !idle.is_empty() || !app.folders.is_empty() {
        rows.push(SideRow::Shelf(4, idle.len()));
        for (k, f) in app.folders.iter().enumerate() {
            rows.push(SideRow::Folder(k));
            if !f.collapsed {
                rows.extend(idle.iter().copied().filter(|&i| app.threads[i].meta.folder == Some(f.id)).map(|i| SideRow::Room(i, true)));
            }
        }
        rows.extend(idle.into_iter()
            .filter(|&i| !app.folders.iter().any(|f| Some(f.id) == app.threads[i].meta.folder))
            .map(|i| SideRow::Room(i, false)));
    }
    let capacity = (avail / 2) as usize;
    let pager = rows.len() > capacity && avail >= 3;
    let page = ((avail - u16::from(pager)) / 2) as usize;
    let max_first = rows.len().saturating_sub(page);
    let fpos = rows.iter().position(|r| matches!(r, SideRow::Room(i, _) if *i == root))
        .or_else(|| rows.iter().position(|r| matches!(r, SideRow::Folder(k)
            if app.threads.get(root).is_some_and(|t| t.meta.folder == Some(app.folders[*k].id)))));
    let auto_first = if order.first().is_some_and(|&(s, _)| s == 0) {
        0
    } else {
        fpos.map_or(0, |p| (p + 1).saturating_sub(page))
    };
    let first = app.side_scroll.unwrap_or(auto_first).min(max_first);
    let list_top = y;
    app.side_list = Some(Rect::new(r.x, list_top, w, avail));
    app.side_first = first;
    app.side_max = max_first;
    app.side_order = rows.iter().filter_map(|r| match r { SideRow::Room(i, _) => Some(*i), _ => None }).collect();
    let active_bg = mix(pal.wall, pal.haze, 0.55);
    let step = app.step();
    for row in rows.iter().skip(first).take(page) {
        let (i, nested) = match *row {
            SideRow::Shelf(s, count) => {
                let yy = y + u16::from(y != list_top);
                let col = if s == 0 { pal.signal } else { pal.dim };
                let label = format!("{}  {count}", names[s]);
                buf.set_string(x, yy, &label, base.fg(col).add_modifier(Modifier::BOLD));
                let used = label.width() + 2;
                if used < inner {
                    buf.set_string(x + used as u16, yy, "─".repeat(inner - used), base.fg(pal.haze));
                }
                y += 2;
                continue;
            }
            SideRow::Folder(k) => {
                let f = &app.folders[k];
                let here = f.collapsed && app.threads.get(root).is_some_and(|t| t.meta.folder == Some(f.id));
                let st = if here { Style::new().bg(active_bg).fg(pal.ink) } else { base };
                buf.set_style(Rect::new(r.x, y, w, 2), st);
                if here {
                    let accent = pal.hue(&app.threads[root].meta.kind);
                    buf.set_string(r.x, y, "▌", st.fg(accent));
                    buf.set_string(r.x, y + 1, "▌", st.fg(accent));
                }
                let arrow = if f.collapsed { "▸" } else { "▾" };
                buf.set_string(x, y, fit(&format!("{arrow} {}", f.name), inner - 6), st.add_modifier(Modifier::BOLD));
                let mut busy_n = 0usize;
                let mut unread_n = 0usize;
                if f.collapsed {
                    for &(_, idx) in &order {
                        let t = &app.threads[idx];
                        if t.meta.folder != Some(f.id) || shelf(app, idx) == 0 {
                            continue;
                        }
                        if t.busy || t.starting || app.comparisons.contains_key(&t.meta.id) || app.lanes_busy(t.meta.id) > 0 {
                            busy_n += 1;
                        } else if t.unread || t.failed {
                            unread_n += 1;
                        }
                    }
                }
                let mut fbadge: Vec<(String, Color)> = Vec::new();
                if busy_n > 0 {
                    fbadge.push((format!("{} {busy_n}", SPIN[(step % 8) as usize]), pal.beacon));
                }
                if unread_n > 0 {
                    fbadge.push((format!("● {unread_n}"), pal.glow));
                }
                let badge_w: usize = fbadge.iter().map(|(s, _)| s.width()).sum::<usize>() + usize::from(fbadge.len() > 1);
                let detail = f.cwd.as_ref().map_or_else(|| "Chat folder".into(), |p| p.display().to_string());
                let detail_room = inner.saturating_sub(2 + badge_w + usize::from(badge_w > 0));
                buf.set_string(x + 2, y + 1, fit(&detail, detail_room), st.fg(pal.dim));
                if badge_w > 0 {
                    let mut bx = r.x + w - badge_w as u16 - 1;
                    for (idx, (seg, col)) in fbadge.iter().enumerate() {
                        if idx > 0 {
                            bx += 1;
                        }
                        buf.set_string(bx, y + 1, seg, st.fg(*col));
                        bx += seg.width() as u16;
                    }
                }
                let end = x + inner as u16;
                app.hits.push((Rect::new(x, y, inner as u16, 2), Hit::FolderToggle(f.id)));
                buf.set_string(end - 6, y, " + ", st.fg(pal.ink));
                app.hits.push((Rect::new(end - 6, y, 3, 1), Hit::Folders(Folders::Agents(f.id))));
                buf.set_string(end - 3, y, " … ", st.fg(pal.dim));
                app.hits.push((Rect::new(end - 3, y, 3, 1), Hit::Folders(Folders::Open(f.id))));
                y += 2;
                continue;
            }
            SideRow::Room(i, nested) => (i, nested),
        };
        let t = &app.threads[i];
        let here = i == root;
        let st = if here { Style::new().bg(active_bg).fg(pal.ink) } else { base };
        let rr = Rect::new(r.x, y, w, 2);
        buf.set_style(rr, st);
        if here {
            let accent = pal.hue(&t.meta.kind);
            buf.set_string(r.x, y, "▌", st.fg(accent));
            buf.set_string(r.x, y + 1, "▌", st.fg(accent));
        }
        // A running side chat or subagent turns the room's mark, even while the room itself is idle.
        let lanes = app.lanes_busy(t.meta.id);
        let (mark, mst) = if !(t.busy || t.starting) && lanes > 0 {
            (SPIN[(step % 8) as usize], st.fg(pal.beacon))
        } else {
            let (mark, mst) = state_mark(t, step, pal, st);
            (mark, if here && mark == "·" { st.fg(pal.dim) } else { mst })
        };
        let indent = if nested { 2 } else { 0 };
        buf.set_string(x + indent, y, mark, mst);
        let when = clock(now.saturating_sub(t.updated));
        let tw = inner.saturating_sub(when.width() + 4 + indent as usize);
        let title_st = if here || t.unread { st.add_modifier(Modifier::BOLD) } else { st };
        buf.set_string(x + 3 + indent, y, fit(&t.meta.title, tw), title_st);
        buf.set_string(r.x + w - when.width() as u16 - 1, y, &when, st.fg(pal.dim));
        let mut sub = t.meta.kind.name().to_string();
        if let Some(m) = &t.meta.model {
            sub.push_str(" · ");
            sub.push_str(m);
        }
        let busy = app.lanes_busy(t.meta.id);
        let spin = SPIN[(step % 8) as usize];
        let mut badge = if busy > 0 { format!("{spin} {busy}") } else { String::new() };
        match &t.meta.drive {
            Some(crate::drive::Drive::Loop { runs, max, .. }) => badge = format!("↻{runs}/{max} {badge}"),
            Some(crate::drive::Drive::Goal { turns, budget, .. }) => badge = format!("◎{turns}/{budget} {badge}"),
            None => {}
        }
        if let Some(stand) = &t.meta.standing {
            let now = crate::todo::now();
            badge = if stand.paused {
                "⟳ paused".to_string()
            } else if t.busy || t.starting {
                "⟳ checking".to_string()
            } else {
                format!("⟳ next {}", crate::standing::span(stand.next - now))
            };
        }
                if badge.trim().is_empty() && !t.files.is_empty() {
            let (a, d) = t.files.iter().fold((0, 0), |(a, d), f| (a + f.1, d + f.2));
            badge = format!("+{a} −{d}");
        }
        let badge = badge.trim().to_string();
        let sw = inner.saturating_sub(badge.width() + 4 + indent as usize);
        buf.set_string(x + 3 + indent, y + 1, fit(&sub, sw), st.fg(mix(pal.hue(&t.meta.kind), pal.dim, 0.55)));
        if !badge.is_empty() {
            buf.set_string(r.x + w - badge.width() as u16 - 1, y + 1, &badge, st.fg(pal.dim));
        }
        app.rooms.push((rr, i));
        app.hits.push((rr, Hit::Focus(i)));
        y += 2;
    }
    if pager {
        let more = rows.len().saturating_sub(first + page);
        let mut px = x;
        for (n, arrow, d) in [(first, "↑", -(page as isize)), (more, "↓", page as isize)] {
            if n > 0 {
                let label = format!("{arrow} {n} more");
                let width = label.width() as u16;
                buf.set_string(px, y, &label, base.fg(pal.dim));
                app.hits.push((Rect::new(px, y, width, 1), Hit::SidebarScroll(d)));
                px += width + 2;
            }
        }
    }
    if tops.is_empty() && app.folders.is_empty() && !app.new_open && avail >= 2 {
        buf.set_string(x, y, "No rooms yet.", base.fg(pal.ink).add_modifier(Modifier::BOLD));
        buf.set_string(x, y + 1, fit("Choose an agent to begin.", inner), base.fg(pal.dim));
    }

    // Footer: what is everywhere, as buttons.
    let mut fy = r.bottom().saturating_sub(footer_rows);
    let mut fx = x;
    for (lbl, hit) in footer {
        let lw = lbl.width() as u16;
        if fx > x && fx + lw > r.x + w {
            if fy + 1 >= r.bottom() {
                break;
            }
            fy += 1;
            fx = x;
        }
        let active = matches!((&hit, &app.view), (Hit::Run(cmd), View::GitGraph(_)) if cmd == "graph");
        let st = if active {
            Style::new().bg(pal.wall).fg(pal.beacon).add_modifier(Modifier::BOLD)
        } else {
            base.fg(pal.dim)
        };
        buf.set_string(fx, fy, &lbl, st);
        app.hits.push((Rect::new(fx, fy, lw, 1), hit));
        fx += lw;
    }
}

fn side_footer_items(app: &App, pal: &Pal) -> Vec<(String, Hit)> {
    let open = app.todos.iter().filter(|t| !t.done).count();
    let spend = app.threads.iter().fold(0.0, |sum, t| sum + t.meta.spend);
    let dark = pal.ground == Pal::night().ground;
    let todo_lbl = if open == 1 { " ☐ 1 todo ".to_string() } else { format!(" ☐ {open} todos ") };
    vec![
        (todo_lbl, Hit::Run("todo".into())),
        (format!(" $ {spend:.2} spent "), Hit::Run("cost".into())),
        (" ⎇ git graph ".into(), Hit::Run("graph".into())),
        (" ↧ import ".into(), Hit::Run("import".into())),
        (" ⚭ connect ".into(), Hit::Run("connect".into())),
        ((if dark { " ☼ " } else { " ☾ " }).into(), Hit::Run((if dark { "day" } else { "night" }).into())),
    ]
}

/// One-row strip of windows for narrow terminals.
fn draw_strip(buf: &mut Buffer, mut r: Rect, app: &mut App, pal: &Pal) {
    if r.width >= 50 || app.threads.is_empty() {
        r.width -= 9;
        let button = Rect::new(r.right(), r.y, 9, 1);
        buf.set_string(button.x, button.y, " Folders ", Style::new().bg(pal.wall).fg(pal.ink));
        app.hits.push((button, Hit::Folders(Folders::List)));
    }
    let tops = app.top();
    let n = tops.len();
    if n == 0 {
        return;
    }
    let widths: Vec<u16> =
        tops.iter().map(|&i| &app.threads[i]).map(|t| (t.meta.title.width().min(16) + t.meta.kind.name().width().min(8) + 4) as u16).collect();
    let root = app.root_of(app.focus);
    let fpos = tops.iter().position(|&i| i == root).unwrap_or(0);
    // Start far enough left that the focused window is on screen.
    let mut first = 0;
    loop {
        let used: u16 = widths[first..=fpos].iter().map(|w| w + 1).sum();
        if used <= r.width || first >= fpos {
            break;
        }
        first += 1;
    }
    let mut x = r.x;
    if first > 0 {
        buf.set_string(x, r.y, "‹", Style::new().fg(pal.dim));
        x += 1;
    }
    for p in first..n {
        let (i, w) = (tops[p], widths[p]);
        if x + w > r.right() {
            buf.set_string(r.right() - 1, r.y, "›", Style::new().fg(pal.dim));
            break;
        }
        let t = &app.threads[i];
        let (bg, fg) = window(pal, light(t, app));
        let focused = i == root;
        let base = Style::new().bg(bg).fg(fg);
        buf.set_string(x, r.y, " ".repeat(w as usize), base);
        buf.set_string(x, r.y, if focused { "›" } else { " " }, Style::new().fg(pal.ink).bg(bg).add_modifier(Modifier::BOLD));
        let label = format!("{} {}", fit(t.meta.kind.name(), 8), fit(&t.meta.title, 16));
        let st = if focused { base.add_modifier(Modifier::BOLD) } else { base };
        buf.set_string(x + 2, r.y, label, st);
        let rr = Rect::new(x, r.y, w, 1);
        app.rooms.push((rr, i));
        x += w + 1;
    }
}

/// The room's lanes under its header: the room itself, then each side chat and
/// subagent, newest last, with a light for its state; then what the room's turn
/// has changed so far. Click a tab to open it; click the changes to review them.
/// Returns false (draws nothing) when the room has neither.
fn lane_tabs(buf: &mut Buffer, r: Rect, app: &mut App, i: usize, mode: Tabs, pal: &Pal) -> bool {
    let root = app.root_of(i);
    // Finished subagents live in the side column; tabs show side chats, running
    // subagents, and whichever lane is on screen.
    let lanes: Vec<usize> = app
        .lanes(app.threads[root].meta.id)
        .into_iter()
        .filter(|&j| {
            let t = &app.threads[j];
            t.meta.lane.is_none() || t.busy || t.starting || j == i || app.split == Some(t.meta.id)
        })
        .collect();
    let panel = matches!(mode, Tabs::Panel);
    let live = app.threads[root].live.filter(|l| l.0 > 0 && !panel);
    let tabs_here = !matches!(mode, Tabs::Chip) && !lanes.is_empty();
    if !tabs_here && live.is_none() && !panel {
        return false;
    }
    let step = app.step();
    let base = Style::new().bg(pal.ground).fg(pal.dim);
    buf.set_string(r.x, r.y, " ".repeat(r.width as usize), base);
    let mut x = r.x + 2;
    // Changes chip at the far right, so tabs never push it off.
    let mut right = r.right();
    if let Some((files, adds, dels)) = live {
        let s = format!(" Δ {files} file{} +{adds} −{dels} ", if files == 1 { "" } else { "s" });
        let w = s.width() as u16;
        if w + 12 < r.width {
            right = r.right() - w - 1;
            let ink = Style::new().bg(pal.wall).fg(pal.ink);
            buf.set_string(right, r.y, &s, ink);
            let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
            app.hits.push((Rect::new(right, r.y, w, 1), Hit::Key(ctrl_d)));
        }
    }
    if panel {
        // Close at the far right, like a tab bar.
        right = r.right() - 4;
        buf.set_string(right, r.y, " × ", base.fg(pal.dim));
        let close = KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::CONTROL);
        app.hits.push((Rect::new(right, r.y, 3, 1), Hit::Key(close)));
    }
    let mut all = if panel { vec![] } else { vec![root] };
    if tabs_here || panel {
        all.extend(lanes);
    }
    let n = all.len();
    let first = usize::from(panel);
    for (k0, &j) in all.iter().enumerate() {
        let k = k0 + first;
        let t = &app.threads[j];
        let here = j == i;
        let (glyph, gst) = if k == 0 {
            ("◆", base.fg(pal.ink))
        } else if t.busy || t.starting {
            (SPIN[((step + k as u64) % 8) as usize], base.fg(pal.beacon))
        } else if t.meta.done == Some(false) || t.failed {
            ("✗", base.fg(pal.ember))
        } else if t.meta.lane.is_some() {
            ("✓", base.fg(if t.unread { pal.beacon } else { pal.dim }))
        } else {
            ("◇", base.fg(if t.unread { pal.beacon } else { pal.dim }))
        };
        let name = if k == 0 { "main".to_string() } else { fit(&t.meta.title, 22) };
        let w = name.width() as u16 + 4;
        if x + w + 2 > right {
            buf.set_string(x, r.y, format!("+{}", n - k0), base);
            x += 4;
            break;
        }
        let st = if here { Style::new().bg(pal.wall).fg(pal.ink).add_modifier(Modifier::BOLD) } else if t.unread { base.fg(pal.ink) } else { base };
        buf.set_string(x, r.y, " ".repeat(w as usize), st);
        buf.set_string(x + 1, r.y, glyph, if here { gst.bg(pal.wall) } else { gst });
        buf.set_string(x + 3, r.y, &name, st);
        app.hits.push((Rect::new(x, r.y, w, 1), Hit::Focus(j)));
        x += w + 1;
    }
    if panel && x + 4 < right {
        buf.set_string(x, r.y, " + ", base.fg(pal.ink));
        app.hits.push((Rect::new(x, r.y, 3, 1), Hit::Run("side".into())));
    }
    true
}

// ───────────────────────────── transcript ─────────────────────────────

#[derive(Clone, Copy)]
enum Tabs {
    /// Room plus its lanes and the changes chip (single column).
    Lanes,
    /// Only the changes chip: the lanes live in the panel.
    Chip,
    /// The panel's own strip: lanes, `+`, close.
    Panel,
}

#[derive(Clone, Copy)]
enum Body {
    Room(usize, Tabs),
    Diff,
    Files,
    File,
    Usage,
    Todo,
    Docs,
    Worktrees,
    GitGraph,
    Launcher(usize),
    Empty,
}

/// One column: a body, then (when `stack` is set) that thread's approval,
/// attachments, rule and composer. `stack = Some(None)` is the composer with
/// no room yet. Returns the cursor when this column holds the live composer.
fn column(f: &mut Frame, r: Rect, app: &mut App, pal: &Pal, stack: Option<Option<usize>>, body: Body, two: bool) -> Option<Position> {
    let ti = stack.flatten();
    let live = match stack {
        Some(None) => true,
        // The Open list takes the keys while it is up.
        Some(Some(i)) => i == app.focus && !app.launcher,
        None => false,
    };
    let rd = reading(Rect::new(r.x, r.y, r.width, 1));
    let aligned = ti.is_some() && rd.gutter > 0;
    let (bx, bw) = if aligned { (rd.x + rd.gutter, rd.text) } else { (r.x, r.width) };
    let pad = 4u16;
    let (approval, input_lines, cur, attach) = if stack.is_some() {
        let approval = ti.map(|i| approval_lines(app, i, r.width.saturating_sub(2))).unwrap_or_default();
        let tw = bw.saturating_sub(pad + 2);
        let (lines, cur) = composer_lines(app, ti, live, tw);
        let attach = if live { app.attach.clone() } else { ti.map(|i| app.threads[i].draft_attach.clone()).unwrap_or_default() };
        (approval, lines, cur, attach)
    } else {
        (vec![], vec![], (0, 0), vec![])
    };
    let input_h = if stack.is_some() { (input_lines.len() as u16).clamp(2, 6) } else { 0 };
    let chips = attachment_chips(&attach, bw, (r.height / 6).clamp(1, 3));
    let attach_h = if attach.is_empty() { 0 } else { chips.last().map_or(1, |&(_, row, _)| row + 1) };
    let appr_h = (approval.len() as u16).min(r.height / 2);
    let tray = if live && matches!(body, Body::Room(..)) && r.height >= 12 {
        ti.and_then(|i| plan_composer_tray(app, i, (r.height / 3).min(10)))
    } else {
        None
    };
    let tray_h = tray.as_ref().map_or(0, |t| t.rows);
    // The composer is one block under the reading column: the fire line on top,
    // what you type, then the room's controls inside the same slab.
    let controls = live && ti.is_some();
    let ctrl_h = u16::from(controls);
    let air = u16::from(stack.is_some() && r.height >= 24);
    let bottom_h = if stack.is_some() { tray_h + appr_h + attach_h + 1 + input_h + ctrl_h + air } else { 0 };
    let mut body_r = Rect::new(r.x, r.y, r.width, r.height.saturating_sub(bottom_h));
    // A fresh room keeps its composer in the middle of the sky, like the
    // welcome; the first message sends it gliding down to its place, and the
    // transcript rides up above it.
    let mut open = 0.0f32;
    if let (Body::Room(i, _), true) = (&body, live) {
        let motion = app.motion_ok;
        let t = &mut app.threads[*i];
        let fresh = t.loaded && t.blocks.is_empty() && !t.busy && !t.starting && appr_h == 0;
        if fresh {
            t.hero = true;
            t.glide_at = None;
        } else if t.hero {
            t.hero = false;
            t.glide_at = motion.then(std::time::Instant::now);
        }
        open = if t.hero {
            1.0
        } else {
            t.glide_at.map_or(0.0, |g| 1.0 - crate::pix::ease_out(g.elapsed().as_secs_f32() / crate::app::GLIDE_S))
        };
        if open > 0.0 && body_r.height > 8 {
            let lift = ((body_r.height as f32 * 0.52) * open).round() as u16;
            body_r.height -= lift;
        }
    }
    // The spare row goes between the transcript and the composer, not under it.
    let mut y = r.y + body_r.height + air;
    let tray_r = Rect::new(bx, y, bw, tray_h);
    y += tray_h;
    // Approval and attachments sit on the composer block, same edges.
    let appr = if aligned { Rect::new(bx, y, bw, appr_h) } else { Rect::new(r.x + 1, y, r.width.saturating_sub(2), appr_h) };
    y += appr_h;
    let attach_r = Rect::new(bx, y, bw, attach_h);
    y += attach_h;
    let rule = Rect::new(bx, y, bw, 1);
    y += 1;
    let input = Rect::new(bx, y, bw, input_h);
    let ctrl_r = Rect::new(bx, y + input_h, bw, ctrl_h);

    let scene = match body {
        Body::Room(i, _) => app.scene_paint(Some(i)),
        _ => None,
    };
    let view_hint = if !matches!(body, Body::Room(..) | Body::Empty) && body_r.height > 1 {
        body_r.height -= 1;
        Some(Rect::new(body_r.x, body_r.bottom(), body_r.width, 1))
    } else {
        None
    };
    let buf = f.buffer_mut();
    app.sel_regions.push(body_r);
    match body {
        Body::Room(i, tabs) => {
            if body_r.height >= 2 {
                if i == app.focus {
                    app.body_h = body_r.height.saturating_sub(1);
                }
                draw_pane(buf, body_r, app, i, two && i == app.focus, tabs, pal);
                app.panes.push((body_r, i));
            }
        }
        Body::Files => draw_files(buf, body_r, app, pal),
        Body::File => {
            app.body_h = body_r.height;
            draw_side_file(buf, body_r, app, pal);
        }
        Body::Diff => {
            app.body_h = body_r.height;
            draw_diff(buf, body_r, app, pal);
        }
        Body::Usage => {
            app.body_h = body_r.height;
            draw_usage(buf, body_r, app, pal);
        }
        Body::Docs => {
            app.body_h = body_r.height;
            draw_docs(buf, body_r, app, pal);
        }
        Body::Todo => {
            app.body_h = body_r.height;
            draw_todo(buf, body_r, app, pal);
        }
        Body::Worktrees => {
            app.body_h = body_r.height;
            draw_worktrees(buf, body_r, app, pal);
        }
        Body::GitGraph => {
            app.body_h = body_r.height;
            draw_git_graph(buf, body_r, app, pal);
        }
        Body::Launcher(root) => {
            let hh = draw_launcher(buf, body_r, app, root, pal);
            app.hits.extend(hh);
        }
        Body::Empty => {
            let hh = draw_empty(buf, body_r, pal, &app.installed);
            app.hits.extend(hh);
        }
    }
    if let Some(hint) = view_hint {
        let hh = draw_hint(buf, hint, app, pal, false);
        app.hits.extend(hh);
    }
    if stack.is_none() {
        return None;
    }
    if let Some(tray) = &tray {
        draw_composer_tray(buf, tray_r, app, tray, pal);
    }
    for (k, l) in approval.iter().take(appr_h as usize).enumerate() {
        buf.set_line(appr.x, appr.y + k as u16, l, appr.width);
    }
    if attach_h > 0 {
        let hits = draw_attach(buf, attach_r, &chips, attach.len(), pal);
        if live {
            for (k, (x, y, label)) in chips.iter().enumerate() {
                if crate::app::is_image(&attach[k]) {
                    app.hits.push((Rect::new(attach_r.x + x, attach_r.y + y, label.width() as u16, 1), Hit::PreviewImage(attach[k].clone())));
                }
            }
            app.hits.extend(hits);
        }
    }
    let rh = draw_rule(buf, rule, app, ti, live, two, pal);
    app.hits.extend(rh);
    buf.set_style(input, Style::new().bg(pal.wall));
    let skip = input_lines.len().saturating_sub(input_h as usize);
    for (k, l) in input_lines.iter().skip(skip).enumerate() {
        buf.set_line(input.x + pad - 2, input.y + k as u16, l, input.width.saturating_sub(pad - 1));
    }
    app.hits.push((input, Hit::Composer { room: ti, x: input.x + pad, y: input.y.saturating_sub(skip as u16) }));
    app.sel_regions.push(input);
    app.sel_regions.push(Rect::new(input.x + pad, input.y, input.width.saturating_sub(pad), input.height));
    if controls {
        let hh = draw_hint(buf, ctrl_r, app, pal, true);
        app.hits.extend(hh);
    }
    if let (Some(i), Some(last)) = (ti, approval.len().checked_sub(1).filter(|&l| l < appr_h as usize)) {
        let ah = approval_hits(app, i, appr.x, appr.y + last as u16, appr.width);
        app.hits.extend(ah);
    }
    if let Some(scene) = scene {
        let (x0, x1) = margin_bounds(r, rd);
        paint_margins(buf, r, body_r.y + 1, x0, x1, scene, pal, open);
    }
    if !live {
        return None;
    }
    let pending = app.focused().is_some_and(|t| t.needs_you()) && !app.deferred;
    // Menus float over the transcript, docked to the composer; never over an approval.
    if !pending {
        let bounds = Rect::new(bx, r.y, bw, rule.y.saturating_sub(r.y));
        if app.menu.is_some() {
            // Global menus are rendered after the columns.
        } else {
            let data = app.menu_data(&app.slash);
            if !data.items.is_empty() {
                let mut m = std::mem::replace(&mut app.slash, crate::menu::Menu::new(crate::menu::Kind::Slash));
                app.menu_rows = crate::menu::draw(buf, bounds, rule.y, &mut m, &data, pal);
                app.slash = m;
            }
        }
    }
    if pending || app.menu.is_some() {
        return None;
    }
    let (cx, cy) = cur;
    let cy = cy.saturating_sub(skip as u16);
    Some(Position::new(input.x + pad + cx, input.y + cy.min(input_h - 1)))
}

/// The landscape behind the room. Slabs, code and the composer float over it;
/// across the reading column it is a faint glass so text stays crisp, and it
/// comes up to full strength toward the window edges.
fn margin_bounds(r: Rect, rd: Reading) -> (u16, u16) {
    if rd.gutter > 0 {
        let text_x = rd.x + rd.gutter;
        (text_x.saturating_sub(3).max(rd.x), (text_x + rd.text + 3).min(r.right()))
    } else {
        (r.x + 2, r.right().saturating_sub(2))
    }
}

fn margin_alpha(top: u16, x0: u16, x1: u16, x: u16, y: u16, open: f32, strength: f32) -> f32 {
    let glass = 0.34 + 0.66 * open;
    let fade = 12.0f32;
    let d = if x + 2 < x0 { (x0 - x - 2) as f32 } else if x >= x1 + 2 { (x - x1 - 1) as f32 } else { 0.0 };
    let v = ((y - top) as f32 / 3.0).min(1.0);
    let t = (d / fade).clamp(0.0, 1.0);
    (glass + (1.0 - glass) * t * t * (3.0 - 2.0 * t)) * v * strength
}

fn paint_margins(buf: &mut Buffer, r: Rect, top: u16, x0: u16, x1: u16, scene: crate::app::ScenePaint, pal: &Pal, open: f32) {
    if r.height < 8 || scene.strength <= 0.01 {
        return;
    }
    let region = Rect::new(r.x, top, r.width, r.bottom().saturating_sub(top));
    let prose = (open < 0.5).then(|| Rect::new(x0, top, x1.saturating_sub(x0), region.height));
    let blend = scene.from.map(|from| (from, scene.mix));
    let strength = scene.strength;
    crate::scene::paint_prose(buf, r, pal, scene.look, 0.5, region, prose, blend, |x, y| {
        margin_alpha(top, x0, x1, x, y, open, strength)
    });
}

struct ComposerTray {
    root: usize,
    show_procs: bool,
    show_files: bool,
    gap: bool,
    proc_cap: usize,
    proc_tails: bool,
    file_cap: usize,
    rows: u16,
}

fn plan_composer_tray(app: &App, i: usize, max_h: u16) -> Option<ComposerTray> {
    if max_h < 2 {
        return None;
    }
    let root = app.root_of(i);
    let rt = &app.threads[root];
    let t = &app.threads[i];
    let lane_busy = app.threads.iter().any(|l| l.meta.parent == Some(rt.meta.id) && l.meta.lane.is_some() && l.busy);
    let task_busy = t.busy || t.starting || rt.busy || rt.starting || lane_busy;
    let show_procs = !rt.procs.is_empty();
    let show_files = !task_busy && !rt.files.is_empty() && (!rt.blocks.is_empty() || rt.base.is_some() || !rt.touched.is_empty());
    if !show_procs && !show_files {
        return None;
    }
    let limit = max_h as usize;
    let mut used = 0usize;
    let mut proc_cap = 0usize;
    let mut proc_tails = false;
    if show_procs {
        used += 1;
        proc_cap = rt.procs.len().min(4).min(limit.saturating_sub(used));
        used += proc_cap;
        if rt.procs.len() > proc_cap && used < limit {
            used += 1;
        }
        let tail_rows = rt.procs.iter().take(proc_cap)
            .filter(|(k, _, _)| rt.proc_tail.get(k).is_some_and(|l| !l.1.is_empty()))
            .count();
        if tail_rows > 0 && used + tail_rows + if show_files { 3 } else { 0 } <= limit {
            proc_tails = true;
            used += tail_rows;
        }
    }
    let mut file_cap = 0usize;
    let mut show_files_final = false;
    let mut has_gap = false;
    if show_files {
        let gap = usize::from(proc_cap > 0 && used + 3 <= limit);
        if used + gap + 2 <= limit {
            used += gap + 1;
            let avail = limit.saturating_sub(used);
            let want = rt.files.len().min(6);
            file_cap = if rt.files.len() > avail.min(6) && avail > 1 {
                (avail - 1).min(6)
            } else {
                want.min(avail)
            };
            used += file_cap;
            if rt.files.len() > file_cap && used < limit {
                used += 1;
            }
            show_files_final = file_cap > 0;
            has_gap = show_files_final && gap > 0;
        }
    }
    if proc_cap == 0 && !show_files_final {
        return None;
    }
    Some(ComposerTray {
        root,
        show_procs: proc_cap > 0,
        show_files: show_files_final,
        gap: has_gap,
        proc_cap,
        proc_tails,
        file_cap,
        rows: used as u16,
    })
}

fn draw_composer_tray(buf: &mut Buffer, r: Rect, app: &mut App, tray: &ComposerTray, pal: &Pal) {
    if r.height == 0 || r.width < 12 {
        return;
    }
    let bg = mix(pal.ground, pal.wall, 0.45);
    let base = Style::new().bg(bg).fg(pal.ink);
    buf.set_style(r, base);
    let bar = if tray.show_procs { pal.signal } else { pal.haze };
    for y in r.top()..r.bottom() {
        buf.set_string(r.x, y, "▎", base.fg(bar));
    }
    let x = r.x + 2;
    let width = r.width.saturating_sub(4);
    if width == 0 {
        return;
    }
    let mut y = r.y;
    let rt = &app.threads[tray.root];
    if tray.show_procs && y < r.bottom() {
        let head = if rt.procs.len() == 1 {
            "running".to_string()
        } else {
            format!("running · {}", rt.procs.len())
        };
        buf.set_string(x, y, fit(&head, width as usize), base.fg(pal.dim));
        y += 1;
        for (key, cmd, since) in rt.procs.iter().take(tray.proc_cap) {
            if y >= r.bottom() { break; }
            let elapsed = clock(since.elapsed().as_secs());
            let stop_lbl = " ■ ";
            let stop_w = stop_lbl.width() as u16;
            let time_txt = format!("{elapsed}  ");
            let cmd_room = width.saturating_sub(2 + time_txt.width() as u16 + stop_w + 1) as usize;
            buf.set_string(x, y, "◌ ", base.fg(pal.beacon));
            buf.set_string(x + 2, y, &time_txt, base.fg(pal.dim));
            buf.set_string(x + 2 + time_txt.width() as u16, y, fit(cmd, cmd_room), base.fg(pal.ink));
            let sx = x + width.saturating_sub(stop_w);
            buf.set_string(sx, y, stop_lbl, base.fg(pal.dim));
            app.hits.push((Rect::new(sx, y, stop_w, 1), Hit::StopProc(tray.root, key.clone())));
            y += 1;
            if tray.proc_tails && y < r.bottom() {
                if let Some((_, last)) = rt.proc_tail.get(key).filter(|l| !l.1.is_empty()) {
                    buf.set_string(x + 2, y, fit(&format!("› {last}"), width.saturating_sub(2) as usize), base.fg(pal.dim));
                    y += 1;
                }
            }
        }
        if rt.procs.len() > tray.proc_cap && y < r.bottom() {
            buf.set_string(x, y, fit(&format!("+{} more running", rt.procs.len() - tray.proc_cap), width as usize), base.fg(pal.dim));
            y += 1;
        }
        if tray.gap && y < r.bottom() {
            y += 1;
        }
    }
    if tray.show_files && y < r.bottom() {
        let turn = rt.base.is_some() && !app.rail_all;
        let (fa, fd) = rt.files.iter().fold((0, 0), |(a, d), f| (a + f.1, d + f.2));
        let count = rt.files.len();
        let noun = if count == 1 { "file" } else { "files" };
        let hy = y;
        buf.set_string(x, hy, "edited", base.fg(pal.dim));
        let stat = format!("+{fa}");
        let sx = x + 7;
        buf.set_string(sx, hy, &stat, base.fg(pal.ok));
        let dx = sx + stat.width() as u16 + 1;
        let del = format!("−{fd}");
        buf.set_string(dx, hy, &del, base.fg(pal.ember));
        let cx = dx + del.width() as u16 + 1;
        let cnt = format!("· {count} {noun}");
        let after = if cx + cnt.width() as u16 <= x + width {
            buf.set_string(cx, hy, &cnt, base.fg(pal.dim));
            cx + cnt.width() as u16 + 1
        } else {
            dx + del.width() as u16 + 1
        };
        let mut rx = x + width;
        let open_lbl = "diff ↗";
        let ow = open_lbl.width() as u16;
        if rx >= after + ow {
            rx -= ow;
            buf.set_string(rx, hy, open_lbl, base.fg(pal.dim));
            app.hits.push((Rect::new(rx, hy, ow, 1), Hit::Run("diff".into())));
            if rt.base.is_some() {
                let mode = if turn { "this turn ▾" } else { "uncommitted ▾" };
                let mode = if rx >= after + mode.width() as u16 + 2 { mode } else if turn { "turn ▾" } else { "all ▾" };
                let mw = mode.width() as u16;
                if rx >= after + mw + 2 {
                    rx -= mw + 2;
                    buf.set_string(rx, hy, mode, base.fg(pal.dim));
                    app.hits.push((Rect::new(rx, hy, mw, 1), Hit::Run("rail".into())));
                }
            }
        }
        y += 1;
        for (path, a, d) in rt.files.iter().take(tray.file_cap) {
            if y >= r.bottom() { break; }
            let who = crate::app::touched_by(rt, path);
            let mut gx = x;
            let mut gw = 0usize;
            for (k, role) in who.iter().take(2) {
                let g = match role { 1 => "⤷", 2 => "⑂", 3 => "⇢", _ => agent_mark(k, false, 0) };
                buf.set_string(gx, y, g, base.fg(pal.hue(k)));
                let w = g.width();
                gx += w as u16;
                gw += w;
            }
            if gw == 0 {
                buf.set_string(x, y, "·", base.fg(pal.haze));
            }
            let nums = format!("+{a} −{d}");
            let name = path.rsplit('/').next().unwrap_or(path);
            let dir = path.strip_suffix(name).unwrap_or("").trim_end_matches('/');
            let room = (width as usize).saturating_sub(3 + nums.width() + 1);
            let nx = x + 3.max(gw as u16 + 1);
            let nm = fit(name, room);
            buf.set_string(nx, y, &nm, base.fg(pal.ink));
            if !dir.is_empty() && nm.width() + 2 < room {
                buf.set_string(nx + nm.width() as u16 + 1, y, fit(dir, room - nm.width() - 1), base.fg(pal.haze));
            }
            let ax = x + width.saturating_sub(nums.width() as u16);
            let pa = format!("+{a}");
            buf.set_string(ax, y, &pa, base.fg(mix(pal.ok, pal.dim, 0.3)));
            buf.set_string(ax + pa.width() as u16 + 1, y, format!("−{d}"), base.fg(mix(pal.ember, pal.dim, 0.3)));
            app.hits.push((Rect::new(x, y, width, 1), Hit::Run(format!("file {path}"))));
            y += 1;
        }
        if rt.files.len() > tray.file_cap && y < r.bottom() {
            buf.set_string(x, y, fit(&format!("+{} more · open all", rt.files.len() - tray.file_cap), width as usize), base.fg(pal.dim));
            app.hits.push((Rect::new(x, y, width, 1), Hit::Run("diff".into())));
        }
    }
}

fn sheet_has_work(app: &App) -> bool {
    let root = app.root_of(app.focus);
    let r = &app.threads[root];
    if r.meta.drive.is_some() || r.plan.iter().any(|p| p.1 != 2) || app.comparisons.contains_key(&r.meta.id) {
        return true;
    }
    let id = r.meta.id;
    app.threads.iter().any(|t| t.meta.parent == Some(id) && (t.meta.lane.is_none() || t.busy))
}

pub(crate) fn draw_run_sheet(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    let i = app.focus;
    let root = app.root_of(i);
    let root_id = app.threads[root].meta.id;
    let base = Style::new().bg(pal.ground).fg(pal.ink);
    buf.set_style(r, base);
    for y in r.top()..r.bottom() {
        buf.set_string(r.x, y, "│", base.fg(pal.wall));
    }
    let x = r.x + 3;
    let width = r.width.saturating_sub(5);
    let mut y = r.y + 1;
    let mut hits = Vec::new();
    let mut extra: Vec<(Rect, Hit)> = Vec::new();
    let stop_at = |y: u16| Rect::new(x + width.saturating_sub(1), y, 1, 1);
    let head = base.fg(pal.dim);
    let t = &app.threads[root];
    let close_rect = (r.height > 1 && width >= 4).then(|| Rect::new(x + width - 3, r.y + 1, 3, 1));
    let mut line = |label: &str, style: Style, action: Option<Hit>| -> u16 {
        if y >= r.bottom() { return u16::MAX; }
        let max_w = if y == r.y + 1 && close_rect.is_some() { width.saturating_sub(4) } else { width };
        buf.set_string(x, y, fit(label, max_w as usize), style);
        if let Some(action) = action { hits.push((Rect::new(x,y,max_w,1), action)); }
        y += 1;
        y - 1
    };
    if let Some(run) = app.comparisons.get(&t.meta.id) {
        line("comparing", head, None);
        for (k, name) in crate::harness::STAGES.iter().enumerate() {
            let (mark, color) = if k < run.stage { ("✓", pal.ok) } else if k == run.stage { ("▸", pal.beacon) } else { ("·", pal.dim) };
            line(&format!("{mark}  {name}"), base.fg(color), None);
        }
        line("■ Stop comparison", base.add_modifier(Modifier::BOLD), Some(Hit::CancelCompare));
        line("", base, None);
    }
    if let Some(drive) = &t.meta.drive {
        line("keeps going", head, None);
        line(&drive.chip(crate::todo::now()), base, Some(Hit::Run("open".into())));
        line("", base, None);
    }
    if t.plan.iter().any(|p| p.1 != 2) {
        line("plan", head, None);
        for (step, status) in t.plan.iter().take(8) {
            let (mark, c) = match status { 2 => ("✓", pal.dim), 1 => ("▸", pal.beacon), _ => ("·", pal.ink) };
            line(&format!("{mark} {step}"), base.fg(c), None);
        }
        line("", base, None);
    }
    let lanes = app.lanes(root_id);
    let subs: Vec<usize> = lanes.iter().copied().filter(|&j| app.threads[j].meta.lane.is_some()).collect();
    if !subs.is_empty() {
        let running = subs.iter().filter(|&&j| app.threads[j].busy).count();
        line(&format!("subagents · {running} running"), head, None);
        for &j in subs.iter().rev().take(6) {
            let s = &app.threads[j];
            let mark = if s.busy { "◌" } else if s.stopped { "■" } else if s.failed || s.meta.done == Some(false) { "✕" } else { "✓" };
            let row = line(&format!("{mark} {}", s.meta.title), base.fg(if s.busy { pal.ink } else { pal.dim }), Some(Hit::Focus(j)));
            if s.busy && row != u16::MAX && matches!(t.meta.kind, crate::provider::Kind::Claude | crate::provider::Kind::Codex) {
                extra.push((stop_at(row), Hit::StopLane(root, s.meta.lane.clone().unwrap_or_default())));
            }
        }
        line("", base, None);
    }
    let sides: Vec<usize> = lanes.iter().copied().filter(|&j| app.threads[j].meta.lane.is_none()).collect();
    if !sides.is_empty() {
        line("side chats", head, None);
        for &j in sides.iter().take(6) {
            let s = &app.threads[j];
            line(&format!("◇ {} · {}", s.meta.title, s.meta.kind.name()), base.fg(pal.ink), Some(Hit::Focus(j)));
        }
        line("+ another side chat", base.fg(pal.dim), Some(Hit::Run("side".into())));
    }
    app.sheet_clock |= !app.threads[root].procs.is_empty();
    for (r, _) in &extra {
        buf.set_string(r.x, r.y, "■", base.fg(pal.dim));
    }
    app.hits.extend(hits);
    app.hits.extend(extra);
    if let Some(cr) = close_rect {
        buf.set_string(cr.x, cr.y, " × ", Style::new().bg(pal.wall).fg(pal.dim));
        app.hits.push((cr, Hit::RunSheet));
    }
}

/// The empty panel: what can open beside this room, and the lanes it has.
pub(crate) fn draw_launcher(buf: &mut Buffer, r: Rect, app: &App, root: usize, pal: &Pal) -> Vec<(Rect, Hit)> {
    if !app.dock_details {
        return draw_open_list(buf, r, app, root, pal);
    }
    let mut hits = Vec::new();
    let x = r.x + 2;
    let w = r.width.saturating_sub(4);
    let wu = w as usize;
    let mut y = r.y;
    let dim = Style::new().fg(pal.dim);
    let ink = Style::new().fg(pal.ink);
    let head = Style::new().fg(pal.dim).add_modifier(Modifier::BOLD);
    let btn = Style::new().bg(pal.wall).fg(pal.ink);
    let t = &app.threads[root];
    let hue = pal.hue(&t.meta.kind);
    let step = app.step();
    let bottom = r.bottom();
    buf.set_string(x - 2, y, "▌", Style::new().fg(hue));
    buf.set_string(x, y, fit(&format!("Details · {}", t.meta.title), wu.saturating_sub(4)), ink.add_modifier(Modifier::BOLD));
    buf.set_string(r.right() - 4, y, " ‹ ", dim);
    hits.push((Rect::new(r.right() - 4, y, 3, 1), Hit::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::ALT))));
    y += 1;
    let cwd = t.meta.cwd.to_string_lossy().replace(&std::env::var("HOME").unwrap_or_default(), "~");
    let mut sub = format!("{} · {}", t.meta.kind.name(), tail(&cwd, wu.saturating_sub(20)));
    if let Some(b) = &t.meta.branch {
        sub.push_str(&format!(" · ⑂ {b}"));
    }
    buf.set_string(x, y, fit(&sub, wu), dim);
    y += 2;


    let section = |buf: &mut Buffer, y: &mut u16, title: String| {
        if *y < bottom {
            buf.set_string(x, *y, title, head);
        }
        *y += 1;
    };
    let row = |buf: &mut Buffer, y: u16, mark: &str, mst: Style, text: &str, right: &str| {
        buf.set_string(x, y, mark, mst);
        let right = fit(right, wu / 2);
        let rw = right.width();
        buf.set_string(x + 2, y, fit(text, wu.saturating_sub(rw + 4)), ink);
        buf.set_string(x + w - rw as u16, y, right, dim);
    };

    // Loop or goal, and whether big work goes to subagents.
    {
        let now = crate::todo::now();
        section(buf, &mut y, "KEEP GOING".into());
        if let Some(d) = &t.meta.drive {
            if y < bottom {
                let what = match d {
                    crate::drive::Drive::Loop { prompt, .. } => prompt.as_str(),
                    crate::drive::Drive::Goal { text, .. } => text.as_str(),
                };
                buf.set_string(x, y, fit(what, wu), ink);
                y += 1;
            }
            if y < bottom {
                let chip = d.chip(now);
                buf.set_string(x, y, fit(&chip, wu), dim.fg(if d.paused() { pal.dim } else { pal.beacon }));
                y += 1;
            }
            if let crate::drive::Drive::Goal { check, .. } = d {
                if y < bottom {
                    let c = match check {
                        Some(c) => format!("done when `{c}` passes"),
                        None => "done when the agent says so (no check)".into(),
                    };
                    buf.set_string(x, y, fit(&c, wu), dim);
                    y += 1;
                }
            }
            if y < bottom {
                let mut bx = x;
                let pr = if d.paused() { (" ▸ Resume ", "drive resume") } else { (" ‖ Pause ", "drive pause") };
                for (label, cmd) in [pr, (" × Stop ", "drive stop")] {
                    let bw = label.width() as u16;
                    buf.set_string(bx, y, label, btn);
                    hits.push((Rect::new(bx, y, bw, 1), Hit::Run(cmd.into())));
                    bx += bw + 1;
                }
                y += 1;
            }
        } else if y < bottom {
            let mut bx = x;
            for (label, text) in [(" ↻ Loop ", "/loop "), (" ◎ Goal ", "/goal ")] {
                let bw = label.width() as u16;
                buf.set_string(bx, y, label, btn);
                buf.set_string(bx + 1, y, &label[1..4], btn.fg(pal.beacon));
                hits.push((Rect::new(bx, y, bw, 1), Hit::Type(text.into())));
                bx += bw + 1;
            }
            buf.set_string(bx + 1, y, fit("repeat a prompt · work until done", wu.saturating_sub((bx - x) as usize + 1)), dim);
            y += 1;
        }
        if y < bottom {
            let on = t.meta.delegate;
            let (m, ms) = if on { ("●", dim.fg(pal.ok)) } else { ("○", dim) };
            buf.set_string(x, y, m, ms);
            buf.set_string(x + 2, y, fit("Big tasks go to subagents", wu.saturating_sub(8)), ink);
            let sw = if on { " on " } else { " off " };
            buf.set_string(x + w - sw.width() as u16, y, sw, btn);
            hits.push((Rect::new(x, y, w, 1), Hit::Run("delegate".into())));
            y += 1;
        }
        if y < bottom {
            let on = t.meta.orchestrate;
            let (m, ms) = if on { ("◈", dim.fg(pal.ok)) } else { ("◇", dim) };
            buf.set_string(x, y, m, ms);
            buf.set_string(x + 2, y, fit("Orchestrate: workers do all the work", wu.saturating_sub(8)), ink);
            let sw = if on { " on " } else { " off " };
            buf.set_string(x + w - sw.width() as u16, y, sw, btn);
            hits.push((Rect::new(x, y, w, 1), Hit::Run("orchestrate".into())));
            y += 1;
        }
        if y < bottom {
            let on = t.meta.python;
            let (m, ms) = if on { ("λ", dim.fg(pal.ok)) } else { ("λ", dim) };
            buf.set_string(x, y, m, ms);
            buf.set_string(x + 2, y, fit("Python: one tool, a kernel that remembers", wu.saturating_sub(8)), ink);
            let sw = if on { " on " } else { " off " };
            buf.set_string(x + w - sw.width() as u16, y, sw, btn);
            hits.push((Rect::new(x, y, w, 1), Hit::Run("python".into())));
            y += 1;
        }
        if y < bottom {
            let own = !t.meta.native;
            buf.set_string(x, y, "⚒", if own { dim.fg(pal.ok) } else { dim });
            buf.set_string(x + 2, y, fit("kiln tools and prompt (off: the CLI's own)", wu.saturating_sub(8)), ink);
            let sw = if own { " on " } else { " off " };
            buf.set_string(x + w - sw.width() as u16, y, sw, btn);
            hits.push((Rect::new(x, y, w, 1), Hit::Run("native".into())));
            y += 1;
        }
        if y < bottom {
            let rev = app.harness_revision_for(root);
            let label = match rev {
                Some(v) => format!("Learns · harness v{v}"),
                None => "Learns from this room".into(),
            };
            buf.set_string(x, y, "✦", dim.fg(pal.ok));
            buf.set_string(x + 2, y, fit(&label, wu.saturating_sub(4)), ink);
            y += 1;
        }
        if y < bottom {
            let on = t.meta.octopus.on;
            let open = t.meta.octopus.goals.iter().filter(|g| !g.done).count();
            let label = if on && open > 0 {
                format!("Octopus: {open} open")
            } else {
                "Octopus: goals, triggers and workers".into()
            };
            buf.set_string(x, y, if on { "◈" } else { "◇" }, if on { dim.fg(pal.ok) } else { dim });
            buf.set_string(x + 2, y, fit(&label, wu.saturating_sub(8)), ink);
            let sw = if on { " on " } else { " off " };
            buf.set_string(x + w - sw.width() as u16, y, sw, btn);
            hits.push((Rect::new(x, y, w, 1), Hit::Run("octopus".into())));
            y += 1;
        }
        y += 1;
    }

    // Running: commands the agent left going.
    if !t.procs.is_empty() {
        section(buf, &mut y, format!("RUNNING  {}", t.procs.len()));
        for (key, cmd, since) in &t.procs {
            if y + 1 >= bottom {
                break;
            }
            let right = format!("{}  ■ stop", clock(since.elapsed().as_secs()));
            row(buf, y, SPIN[(step % 8) as usize], dim.fg(pal.beacon), cmd, &right);
            hits.push((Rect::new(x + w - 6, y, 6, 1), Hit::StopProc(root, key.clone())));
            y += 1;
            // Its newest output line, read once a second while this sheet is up.
            if let Some((_, last)) = t.proc_tail.get(key).filter(|l| !l.1.is_empty()) {
                if y + 1 < bottom {
                    buf.set_string(x + 2, y, fit(&format!("› {last}"), wu.saturating_sub(2)), dim);
                    y += 1;
                }
            }
        }
        y += 1;
    }

    // Plan: the agent's own checklist.
    if !t.plan.is_empty() {
        let done = t.plan.iter().filter(|p| p.1 == 2).count();
        section(buf, &mut y, format!("PLAN  {done}/{}", t.plan.len()));
        // Long plans fold around the step in progress.
        let cur = t.plan.iter().position(|p| p.1 != 2).unwrap_or(t.plan.len().saturating_sub(1));
        let room = (bottom.saturating_sub(y + 8) as usize).clamp(3, 10);
        let first = cur.saturating_sub(room / 3).min(t.plan.len().saturating_sub(room));
        if first > 0 && y < bottom {
            buf.set_string(x + 2, y, format!("{first} earlier"), dim);
            y += 1;
        }
        for (k, (step_s, st)) in t.plan.iter().enumerate().skip(first).take(room) {
            if y >= bottom {
                break;
            }
            let (m, ms) = match st { 2 => ("✓", dim.fg(pal.ok)), 1 => ("▸", dim.fg(pal.beacon)), _ => ("○", dim) };
            buf.set_string(x, y, m, ms);
            let st2 = if *st == 2 { dim } else if *st == 1 { ink.add_modifier(Modifier::BOLD) } else { ink };
            buf.set_string(x + 2, y, fit(step_s, wu.saturating_sub(2)), st2);
            y += 1;
            let _ = k;
        }
        let later = t.plan.len().saturating_sub(first + room);
        if later > 0 && y < bottom {
            buf.set_string(x + 2, y, format!("{later} later"), dim);
            y += 1;
        }
        y += 1;
    }

    // Subagents: running first; finished ones fold.
    let lanes = app.lanes(t.meta.id);
    let (mut subs, sides): (Vec<usize>, Vec<usize>) = lanes.into_iter().partition(|&j| app.threads[j].meta.lane.is_some());
    if !subs.is_empty() {
        subs.sort_by_key(|&j| !(app.threads[j].busy || app.threads[j].starting));
        let busy = subs.iter().filter(|&&j| app.threads[j].busy || app.threads[j].starting).count();
        section(buf, &mut y, format!("SUBAGENTS  {busy} running · {} total", subs.len()));
        let show = if busy > 0 { busy.max(3) } else { 4 };
        for &j in subs.iter().take(show) {
            if y >= bottom {
                break;
            }
            let l = &app.threads[j];
            let (m, ms) = if l.busy || l.starting {
                (SPIN[((step + j as u64) % 8) as usize], dim.fg(pal.beacon))
            } else if l.stopped {
                ("■", dim)
            } else if l.meta.done == Some(false) || l.failed {
                ("✗", dim.fg(pal.ember))
            } else {
                ("✓", dim.fg(pal.ok))
            };
            // Claude stops one subagent by its task; codex interrupts that child thread's turn.
            let stoppable = (l.busy || l.starting) && matches!(t.meta.kind, crate::provider::Kind::Claude | crate::provider::Kind::Codex);
            let stop = if stoppable { "  ■ stop" } else { "" };
            let right = format!("{}  {}{stop}", l.meta.model.clone().unwrap_or_default(), clock(l.since.elapsed().as_secs()));
            row(buf, y, m, ms, &l.meta.title, right.trim());
            hits.push((Rect::new(x, y, w, 1), Hit::Focus(j)));
            if stoppable {
                hits.push((Rect::new(x + w - 6, y, 6, 1), Hit::StopLane(root, l.meta.lane.clone().unwrap_or_default())));
            }
            y += 1;
        }
        if subs.len() > show && y < bottom {
            buf.set_string(x + 2, y, format!("{} finished", subs.len() - show), dim);
            y += 1;
        }
        y += 1;
    }

    // Side chats and forks.
    section(buf, &mut y, if sides.is_empty() { "SIDE CHATS".into() } else { format!("SIDE CHATS  {}", sides.len()) });
    for &j in sides.iter().rev().take(6) {
        if y >= bottom {
            break;
        }
        let l = &app.threads[j];
        let (m, ms) = if l.busy || l.starting { (SPIN[(step % 8) as usize], dim.fg(pal.beacon)) } else if l.unread { ("●", dim.fg(pal.glow)) } else { ("◇", dim) };
        row(buf, y, m, ms, &l.meta.title, &clock(l.since.elapsed().as_secs()));
        hits.push((Rect::new(x, y, w, 1), Hit::Focus(j)));
        y += 1;
    }
    if sides.is_empty() && y < bottom {
        buf.set_string(x, y, fit("No side chats yet.", wu), dim);
        y += 1;
    }
    let _ = y;
    hits
}

/// One thread: a header band, then the transcript in strata.
fn draw_pane(buf: &mut Buffer, r: Rect, app: &mut App, i: usize, active: bool, mode: Tabs, pal: &Pal) {
    app.ensure_loaded(i);
    let step = app.step();
    let width = r.width;
    let header = Rect::new(r.x, r.y, width, 1);
    let tabs = r.height > 6 && lane_tabs(buf, Rect::new(r.x, r.y + 1, width, 1), app, i, mode, pal);
    let skip = 1 + tabs as u16;
    let body = Rect::new(r.x, r.y + skip, width, r.height.saturating_sub(skip));
    let in_focus = i == app.focus;
    let lightv = light(&app.threads[i], app);
    let t = &mut app.threads[i];
    let hue = pal.hue(&t.meta.kind);
    let who = t.meta.kind.name().to_string();

    // Header band.
    let band = if in_focus || active { pal.wall } else { pal.ground };
    let hs = Style::new().bg(band).fg(pal.ink);
    buf.set_string(header.x, header.y, " ".repeat(r.width as usize), hs);
    let _ = lightv;
    let (mark, mst) = state_mark(t, step, pal, hs);
    buf.set_string(header.x + 1, header.y, mark, mst);
    let mut x = header.x + 3;
    let title_st = if in_focus { hs.add_modifier(Modifier::BOLD) } else { hs.fg(pal.dim) };
    let title = fit(&t.meta.title, (header.width as usize * 2 / 5).clamp(12, 40));
    buf.set_string(x, header.y, &title, title_st);
    x += title.width() as u16 + 2;
    let mut meta: Vec<String> = Vec::new();
    if t.asleep {
        meta.push("asleep".into());
    }
    if let Some(b) = &t.meta.branch {
        meta.push(format!("⑂ {b}"));
    }
    if t.meta.bili {
        meta.push("bili".into());
    }
    let mut groups: Vec<Vec<Span>> = Vec::new();
    if let Some((used, size)) = t.ctx.filter(|c| c.1 > 0) {
        let pct = (used * 100 / size).min(100);
        let cells = 8usize;
        let fill = ((pct as usize * cells) + 50) / 100;
        groups.push(vec![
            Span::styled(" ctx ", hs.fg(pal.dim)),
            Span::styled("━".repeat(fill), hs.fg(if pct > 85 { pal.ember } else { pal.ink })),
            Span::styled("━".repeat(cells - fill), hs.fg(pal.haze)),
            Span::styled(format!(" {pct}% "), hs.fg(pal.dim)),
        ]);
    }
    if let Some(u) = t.usage.as_ref().or(t.quota.as_ref()) {
        groups.push(vec![Span::styled(format!(" {u} "), hs.fg(pal.dim))]);
    }
    // What this room has used: dollars where the agent prices it, else tokens.
    // After a provider switch, the current agent's spend leads and what the
    // earlier agents cost follows, dimmed, so nothing is silently reset.
    let now_spend = t.meta.spend - t.meta.prior;
    let spent = match (now_spend, t.meta.tokens) {
        (c, _) if c >= 0.005 => Some(format!("${c:.2}")),
        (_, n) if n > 0 && t.meta.prior < 0.005 => Some(format!("{} tok", crate::usage::tokens(n))),
        _ => None,
    };
    let spend_first = spent.is_some() || t.meta.prior >= 0.005;
    if spend_first {
        let mut g = Vec::new();
        if let Some(s) = spent {
            g.push(Span::styled(s, hs.fg(pal.ink)));
        }
        // Agents that report no cost show only what came before the switch.
        if t.meta.prior >= 0.005 {
            g.push(Span::styled(format!(" +${:.2} before", t.meta.prior), hs.fg(pal.dim)));
        }
        groups.insert(0, g);
    }
    let cwd = t.meta.cwd.clone();
    let app_auto = app.auto_of(i);
    let t = &mut app.threads[i];
    let mut lead: Vec<(String, Style, Hit)> = Vec::new();
    if app_auto {
        lead.push(("⚡ full access".into(), hs.fg(pal.signal), Hit::Run("auto".into())));
    } else if t.meta.lane.is_none() {
        lead.push(("asks first".into(), hs.fg(pal.dim), Hit::Run("auto".into())));
    }
    if t.meta.orchestrate && t.meta.parent.is_none() && t.delegated.is_none() {
        lead.push(("◈ orchestrator".into(), hs.fg(pal.ok), Hit::Run("orchestrate".into())));
    }
    if t.meta.python && t.meta.parent.is_none() && t.delegated.is_none() {
        lead.push(("λ python".into(), hs.fg(pal.ok), Hit::Run("python".into())));
    }
    if t.meta.octopus.on && t.meta.parent.is_none() && t.delegated.is_none() {
        lead.push(("octopus".into(), hs.fg(pal.ok), Hit::Run("octopus".into())));
    }
    let lead_w: usize = lead.iter().map(|l| l.0.width()).sum::<usize>() + lead.len().saturating_sub(1) * 2;
    let keep = (x as usize - header.x as usize) + lead_w + 4;
    let mut right: Vec<Span> = Vec::new();
    let mut rw = 0usize;
    let mut spend_w = None;
    for (gi, g) in groups.into_iter().enumerate() {
        let w: usize = g.iter().map(|s| s.content.width()).sum();
        let sep = usize::from(rw > 0);
        if keep + rw + sep + w < header.width as usize {
            if gi == 0 && spend_first {
                spend_w = Some(w);
            }
            if sep > 0 {
                right.push(Span::styled(" ", hs));
                rw += 1;
            }
            rw += w;
            right.extend(g);
        }
    }
    let sep_w = if !lead.is_empty() && rw > 0 { 3usize } else { 0 };
    let reserved = rw + sep_w + lead_w + 3;
    let room = (header.right().saturating_sub(x) as usize).saturating_sub(reserved).max(
        (header.right().saturating_sub(x) as usize).saturating_sub(rw + 2).min(10),
    );
    let meta = fit(&meta.join(" · "), room);
    if !meta.is_empty() {
        buf.set_string(x, header.y, &meta, hs.fg(pal.dim));
    }
    let ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
    let head_end = if meta.is_empty() { header.x + 3 + title.width() as u16 } else { x + meta.width() as u16 };
    app.hits.push((Rect::new(header.x + 3, header.y, head_end.saturating_sub(header.x + 3), 1), Hit::Key(ctrl_p)));
    if let Some(w) = spend_w {
        app.hits.push((Rect::new(header.right() - rw as u16 - 1, header.y, w as u16, 1), Hit::Run("cost".into())));
    }
    if rw > 0 {
        buf.set_line(header.right() - rw as u16 - 1, header.y, &Line::from(right), rw as u16);
    }
    let mut lx = header.right().saturating_sub(rw as u16 + 1);
    if !lead.is_empty() && rw > 0 && lx >= x + meta.width() as u16 + 5 {
        lx -= 3;
        buf.set_string(lx, header.y, " · ", hs.fg(pal.haze));
    }
    let mut first_lead = true;
    for (label, st, hit) in lead.into_iter().rev() {
        let w = label.width() as u16;
        let gap = if first_lead { 0 } else { 2 };
        if lx < x + meta.width() as u16 + w + gap + 2 {
            break;
        }
        lx -= w + gap;
        buf.set_string(lx, header.y, &label, st);
        app.hits.push((Rect::new(lx, header.y, w, 1), hit));
        first_lead = false;
    }

    // Body.
    if body.height == 0 {
        return;
    }
    // The reading column: a gutter of verbs on the left, text capped at a
    // readable measure, centred in whatever width the pane has.
    let Reading { x: rx, gutter: g, text: width } = reading(body);
    let spine = g > 0;
    let margin = rx + g - body.x;
    app.sel_regions.push(body);
    app.sel_regions.push(Rect::new(body.x + margin, body.y, width, body.height));
    let n = t.blocks.len();
    if n == 0 && !t.busy && in_focus && t.meta.parent.is_none() && app.input.is_empty()
        && body.height >= 9 && body.width >= 48 && matches!(app.view, View::Chat) {
        let left = rx + g;
        let top = body.y + (body.height / 4).min(5);
        let heading = cwd.file_name().and_then(|n| n.to_str()).unwrap_or("Project");
        let label = fit(heading, width as usize - 3);
        buf.set_string(left, top, label, Style::new().fg(pal.ink).add_modifier(Modifier::BOLD));
        let actions = [
            ("Explain this project", "Trace the main entry point and explain how the major pieces fit together. Reference the source files."),
            ("Review the latest commit", "Review the latest commit for correctness and missing tests. Cite the files and lines behind each finding."),
        ];
        for (k, (label, draft)) in actions.iter().enumerate() {
            let y = top + 2 + 2 * k as u16;
            let w = width.saturating_sub(4).min(42);
            let button = Rect::new(left, y, w, 1);
            let st = Style::new().fg(pal.ink).bg(pal.wall);
            buf.set_style(button, st);
            buf.set_string(left + 1, y, label, st);
            buf.set_string(button.right() - 2, y, "↗", st.fg(pal.beacon));
            app.hits.push((button, Hit::Type((*draft).into())));
        }
    }
    if let Some(target) = t.jump_block {
        if target < t.blocks.len() {
            if crate::app::work_block(&t.blocks[target]) {
                let head = crate::app::fold_anchor(&t.blocks, target);
                t.open.insert(head);
                if matches!(t.blocks[target], Block::Thinking(_)) && head != target {
                    t.open.insert(target);
                }
            }
        }
    }
    // A finished stretch of work folds to one step line. Thoughts and permission
    // lines belong to that stretch. A click opens it.
    let plan = fold_plan(t);
    for (k, f) in plan.iter().enumerate() {
        t.refold(k, f.sig());
    }
    // The live dig line under the last block while the agent works.
    let live = t.busy || t.starting;
    let view = body.height as usize;
    // Measure from the bottom up, only as far as the view reaches. Scrolled to the
    // newest turn, a 3,000-block thread costs the same as a 3-block one.
    // Hold the view still while it is scrolled up and lines arrive below it:
    // whatever grew under the old bottom block is added to the scroll.
    let total_turns = t.turns;
    let bottom = |t: &mut crate::app::Thread, from: usize| -> usize {
        let mut sum = 0;
        for k in (from..n).rev() {
            let streaming = t.busy && k + 1 == n;
            sum += t.height(k, width, streaming, |b| render_fold(b, &plan[k], width, pal, hue, spine), |s| md::render(s, width as usize, pal)) + gap_before(&t.blocks, k);
        }
        sum
    };
    let (tn0, th0, tw0) = t.tail;
    if n > 0 {
        if t.scroll > 0 && tw0 == width && tn0 > 0 && tn0 <= n {
            let grown = bottom(t, tn0 - 1).saturating_sub(th0);
            if grown > 0 {
                t.scroll += grown;
                t.shown += grown as f32;
                t.newer += grown;
            }
        }
        let h_last = bottom(t, n - 1);
        t.tail = (n, h_last, width);
        if let Some(mut target) = t.jump_block.take() {
            target = target.min(n - 1);
            while target > 0 && matches!(plan[target], Fold::Hide) {
                target -= 1;
            }
            let below = if target + 1 < n { bottom(t, target + 1) } else { 0 } + if live { 2 } else { 0 };
            let streaming = t.busy && target + 1 == n;
            let target_h = t.height(target, width, streaming, |b| render_fold(b, &plan[target], width, pal, hue, spine), |s| md::render(s, width as usize, pal))
                + gap_before(&t.blocks, target);
            let target_scroll = (below + target_h).saturating_sub(view);
            t.scroll = target_scroll;
            t.shown = target_scroll as f32;
            t.newer = 0;
        }
    }
    let want = t.scroll.max(t.shown.ceil() as usize) + view;
    let mut acc = if live { 2 } else { 0 };
    let mut top = n;
    let mut vis: Vec<(usize, usize)> = Vec::new();
    let mut tn = total_turns; // turn number of block `top` (users in 0..=top)
    while top > 0 && acc < want {
        top -= 1;
        let streaming = t.busy && top + 1 == n;
        if matches!(t.blocks[top], Block::User(_)) {
            tn -= 1;
        }
        let h = t.height(top, width, streaming, |b| render_fold(b, &plan[top], width, pal, hue, spine), |s| md::render(s, width as usize, pal))
            + gap_before(&t.blocks, top);
        acc += h;
        vis.push((top, h));
    }
    vis.reverse();
    if top == 0 {
        let max_scroll = acc.saturating_sub(view);
        t.scroll = t.scroll.min(max_scroll);
        t.shown = t.shown.min(max_scroll as f32);
    }
    let scroll = t.shown.round() as usize;
    let end = acc - scroll.min(acc);
    let start = end.saturating_sub(view);
    let mut turn = tn;

    let mut line_no = 0usize;
    let mut y = body.y + u16::from(acc + 2 < view);
    let mut top_turn = 0usize;
    let mut first_drawn = usize::MAX;
    let mut last_drawn = 0;
    for &(k, h) in &vis {
        if matches!(t.blocks[k], Block::User(_)) {
            turn += 1;
        }
        if line_no + h <= start {
            line_no += h;
            continue;
        }
        if line_no >= end {
            break;
        }
        if top_turn == 0 {
            top_turn = turn.max(1);
        }
        first_drawn = first_drawn.min(k);
        last_drawn = k;
        let gap = gap_before(&t.blocks, k);
        let streaming = t.busy && k + 1 == n;
        // Code blocks in replies copy on click: count runs of code lines.
        let reply = matches!(t.blocks[k], Block::Assistant(_));
        let image_path = match &t.blocks[k] {
            Block::Image(path) => Some(path.clone()),
            _ => None,
        };
        let label = if spine { spine_label(&t.blocks, k, &who, hue, pal) } else { None };
        let has_md = matches!(t.blocks[k], Block::Assistant(_) | Block::User(_) | Block::Notice(_));
        let lines = t.lines(k, width, streaming, |b| render_fold(b, &plan[k], width, pal, hue, spine), |s| md::render(s, width as usize, pal));
        // Only the visible slice of the block is touched.
        let (j0, j1) = (start.saturating_sub(line_no).min(h), (end - line_no).min(h));
        for j in j0..j1 {
            if j >= gap {
                if let Some(l) = lines.get(j - gap) {
                    buf.set_line(body.x + margin, y, l, width);
                }
                if let Some((text, at, st)) = &label {
                    if j - gap == *at {
                        let w = text.width() as u16;
                        // A running tool's mark turns instead of sitting still.
                        let text = if text == "◌" { SPIN[(step % 8) as usize] } else { text.as_str() };
                        buf.set_string((rx + g).saturating_sub(w + 2), y, text, *st);
                    }
                }
            }
            if j == gap && plan[k].folds() {
                app.hits.push((Rect::new(body.x + margin, y, width, 1), Hit::Fold { room: i, block: k }));
            }
            if reply && j >= gap && lines.get(j - gap).is_some_and(|l| md::is_code(l, pal)) {
                app.hits.push((Rect::new(body.x + margin, y, width, 1), Hit::Code { room: i, block: k, line: j - gap, width }));
            }
            if j >= gap && has_md && let Some(l) = lines.get(j - gap) {
                let mut cx = body.x + margin;
                let max_x = body.x + margin + width;
                for s in &l.spans {
                    let sw = s.content.width() as u16;
                    if sw > 0 && cx < max_x {
                        let rect = Rect::new(cx, y, sw.min(max_x - cx), 1);
                        if s.style.add_modifier.contains(Modifier::UNDERLINED) {
                            let rel_col = cx.saturating_sub(body.x + margin);
                            app.hits.push((rect, Hit::ChatLink { room: i, block: k, line: j - gap, width, col: rel_col }));
                        } else if s.style.bg == Some(pal.code_bg) && looks_like_file_span(&s.content) {
                            app.hits.push((rect, Hit::ChatFile { room: i, text: s.content.to_string() }));
                        }
                    }
                    cx = cx.saturating_add(sw);
                }
            }
            if let Some(path) = &image_path
                && j == gap
            {
                app.hits.push((Rect::new(body.x + margin, y, width, 1), Hit::PreviewImage(path.clone())));
            }
            y += 1;
        }
        line_no += h;
    }
    if first_drawn != usize::MAX {
        t.evict(first_drawn.saturating_sub(64)..last_drawn + 64);
    }
    if live && end > line_no + 1 {
        let secs = t.since.elapsed().as_secs();
        let word = if t.starting { format!("waking {} {:.1}s", t.meta.kind.name(), t.since.elapsed().as_secs_f32()) } else { format!("working {}", clock(secs)) };
        let ly = y + 1;
        if ly < body.bottom() {
            let sx = if spine { rx + g - 3 } else { body.x + margin };
            let tx = if spine { rx + g } else { sx + 2 };
            buf.set_string(sx, ly, SPIN[(step % 8) as usize], Style::new().fg(pal.beacon));
            shimmer(buf, tx, ly, &word, step, pal);
            if !t.queue.is_empty() {
                let q = format!("· {} queued", t.queue.len());
                buf.set_string(tx + word.width() as u16 + 2, ly, q, Style::new().fg(pal.dim));
            }
        }
    }
    if t.scroll > 0 || scroll > 0 {
        // Scrollbar on the right edge: click the track to jump, drag the thumb.
        let total = if top == 0 { acc } else { t.rough_total(width).max(acc) };
        let max = total.saturating_sub(view);
        if max > 0 && body.height >= 4 {
            let bx = body.right() - 1;
            let hh = body.height;
            let thumb = ((view * hh as usize) / total.max(1)).clamp(1, hh as usize) as u16;
            let room_for = hh - thumb;
            let from_top = max.saturating_sub(scroll.min(max));
            let ty = body.y + ((from_top * room_for as usize) / max.max(1)) as u16;
            for yy in body.y..body.bottom() {
                let on = yy >= ty && yy < ty + thumb;
                buf.set_string(bx, yy, if on { "┃" } else { "│" }, Style::new().fg(if on { pal.ink } else { pal.wall }));
            }
            app.hits.push((Rect::new(bx, body.y, 1, hh), Hit::Bar { room: i, y: body.y, h: hh, max }));
        }
        // The way back down: newest first if lines arrived while away.
        let s = if t.newer > 0 { format!(" ↓ {} new ", t.newer) } else { " ↓ bottom ".to_string() };
        let w = s.width() as u16;
        let x = body.right().saturating_sub(w + 2);
        let yb = body.bottom() - 1;
        buf.set_string(x, yb, s, Style::new().fg(pal.ground).bg(if t.newer > 0 { pal.beacon } else { pal.ink }).add_modifier(Modifier::BOLD));
        app.hits.push((Rect::new(x, yb, w, 1), Hit::Bottom(i)));
        if total_turns > 0 {
            let s = format!(" layer {top_turn} of {total_turns} ");
            let x = body.right().saturating_sub(s.width() as u16 + 2);
            buf.set_string(x, body.y, s, Style::new().fg(pal.ink).bg(pal.haze));
        }
    }
}

fn gap_before(blocks: &[Block], i: usize) -> usize {
    if i == 0 {
        return 0;
    }
    let tool = |b: &Block| matches!(b, Block::Tool { .. } | Block::Thinking(_) | Block::Notice(_));
    match (&blocks[i - 1], &blocks[i]) {
        (Block::User(_), Block::Image(_)) | (Block::Image(_), Block::Image(_)) => 0,
        (a, b) if tool(a) && tool(b) => 0,
        // A new turn gets air above it.
        (_, Block::User(_)) => 2,
        _ => 1,
    }
}

/// Where the transcript sits in a pane: `x` is the left edge of the gutter,
/// `gutter` its width (0 when the pane is too narrow for one) and `text` the
/// width lines are wrapped to.
struct Reading {
    x: u16,
    gutter: u16,
    text: u16,
}

const GUTTER: u16 = 11;
const MEASURE: u16 = 107;

fn reading(body: Rect) -> Reading {
    // One column on the right stays free for the scrollbar.
    let avail = body.width.saturating_sub(2);
    if avail < 60 {
        return Reading { x: body.x + 2, gutter: 0, text: body.width.saturating_sub(4).max(10) };
    }
    let col = avail.min(GUTTER + MEASURE);
    let x = body.x + 1 + (avail - col) / 2;
    Reading { x, gutter: GUTTER, text: col - GUTTER }
}

/// Tool name for the transcript, whole: `mcp__kiln__todo_add` → `todo add`.
fn tool_verb(title: &str) -> String {
    let last = title.rsplit("__").next().unwrap_or(title);
    let last = last.rsplit('.').next().unwrap_or(last);
    let v = last.replace('_', " ");
    // ACP agents title MCP calls "run mcp <server> <tool>": the tool is the verb.
    let v = match v.strip_prefix("run mcp ").or_else(|| v.strip_prefix("mcp ")) {
        Some(rest) => rest.split_once(' ').map_or(rest, |(_, tool)| tool).to_string(),
        None => v,
    };
    match v.as_str() {
        "toolsearch" => "load tool".into(),
        "sendmessage" => "message".into(),
        "agent" | "task" => "subagent".into(),
        "todowrite" => "plan".into(),
        "webfetch" => "fetch".into(),
        "websearch" => "search".into(),
        "exitplanmode" => "plan ready".into(),
        "askuserquestion" => "asks you".into(),
        _ => v,
    }
}


/// The gutter label for block `k`: text, which of the block's lines it sits on, style.
fn spine_label(blocks: &[Block], k: usize, who: &str, hue: Color, pal: &Pal) -> Option<(String, usize, Style)> {
    let prev = k.checked_sub(1).and_then(|p| blocks.get(p));
    match &blocks[k] {
        Block::User(_) => Some(("you".into(), 1, Style::new().fg(pal.dim))),
        Block::Image(_) => None,
        Block::Assistant(_) => {
            // The speaker's name heads each reply; tools in between don't change who's talking.
            if matches!(prev, Some(Block::Assistant(_))) {
                return None;
            }
            Some((fit(who, (GUTTER - 2) as usize), 0, Style::new().fg(hue).add_modifier(Modifier::BOLD)))
        }
        Block::Thinking(_) => Some(("thinks".into(), 0, Style::new().fg(pal.haze))),
        Block::Tool { state, .. } => {
            let (g, c) = match state {
                ToolState::Running => ("◌", pal.beacon),
                ToolState::Ok => ("✓", pal.dim),
                ToolState::Failed => ("✕", pal.ember),
            };
            Some((g.to_string(), 0, Style::new().fg(c)))
        }
        Block::Notice(_) => Some(("·".into(), 0, Style::new().fg(pal.haze))),
        Block::Error(_) => Some(("error".into(), 0, Style::new().fg(pal.ember).add_modifier(Modifier::BOLD))),
    }
}

/// How a block shows in the transcript.
enum Fold {
    Show,
    Repeat(usize),
    Hide,
    Head { n: usize, summary: String, failed: usize, open: bool, repeat: usize },
    Think { open: bool },
}

impl Fold {
    fn sig(&self) -> u64 {
        match self {
            Fold::Show => 0,
            Fold::Hide => 1,
            Fold::Think { open } => 2 + *open as u64,
            Fold::Head { n, failed, open, repeat, .. } => {
                4 + *open as u64
                    + ((*n as u64) << 8)
                    + ((*failed as u64) << 28)
                    + ((*repeat as u64) << 46)
            }
            Fold::Repeat(c) => 6 + ((*c as u64) << 8),
        }
    }
    fn folds(&self) -> bool {
        matches!(self, Fold::Head { .. } | Fold::Think { .. })
    }
}

/// What the row should say. `use_tool` / `kiln__read` is just "Read"; a real path or command stays.
fn tool_face(title: &str, detail: &str) -> (String, String) {
    if let Some(name) = crate::app::kiln_name_in(title, detail) {
        let verb = crate::app::kiln_label(name).map(str::to_string).unwrap_or_else(|| tool_verb(name));
        let shown = if matches!(title, "use_tool" | "search_tool") { String::new() } else { detail.to_string() };
        return (verb, shown);
    }
    (tool_verb(title), detail.to_string())
}

fn tool_is_bash(title: &str, detail: &str) -> bool {
    matches!(title, "run" | "bash" | "Bash") || crate::app::kiln_name_in(title, detail) == Some("bash")
}

fn tool_repeat_key(b: &Block) -> Option<(String, String)> {
    let Block::Tool { title, detail, state: ToolState::Ok, output, .. } = b else {
        return None;
    };
    if tool_is_bash(title, detail) && output.lines().any(|l| !l.trim().is_empty()) {
        return None;
    }
    Some((title.clone(), one_line(detail, 400).trim().to_string()))
}

/// Groups of identical tools, as ranges into `idxs` (tool positions in the thread).
fn tool_groups_at(blocks: &[Block], idxs: &[usize]) -> Vec<(usize, usize)> {
    let mut groups = Vec::new();
    let mut i = 0;
    while i < idxs.len() {
        let start = i;
        if let Some(key) = tool_repeat_key(&blocks[idxs[i]]) {
            i += 1;
            while i < idxs.len() && tool_repeat_key(&blocks[idxs[i]]).as_ref() == Some(&key) {
                i += 1;
            }
        } else {
            i += 1;
        }
        groups.push((start, i));
    }
    groups
}

fn tool_summary<'a>(run: impl IntoIterator<Item = &'a Block>) -> (String, usize) {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut failed = 0;
    for b in run {
        if let Block::Tool { title, detail, state, .. } = b {
            let v = tool_face(title, detail).0;
            match counts.iter_mut().find(|c| c.0 == v) {
                Some(c) => c.1 += 1,
                None => counts.push((v, 1)),
            }
            failed += usize::from(matches!(state, ToolState::Failed));
        }
    }
    counts.sort_by(|x, y| y.1.cmp(&x.1));
    let summary = counts.iter().map(|(v, c)| if *c > 1 { format!("{v} {c}") } else { v.clone() }).collect::<Vec<_>>().join(" · ");
    (summary, failed)
}

fn apply_groups_at(plan: &mut [Fold], idxs: &[usize], groups: &[(usize, usize)], from: usize, to: usize) {
    for &(gs, ge) in groups.iter().take(to).skip(from) {
        let len = ge - gs;
        if len > 1 {
            plan[idxs[gs]] = Fold::Repeat(len);
            for &i in &idxs[gs + 1..ge] {
                plan[i] = Fold::Hide;
            }
        }
    }
}

fn fold_plan(t: &crate::app::Thread) -> Vec<Fold> {
    let n = t.blocks.len();
    let open = |k: usize| t.open_all || t.open.contains(&k);
    let mut plan: Vec<Fold> = (0..n).map(|_| Fold::Show).collect();
    let mut k = 0;
    while k < n {
        if crate::app::work_block(&t.blocks[k]) {
            let a = k;
            while k < n && crate::app::work_block(&t.blocks[k]) {
                k += 1;
            }
            // Thoughts and "wants to" lines sit between the tools. They are the same
            // stretch of work, or a finished turn never collapses.
            fold_work(&mut plan, &t.blocks, a, k, t.busy, &open);
        } else {
            k += 1;
        }
    }
    plan
}

fn fold_work(plan: &mut [Fold], blocks: &[Block], a: usize, end: usize, busy: bool, open: &impl Fn(usize) -> bool) {
    let idxs: Vec<usize> = (a..end).filter(|&i| matches!(blocks[i], Block::Tool { .. })).collect();
    if idxs.is_empty() {
        for i in a..end {
            if matches!(blocks[i], Block::Thinking(_)) && !(busy && i + 1 == blocks.len()) {
                plan[i] = Fold::Think { open: open(i) };
            }
        }
        return;
    }
    for i in a..end {
        if let Block::Notice(text) = &blocks[i] {
            if crate::app::permission_notice(text) {
                plan[i] = Fold::Hide;
            }
        }
    }
    let groups = tool_groups_at(blocks, &idxs);
    let running = idxs.iter().any(|&i| matches!(blocks[i], Block::Tool { state: ToolState::Running, .. }));
    let live = running || (busy && end == blocks.len());
    let (head_tools, tail_group) = if !live {
        if idxs.len() >= 3 { (idxs.len(), groups.len()) } else { (0, 0) }
    } else {
        let first_running = groups.iter().position(|&(gs, ge)| {
            idxs[gs..ge].iter().any(|&i| matches!(blocks[i], Block::Tool { state: ToolState::Running, .. }))
        });
        let mut tail_group = groups.len().saturating_sub(2);
        if let Some(rg) = first_running {
            tail_group = tail_group.min(rg);
        }
        let split = if tail_group > 0 { groups[tail_group].0 } else { 0 };
        if split >= 3 { (split, tail_group) } else { (0, 0) }
    };
    if head_tools == 0 {
        for i in a..end {
            if matches!(blocks[i], Block::Thinking(_)) && !(busy && i + 1 == blocks.len()) {
                plan[i] = Fold::Think { open: open(i) };
            }
        }
        apply_groups_at(plan, &idxs, &groups, 0, groups.len());
        return;
    }
    let head_at = idxs[0];
    let (summary, failed) = tool_summary(idxs[..head_tools].iter().map(|&i| &blocks[i]));
    let o = open(head_at);
    let repeat = groups[0].1 - groups[0].0;
    plan[head_at] = Fold::Head { n: head_tools, summary, failed, open: o, repeat };
    let tail_block = idxs.get(head_tools).copied().unwrap_or(end);
    if o {
        let first_end = groups[0].1.min(head_tools);
        for &i in &idxs[1..first_end] {
            plan[i] = Fold::Hide;
        }
        apply_groups_at(plan, &idxs, &groups, 1, tail_group);
        for i in a..tail_block {
            if i != head_at && matches!(blocks[i], Block::Thinking(_)) {
                plan[i] = Fold::Think { open: open(i) };
            }
        }
    } else {
        for i in a..tail_block {
            if i != head_at {
                plan[i] = Fold::Hide;
            }
        }
    }
    apply_groups_at(plan, &idxs, &groups, tail_group, groups.len());
    for i in tail_block..end {
        if matches!(blocks[i], Block::Thinking(_)) && !(busy && i + 1 == blocks.len()) {
            plan[i] = Fold::Think { open: open(i) };
        }
    }
}

fn render_fold(b: &Block, f: &Fold, width: u16, pal: &Pal, hue: Color, spine: bool) -> Vec<Line<'static>> {
    let w = width as usize;
    let lead = if spine { "" } else { "  " };
    match f {
        Fold::Show => render_block(b, width, pal, hue, spine),
        Fold::Repeat(repeat) => render_block_repeat(b, *repeat, width, pal, hue, spine),
        Fold::Hide => Vec::new(),
        Fold::Head { n, summary, failed, open, repeat } => {
            let arrow = if *open { "▾" } else { "▸" };
            let head = format!("{lead}{arrow} {n} steps  ");
            let mut spans = vec![Span::styled(head.clone(), Style::new().fg(mix(pal.ink, pal.dim, 0.3)))];
            let mut room = w.saturating_sub(head.width());
            if *failed > 0 {
                let f = format!("{failed} failed · ");
                room = room.saturating_sub(f.width());
                spans.push(Span::styled(f, Style::new().fg(pal.ember)));
            }
            let tail = if *open { "fold".to_string() } else { summary.clone() };
            spans.push(Span::styled(fit(&tail, room), Style::new().fg(pal.dim)));
            let mut out = vec![Line::from(spans)];
            if *open {
                out.extend(render_block_repeat(b, *repeat, width, pal, hue, spine));
            }
            out
        }
        Fold::Think { open } => {
            let Block::Thinking(text) = b else { return render_block(b, width, pal, hue, spine) };
            let st = Style::new().fg(pal.dim).add_modifier(Modifier::ITALIC);
            let words = text.split_whitespace().count();
            if !*open {
                let flat = one_line(text, 100_000);
                let tag = format!("  {words} words");
                let room = w.saturating_sub(lead.width() + 2 + tag.width());
                return vec![Line::from(vec![
                    Span::styled(format!("{lead}▸ "), Style::new().fg(pal.dim)),
                    Span::styled(fit(flat.trim(), room), st),
                    Span::styled(tag, Style::new().fg(pal.haze)),
                ])];
            }
            let mut out = vec![Line::from(vec![
                Span::styled(format!("{lead}▾ "), Style::new().fg(pal.dim)),
                Span::styled(format!("{words} words · fold"), Style::new().fg(pal.haze)),
            ])];
            for para in text.split('\n') {
                if para.trim().is_empty() {
                    out.push(Line::default());
                    continue;
                }
                let spans = vec![Span::styled(para.trim_end().to_string(), st)];
                out.extend(md::wrap(&spans, w.saturating_sub(2), Span::styled("  ", st), Span::styled("  ", st)));
            }
            while out.last().is_some_and(|l| l.spans.is_empty()) {
                out.pop();
            }
            out
        }
    }
}

fn pad_to(mut l: Line<'static>, w: usize, st: Style) -> Line<'static> {
    let used: usize = l.spans.iter().map(|s| s.content.width()).sum();
    if used < w {
        l.spans.push(Span::styled(" ".repeat(w - used), st));
    }
    l
}

fn render_block(b: &Block, width: u16, pal: &Pal, hue: Color, spine: bool) -> Vec<Line<'static>> {
    render_block_repeat(b, 1, width, pal, hue, spine)
}

fn render_block_repeat(b: &Block, repeat: usize, width: u16, pal: &Pal, hue: Color, spine: bool) -> Vec<Line<'static>> {
    let w = width as usize;
    if spine {
        return match b {
            Block::User(text) => {
                // Your words sit on a slab, so a turn's start is found at a glance.
                // Half-cell caps soften the slab: half a row of padding, rounded feel.
                let slab = Style::new().bg(pal.wall).fg(pal.ink);
                let mut out = vec![Line::from(Span::styled("▄".repeat(w), Style::new().fg(pal.wall)))];
                for para in text.split('\n') {
                    let spans = vec![Span::styled(para.to_string(), slab)];
                    for l in md::wrap(&spans, w.saturating_sub(2), Span::styled("  ", slab), Span::styled("  ", slab)) {
                        out.push(pad_to(l, w, slab));
                    }
                }
                out.push(Line::from(Span::styled("▀".repeat(w), Style::new().fg(pal.wall))));
                out
            }
            Block::Image(path) => {
                let name = path.rsplit('/').next().unwrap_or(path);
                let size = std::fs::metadata(path).map(|m| human_bytes(m.len())).unwrap_or_else(|_| "missing".into());
                vec![Line::from(vec![
                    Span::styled(format!(" {} ", attach_icon(name)), Style::new().fg(pal.on_light).bg(hue)),
                    Span::styled(format!(" {} ", fit(name, w.saturating_sub(14))), Style::new().fg(pal.ink)),
                    Span::styled(size, Style::new().fg(pal.dim)),
                ])]
            }
            Block::Assistant(text) => md::render(text, w, pal),
            Block::Thinking(text) => {
                let flat = one_line(text, 100_000);
                vec![Line::from(Span::styled(tail(&flat, w), Style::new().fg(pal.dim).add_modifier(Modifier::ITALIC)))]
            }
            Block::Tool { title, detail, state, output, .. } => {
                // The verb leads in full ink so a column of tools scans as actions;
                // what it touched follows, quieter.
                let (v, shown) = tool_face(title, detail);
                let running = matches!(state, ToolState::Running);
                let vst = Style::new().fg(if running { pal.ink } else { mix(pal.ink, pal.dim, 0.45) });
                let tag = if repeat > 1 { format!("  ×{repeat}") } else { String::new() };
                let mut spans = vec![Span::styled(v.clone(), vst)];
                if !shown.trim().is_empty() {
                    let room = w.saturating_sub(v.width() + 2 + tag.width());
                    spans.push(Span::raw("  "));
                    spans.push(Span::styled(fit(one_line(shown.trim(), 400).trim(), room), Style::new().fg(pal.dim)));
                }
                if repeat > 1 {
                    spans.push(Span::styled(tag, vst));
                }
                let mut out = vec![Line::from(spans)];
                let is_bash = tool_is_bash(title, detail);
                let keep = match state {
                    ToolState::Failed => 8,
                    ToolState::Running if is_bash => 6,
                    ToolState::Ok if is_bash => 2,
                    _ => 0,
                };
                let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
                for l in &lines[lines.len().saturating_sub(keep)..] {
                    out.push(Line::from(vec![
                        Span::styled("┊ ", Style::new().fg(pal.haze)),
                        Span::styled(fit(l, w.saturating_sub(2)), Style::new().fg(pal.dim)),
                    ]));
                }
                out
            }
            Block::Notice(text) => {
                let spans = vec![Span::styled(text.clone(), Style::new().fg(pal.dim))];
                md::wrap(&spans, w, Span::raw(""), Span::raw(""))
            }
            Block::Error(text) => {
                let spans = vec![Span::styled(text.clone(), Style::new().fg(pal.ember))];
                md::wrap(&spans, w, Span::raw(""), Span::raw(""))
            }
        };
    }
    match b {
        Block::User(text) => {
            let mut out = Vec::new();
            out.push(Line::from(Span::styled(" YOU ", Style::new().fg(pal.dim).bg(pal.wall).add_modifier(Modifier::BOLD))));
            let st = Style::new().fg(pal.ink).add_modifier(Modifier::BOLD);
            let mut body: Vec<Line<'static>> = Vec::new();
            for para in text.split('\n') {
                let spans = vec![Span::styled(para.to_string(), st)];
                body.extend(md::wrap(
                    &spans,
                    w.saturating_sub(1),
                    Span::styled(if body.is_empty() { "› " } else { "  " }, Style::new().fg(hue).add_modifier(Modifier::BOLD)),
                    Span::raw("  "),
                ));
            }
            out.extend(body);
            out
        }
        Block::Image(path) => {
            let name = path.rsplit('/').next().unwrap_or(path);
            let size = std::fs::metadata(path).map(|m| human_bytes(m.len())).unwrap_or_else(|_| "missing".into());
            vec![Line::from(vec![
                Span::raw("  "),
                Span::styled(format!(" {} ", attach_icon(name)), Style::new().fg(pal.on_light).bg(hue)),
                Span::styled(format!(" {} ", fit(name, w.saturating_sub(16))), Style::new().fg(pal.ink)),
                Span::styled(size, Style::new().fg(pal.dim)),
            ])]
        }
        Block::Assistant(text) => md::render(text, w, pal),
        Block::Thinking(text) => {
            let flat = one_line(text, 100_000);
            let room = w.saturating_sub(12);
            vec![Line::from(vec![
                Span::styled("∴ thinking ", Style::new().fg(pal.dim)),
                Span::styled(tail(&flat, room), Style::new().fg(pal.dim).add_modifier(Modifier::ITALIC)),
            ])]
        }
        Block::Tool { title, detail, state, output, .. } => {
            let (g, c) = match state {
                ToolState::Running => ("◌", pal.beacon),
                ToolState::Ok => ("✓", pal.ok),
                ToolState::Failed => ("✕", pal.ember),
            };
            let (v, shown) = tool_face(title, detail);
            let tag = if repeat > 1 { format!("  ×{repeat}") } else { String::new() };
            let head = format!("{v}  ");
            let room = w.saturating_sub(head.width() + 3 + tag.width());
            let mut spans = vec![
                Span::styled(format!("{g} "), Style::new().fg(c)),
                Span::styled(head, Style::new().fg(pal.ink)),
                Span::styled(fit(one_line(shown.trim(), 400).trim(), room), Style::new().fg(pal.dim)),
            ];
            if repeat > 1 {
                spans.push(Span::styled(tag, Style::new().fg(pal.dim)));
            }
            let mut out = vec![Line::from(spans)];
            let keep = match state {
                ToolState::Failed => 8,
                ToolState::Ok if tool_is_bash(title, detail) => 2,
                _ => 0,
            };
            let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
            for l in &lines[lines.len().saturating_sub(keep)..] {
                out.push(Line::from(vec![
                    Span::styled("  ┊ ", Style::new().fg(pal.haze)),
                    Span::styled(fit(l, w.saturating_sub(4)), Style::new().fg(pal.dim)),
                ]));
            }
            out
        }
        Block::Notice(text) => {
            let spans = vec![Span::styled(text.clone(), Style::new().fg(pal.dim))];
            md::wrap(&spans, w, Span::styled("· ", Style::new().fg(pal.haze)), Span::raw("  "))
        }
        Block::Error(text) => {
            let spans = vec![Span::styled(text.clone(), Style::new().fg(pal.ember))];
            md::wrap(&spans, w, Span::styled("✕ ", Style::new().fg(pal.ember).add_modifier(Modifier::BOLD)), Span::raw("  "))
        }
    }
}

/// First run, and "+ new": pick who works with you, then type. No art to wait
/// through; the list is the screen.
fn draw_welcome(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::connect::Status;
    let base = Style::new().fg(pal.ink).bg(pal.ground);
    let w = r.width.saturating_sub(4).min(76);
    let x = r.x + (r.width - w) / 2;
    app.glass.clear();
    if app.connection.is_none() {
        return draw_hero(buf, r, app, pal);
    }
    let rows = app.installed.len() as u16;
    let tall = r.height >= 26;
    let row_h: u16 = if tall { 2 } else { 1 };
    // Room above the masthead for the kiln emblem, when the window is tall enough.
    let em: u16 = if r.height >= 42 { 14 } else if r.height >= 34 { 11 } else if r.height >= 27 { 7 } else { 0 };
    let content = 6 + rows.min(8) * row_h + 4 + em;
    let mut y = r.y + r.height.saturating_sub(content) / 3;
    y = y.max(r.y + 1);
    app.emblem = (em > 0).then(|| Rect::new(x, y, w, em));
    y += em;
    // Masthead: the name, where you are, nothing else.
    buf.set_string(x, y, "kiln", base.add_modifier(Modifier::BOLD));
    if let Some(rel) = app.update_available.as_ref().filter(|_| !app.update_dismissed) {
        let badge = format!("↑ v{}", rel.version);
        let bx = x + 6;
        if bx + badge.width() as u16 + 14 < x + w {
            buf.set_string(bx, y, &badge, base.fg(pal.beacon).add_modifier(Modifier::BOLD));
            app.hits.push((Rect::new(bx, y, badge.width() as u16, 1), Hit::Update));
        }
    }
    let place = format!("in {}", app.cwd.file_name().unwrap_or_default().to_string_lossy());
    let pw = place.width() as u16;
    if pw + 8 < w {
        buf.set_string(x + w - pw, y, &place, base.fg(pal.dim));
    }
    y += 1;
    buf.set_string(x, y, "─".repeat(w as usize), base.fg(pal.wall));
    y += 2;
    let selected = app.connection.and_then(|i| app.installed.get(i)).cloned();
    if let Some((name, installed)) = selected {
        let status = app.connection_status(&name);
        let hue = crate::provider::Kind::parse(&name).map(|k| pal.hue(&k)).unwrap_or(pal.ink);
        buf.set_string(x, y, &name, base.fg(hue).add_modifier(Modifier::BOLD));
        let color = match status { Status::Subscription => pal.ok, Status::Missing | Status::SignedOut | Status::Api => pal.signal, _ => pal.dim };
        let label = status.label();
        buf.set_string(x + w - label.width() as u16, y, label, base.fg(color));
        y += 2;
        let copy: &[&str] = match name.as_str() {
            "claude" => &["Sign in with your Claude account.", "An eligible subscription covers Claude Code; API billing is separate."],
            "codex" => &["Sign in with your ChatGPT account.", "Your plan must include Codex; API-key billing is separate."],
            "agy" => &["Sign in with your Google account.", "Uses your Antigravity CLI login or GEMINI_API_KEY."],
            "opencode" => &["Connect a provider inside OpenCode.", "Login methods depend on that provider."],
            _ => &["kiln reuses this agent's own login.", "Finish its setup outside kiln first."],
        };
        for l in copy {
            put(buf, Rect::new(x, y, w, 1), l, base.fg(pal.dim));
            y += 1;
        }
        put(buf, Rect::new(x, y, w, 1), if installed { "✓ agent CLI found" } else { "○ install the agent CLI first" }, base.fg(if installed { pal.ink } else { pal.signal }));
        y += 2;
        let can_login = installed && status == Status::SignedOut && crate::connect::login(&name).is_some();
        let can_docs = crate::connect::docs(&name).is_some();
        let can_start = installed && status.can_reuse();
        let actions = [
            (if can_start { "Start a conversation" } else if installed { "Sign in to start" } else { "Start after installing" }, Hit::ConnectStart, can_start),
            (if status.can_reuse() { "Using your existing login" } else if status == Status::Checking { "Checking your login…" } else { "Sign in" }, Hit::ConnectLogin, can_login),
            ("Check again", Hit::ConnectRefresh, true),
            ("Installation guide ↗", Hit::ConnectDocs, can_docs),
        ];
        for (k, (label, hit, enabled)) in actions.into_iter().enumerate() {
            if y + 1 >= r.bottom() { break; }
            let rr = Rect::new(x, y, w, 1);
            let focused = app.connection_action == k && enabled;
            let st = if focused { Style::new().bg(hue).fg(pal.on_light).add_modifier(Modifier::BOLD) } else { Style::new().bg(pal.wall).fg(if enabled { pal.ink } else { pal.dim }) };
            buf.set_style(rr, st);
            buf.set_string(x + 2, y, fit(label, w as usize - 4), st);
            if enabled { app.hits.push((rr, hit)); }
            y += 2;
        }
    } else {
        buf.set_string(x, y, "Who works with you?", base.add_modifier(Modifier::BOLD));
        y += 1;
        put(buf, Rect::new(x, y, w, 1), "Logins you already have are reused. Nothing is billed by kiln.", base.fg(pal.dim));
        y += 2;
        let room = r.bottom().saturating_sub(y + 5) / row_h;
        let count = (room.max(1) as usize).min(app.installed.len().max(1));
        let start = app.connection_cursor.saturating_sub(count - 1);
        for (k, (name, _)) in app.installed.iter().enumerate().skip(start).take(count) {
            let hue = crate::provider::Kind::parse(name).map(|k| pal.hue(&k)).unwrap_or(pal.ink);
            let focused = app.connection_cursor == k;
            let state = app.connection_status(name);
            let ready = state.can_reuse();
            let rs = if focused { Style::new().bg(pal.wall).fg(pal.ink) } else { base };
            let row = Rect::new(x, y, w, 1);
            buf.set_style(row, rs);
            buf.set_string(x, y, if focused { " ›" } else { "  " }, rs.fg(hue).add_modifier(Modifier::BOLD));
            buf.set_string(x + 3, y, fit(name, 12), rs.fg(if ready || focused { hue } else { pal.dim }).add_modifier(Modifier::BOLD));
            let action = if ready { "start ⏎" } else if state == Status::Checking { "…" } else { "set up ⏎" };
            let aw = action.width() as u16;
            put(buf, Rect::new(x + 17, y, w.saturating_sub(aw + 20), 1), state.label(), rs.fg(pal.dim));
            buf.set_string(x + w - aw - 1, y, action, rs.fg(if focused { pal.ink } else { pal.dim }));
            app.hits.push((row, Hit::Connect(k)));
            y += row_h;
        }
        if app.installed.len() > count {
            let end = start + count >= app.installed.len();
            let more = if end { "↑ first agents" } else { "↓ more agents" };
            put(buf, Rect::new(x + 3, y, w, 1), more, base.fg(pal.dim));
            let next = if end { 0 } else { (start + count * 2 - 1).min(app.installed.len() - 1) };
            app.hits.push((Rect::new(x + 3, y, more.width() as u16, 1), Hit::ConnectPage(next)));
            y += 1;
        }
        // Composer-first: typing starts a room with the agent under the cursor.
        if let Some((name, _)) = app.installed.get(app.connection_cursor) {
            if app.connection_status(name).can_reuse() && y + 5 < r.bottom() {
                y += 1;
                let hue = crate::provider::Kind::parse(name).map(|k| pal.hue(&k)).unwrap_or(pal.ink);
                let slab = Rect::new(x, y, w, 3);
                buf.set_style(slab, Style::new().bg(pal.wall));
                buf.set_string(x, y, "━".repeat(w as usize), Style::new().fg(hue).bg(pal.ground));
                buf.set_string(x + 2, y + 1, "› ", Style::new().fg(hue).bg(pal.wall).add_modifier(Modifier::BOLD));
                put(buf, Rect::new(x + 4, y + 1, w - 6, 1), &format!("type to start with {name}"), Style::new().fg(pal.dim).bg(pal.wall));
                app.hits.push((slab, Hit::Connect(app.connection_cursor)));
            }
        }
    }
    // Onboarding offers the outside tools too: one strip, each a chip you click
    // (or ask any agent). Lit dot = connected; nothing here blocks starting.
    if app.connection.is_none() && r.height > 16 {
        let cy = r.bottom() - 3;
        buf.set_string(x, cy, "tools", base.fg(pal.dim).add_modifier(Modifier::BOLD));
        let l = app.linked.clone();
        let mut cx = x + 7;
        for (svc, name) in [("github", "GitHub"), ("linear", "Linear"), ("slack", "Slack")] {
            let (on, extra) = match (&l, svc) {
                (None, _) => (None, String::new()),
                (Some(l), "github") => (Some(!l.github.is_empty()), l.repo.as_ref().map(|r| r.1.clone()).or_else(|| l.github.first().cloned()).unwrap_or_default()),
                (Some(l), "linear") => (Some(l.linear), l.linear_team.clone().unwrap_or_default()),
                (Some(l), _) => (Some(l.slack.is_some()), String::new()),
            };
            let (dot, dc) = match on { Some(true) => ("●", pal.ok), Some(false) => ("○", pal.dim), None => ("·", pal.dim) };
            let label = if extra.is_empty() { name.to_string() } else { format!("{name} {extra}") };
            let cw = (label.width() + 3) as u16;
            if cx + cw > x + w { break; }
            buf.set_string(cx, cy, dot, base.fg(dc));
            buf.set_string(cx + 2, cy, &label, base.fg(if on == Some(true) { pal.ink } else { pal.dim }));
            app.hits.push((Rect::new(cx, cy, cw, 1), Hit::Link(svc)));
            cx += cw + 2;
        }
        let tip = "or ask any agent";
        let tw = tip.width() as u16;
        if cx + tw + 2 <= x + w {
            buf.set_string(x + w - tw, cy, tip, base.fg(pal.dim));
        }
    }
    let foot = if app.connection.is_some() { "esc all agents" } else if !app.threads.is_empty() { "esc back to your rooms" } else { "↑↓ choose · enter start · / commands · ctrl-c quit" };
    let fy = r.bottom() - 1;
    put(buf, Rect::new(x, fy, w, 1), foot, base.fg(pal.dim));
    if app.connection.is_some() || !app.threads.is_empty() {
        app.hits.push((Rect::new(x, fy, foot.width() as u16, 1), Hit::ConnectBack));
    }
    if let Some((text, _)) = &app.flash {
        put(buf, Rect::new(x, fy.saturating_sub(1), w, 1), text, base.fg(pal.signal));
    }
}

/// The welcome's first screen, composer first: the kiln emblem, one glass
/// card to type into, the agents as chips under it, and the outside tools.
/// Typing starts a room with the agent under the cursor, in the same place.
fn draw_hero(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::connect::Status;
    let base = Style::new().fg(pal.ink).bg(pal.ground);
    let w = r.width.saturating_sub(4).min(76);
    let x = r.x + (r.width - w) / 2;
    let em: u16 = if r.height >= 40 { 13 } else if r.height >= 32 { 10 } else if r.height >= 26 { 7 } else { 0 };
    let card_h = 4u16;
    let content = em + 2 + card_h + 4;
    let mut y = r.y + (r.height.saturating_sub(content) as f32 * 0.40) as u16;
    y = y.max(r.y + 1);
    app.emblem = (em > 0).then(|| Rect::new(x, y, w, em));
    y += em;
    let place = format!("kiln  ·  {}", app.cwd.file_name().unwrap_or_default().to_string_lossy());
    let pw = place.width() as u16;
    buf.set_string(x + (w.saturating_sub(pw)) / 2, y, &place, base.fg(pal.dim));
    y += 2;
    // The card: where you type. Glass over the sky (tinted after the sky paints).
    let card = Rect::new(x, y, w, card_h);
    app.glass.push(card);
    app.hero_card = Some(card);
    let cur = app.connection_cursor.min(app.installed.len().saturating_sub(1));
    let (name, _) = app.installed.get(cur).cloned().unwrap_or_default();
    let state = app.connection_status(&name);
    let ready = state.can_reuse();
    let hue = crate::provider::Kind::parse(&name).map(|k| pal.hue(&k)).unwrap_or(pal.ink);
    buf.set_string(x + 2, y + 1, "› ", base.fg(hue).add_modifier(Modifier::BOLD));
    let ph = if ready { format!("Ask anything · starts a room with {name}") } else if state == Status::Checking { format!("checking {name}…") } else { format!("{name} needs setting up · enter to connect") };
    put(buf, Rect::new(x + 4, y + 1, w.saturating_sub(6), 1), &ph, base.fg(pal.dim));
    let chip = format!("{} ▾", name);
    buf.set_string(x + 2, y + 3, &chip, base.fg(hue).add_modifier(Modifier::BOLD));
    let mut cx = x + 2 + chip.width() as u16 + 3;
    let access = "asks first";
    buf.set_string(cx, y + 3, access, base.fg(pal.dim));
    cx += access.width() as u16 + 3;
    let _ = cx;
    let go = if ready { "enter ⏎" } else { "set up ⏎" };
    buf.set_string(x + w - go.width() as u16 - 2, y + 3, go, base.fg(if ready { pal.ink } else { pal.signal }));
    app.hits.push((card, Hit::ConnectCard(cur)));
    y += card_h + 1;
    // Who works with you: every agent as a chip; ↑↓ or click to choose.
    let mut cx = x + 1;
    let mut shown = 0;
    for (k, (n, _)) in app.installed.iter().enumerate() {
        let st = app.connection_status(n);
        let h = crate::provider::Kind::parse(n).map(|k| pal.hue(&k)).unwrap_or(pal.ink);
        let (dot, dc) = if st.can_reuse() { ("●", pal.ok) } else if st == Status::Checking { ("·", pal.dim) } else { ("○", pal.dim) };
        let cw = n.width() as u16 + 4;
        if cx + cw + 4 > x + w {
            let more = format!("+{}", app.installed.len() - shown);
            buf.set_string(cx, y, &more, base.fg(pal.dim));
            app.hits.push((Rect::new(cx, y, more.width() as u16, 1), Hit::ConnectPage((cur + 1) % app.installed.len().max(1))));
            break;
        }
        let focused = k == cur;
        let cs = base;
        buf.set_string(cx, y, " ".repeat(cw as usize), cs);
        buf.set_string(cx + 1, y, dot, cs.fg(dc));
        buf.set_string(cx + 3, y, n, cs.fg(if focused || st.can_reuse() { h } else { pal.dim }).add_modifier(if focused { Modifier::BOLD } else { Modifier::empty() }));

        app.hits.push((Rect::new(cx, y, cw, 1), Hit::Connect(k)));
        cx += cw + 1;
        shown += 1;
    }
    app.glass.push(Rect::new(x, y, w, 1));
    y += 2;
    app.glass.push(Rect::new(x, y, w, 1));
    let any_ready = app.installed.iter().any(|(n, _)| app.connection_status(n).can_reuse());
    let line = if !app.threads.is_empty() {
        format!("Who works with you?  {name}: {}", state.label())
    } else if app.installed.is_empty() {
        "Install claude, codex, agy or grok. kiln uses the login you already have.".to_string()
    } else if any_ready {
        "One room for every agent you are signed in to. ↑↓ to choose, then type.".to_string()
    } else {
        "None of these are signed in yet. Enter opens that agent's own login.".to_string()
    };
    put(buf, Rect::new(x + 2, y, w.saturating_sub(4), 1), &line, base.fg(pal.dim));
    // Onboarding offers the outside tools too: one strip, each a chip you click
    // (or ask any agent). Lit dot = connected; nothing here blocks starting.
    if r.height > 16 {
        let cy = r.bottom() - 3;
        buf.set_string(x, cy, "tools", base.fg(pal.dim).add_modifier(Modifier::BOLD));
        let l = app.linked.clone();
        let mut cx = x + 7;
        for (svc, name) in [("github", "GitHub"), ("linear", "Linear"), ("slack", "Slack")] {
            let (on, extra) = match (&l, svc) {
                (None, _) => (None, String::new()),
                (Some(l), "github") => (Some(!l.github.is_empty()), l.repo.as_ref().map(|r| r.1.clone()).or_else(|| l.github.first().cloned()).unwrap_or_default()),
                (Some(l), "linear") => (Some(l.linear), l.linear_team.clone().unwrap_or_default()),
                (Some(l), _) => (Some(l.slack.is_some()), String::new()),
            };
            let (dot, dc) = match on { Some(true) => ("●", pal.ok), Some(false) => ("○", pal.dim), None => ("·", pal.dim) };
            let label = if extra.is_empty() { name.to_string() } else { format!("{name} {extra}") };
            let cw = (label.width() + 3) as u16;
            if cx + cw > x + w { break; }
            buf.set_string(cx, cy, dot, base.fg(dc));
            buf.set_string(cx + 2, cy, &label, base.fg(if on == Some(true) { pal.ink } else { pal.dim }));
            app.hits.push((Rect::new(cx, cy, cw, 1), Hit::Link(svc)));
            cx += cw + 2;
        }
        let tip = "or ask any agent";
        let tw = tip.width() as u16;
        if cx + tw + 2 <= x + w {
            buf.set_string(x + w - tw, cy, tip, base.fg(pal.dim));
        }
    }
    let foot = if !app.threads.is_empty() { "esc back to your rooms" } else { "←→ choose · type to start · / commands · ctrl-c quit" };
    let fy = r.bottom() - 1;
    let folders = Rect::new(x + w - 9, fy, 9, 1);
    put(buf, Rect::new(x, fy, w - 10, 1), foot, base.fg(pal.dim));
    buf.set_string(folders.x, fy, " Folders ", base.bg(pal.wall));
    app.hits.push((folders, Hit::Folders(Folders::List)));
    if !app.threads.is_empty() {
        app.hits.push((Rect::new(x, fy, (foot.width() as u16).min(w - 10), 1), Hit::ConnectBack));
    }
    if let Some((text, _)) = &app.flash {
        put(buf, Rect::new(x, fy.saturating_sub(1), w, 1), text, base.fg(pal.signal));
    }
}

/// Glass: darken and warm the sky behind a rect so what's on it reads, while
/// the clouds still show through.
fn glass(buf: &mut Buffer, rects: &[Rect], pal: &Pal, k: f32) {
    let tint = mix(pal.ground, pal.wall, 0.6);
    for (i, r) in rects.iter().enumerate() {
        // The first rect is the card; the rest are lighter strips under text.
        let k = if i == 0 { k } else { k * 0.55 };
        for y in r.top()..r.bottom() {
            for x in r.left()..r.right() {
                if let Some(c) = buf.cell_mut((x, y)) {
                    if c.symbol() == "▀" {
                        // A half-block of sky: flatten it, glass blurs.
                        let flat = mix(c.fg, c.bg, 0.5);
                        c.set_char(' ').set_bg(flat);
                    }
                    let bg = mix(c.bg, tint, k);
                    c.set_bg(bg);
                }
            }
        }
    }
}

/// The welcome screen stands in front of the whole landscape; its text column
/// stays clear from the first written row to the last.
fn paint_welcome(buf: &mut Buffer, r: Rect, look: crate::scene::Look, pal: &Pal, strength: f32, blend: Option<(crate::scene::Look, f32)>, emblem: Option<Rect>) {
    let w = r.width.saturating_sub(4).min(76);
    let x0 = r.x + (r.width - w) / 2;
    let x1 = x0 + w;
    let foot = r.bottom() - 1;
    let used: Vec<u16> = (r.top()..foot).filter(|&y| !crate::scene::blank_row(buf, y, x0, x1, pal.ground)).collect();
    let (first, last) = (used.first().copied().unwrap_or(foot), used.last().copied().unwrap_or(foot));
    // The emblem belongs to the column: keep its rows clear too.
    let first = emblem.map_or(first, |e| first.min(e.y));
    crate::scene::paint_prose(buf, r, pal, look, 0.62, Rect::new(r.x, r.y, r.width, foot - r.y), None, blend, |x, y| {
        // Distance from the text column (padded), in cells; the landscape comes
        // up smoothly from nothing at its edge instead of stopping at a wall.
        let (l, rr) = (x0.saturating_sub(3), x1 + 3);
        let dx = if x < l { (l - x) as f32 } else if x >= rr { (x - rr + 1) as f32 } else { 0.0 };
        let (t, b) = (first.saturating_sub(1), last + 1);
        let dy = if y < t { (t - y) as f32 } else if y > b { (y - b) as f32 } else { 0.0 };
        let k = crate::pix::ease((dx / 9.0).max(dy / 3.5));
        strength * k
    });
}

/// Fade everything drawn so far toward the ground (0 = gone, 1 = as drawn).
fn fade_cells(buf: &mut Buffer, r: Rect, ground: Color, k: f32) {
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                let (fg, bg) = (mix(ground, c.fg, k), mix(ground, c.bg, k));
                c.set_fg(fg).set_bg(bg);
            }
        }
    }
}

/// The kiln: centre stage during the entrance, then the welcome's emblem.
fn draw_kiln(buf: &mut Buffer, area: Rect, app: &App, pal: &Pal, t: f32, settle: f32) {
    use crate::entrance as e;
    let (wp, hp) = (area.width as f32, area.height as f32 * 2.0);
    let big = (wp / e::W).min(hp / e::H) * 0.74;
    let stage = (wp * 0.5, hp * 0.47, big);
    let emblem = app.emblem.map(|r| {
        let s = (r.height as f32 * 2.0 - 1.0) / e::H;
        ((r.x - area.x) as f32 + r.width as f32 * 0.5, (r.y - area.y) as f32 * 2.0 + r.height as f32, s)
    });
    let (ox, oy, s, alpha) = e::place(t, stage, emblem);
    if alpha <= 0.0 {
        return;
    }
    let mut c = crate::pix::Canvas::new(area.width, area.height);
    let night = crate::scene::is_night(pal.ground);
    let earth = if app.scenery && app.connection.is_none() { 1.0 - settle * 0.9 } else { 1.0 };
    e::paint(&mut c, &e::Frame { t, clock: app.kiln_clock(), ox, oy, s, night, alpha, stars: 1.0 - settle, earth });
    c.blit(buf, (area.x, area.y), crate::pix::of(pal.ground), 1.0);
}

/// Restarting into your rooms: a single ember breathes in the dark, flares,
/// and a ring of firelight sweeps out from it and brings the room back, with
/// sparks thrown out and drifting up. Any key lands it at once.
fn draw_rekindle(buf: &mut Buffer, area: Rect, pal: &Pal, t: f32) {
    use crate::pix::{self, ease, ease_out, hash, lerp, Spark};
    let ground = pix::of(pal.ground);
    let (cx, cy) = (area.x as f32 + area.width as f32 * 0.5, area.y as f32 + area.height as f32 * 0.48);
    // Distances in cell widths (a cell is about twice as tall as wide).
    let far = ((area.width as f32 * 0.5).powi(2) + (area.height as f32 * 1.05).powi(2)).sqrt();
    let flare = 0.5;
    let reach = ease_out(((t - flare) / 1.05).clamp(0.0, 1.0)) * far * 1.12;
    let soft = 6.0 + reach * 0.18;
    let ring_fade = 1.0 - ease(((t - flare - 0.35) / 1.0).clamp(0.0, 1.0));
    let ember = pix::rgb(0xFF9A48);
    let hot = pix::rgb(0xFFE2B0);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let Some(c) = buf.cell_mut((x, y)) else { continue };
            let (dx, dy) = (x as f32 + 0.5 - cx, (y as f32 + 0.5 - cy) * 2.1);
            let d = (dx * dx + dy * dy).sqrt();
            let k = ((reach - d) / soft + 0.15).clamp(0.0, 1.0);
            let k = k * k * (3.0 - 2.0 * k);
            let ring = (-((d - reach) / (soft * 0.7)).powi(2)).exp() * ring_fade * if reach > 0.5 { 1.0 } else { 0.0 };
            let under = |col: Color| if matches!(col, Color::Rgb(..)) { pix::of(col) } else { ground };
            let mut bg = lerp(ground, under(c.bg), k);
            let mut fg = lerp(ground, under(c.fg), k);
            bg = lerp(bg, ember, ring * 0.24);
            // A half-block's foreground is sky, not text: light it the same.
            fg = if c.symbol() == "▀" { lerp(fg, ember, ring * 0.24) } else { lerp(fg, hot, ring * 0.2) };
            c.set_bg(pix::to_color(bg)).set_fg(pix::to_color(fg));
        }
    }
    // The ember itself, the flare, and the sparks, as light over the top.
    let mut cv = pix::Canvas::new(area.width, area.height);
    let (px, py) = ((cx - area.x as f32), (cy - area.y as f32) * 2.0);
    // Two slow breaths before it catches.
    let breath = if t < flare { 0.5 - 0.5 * (t / flare * std::f32::consts::TAU + std::f32::consts::PI).cos() } else { 1.0 };
    let alive = 1.0 - ease(((t - flare - 0.2) / 1.1).clamp(0.0, 1.0));
    let pop = (-((t - flare) / 0.12).powi(2)).exp();
    cv.glow(px, py, 6.0 + breath * 6.0 + pop * 14.0, ember, (0.4 + 0.45 * breath + pop * 0.6) * alive);
    cv.glow(px, py, 1.4 + breath * 1.2, hot, (0.7 + 0.3 * breath) * alive);
    let n = 64;
    for i in 0..n {
        let t0 = flare + hash(i, 3) * 0.18;
        let age = t - t0;
        if age <= 0.0 {
            continue;
        }
        let life = 0.7 + hash(i, 5) * 0.9;
        if age > life {
            continue;
        }
        let ang = hash(i, 7) * std::f32::consts::TAU;
        let speed = 18.0 + hash(i, 11) * 46.0;
        let sx = px * 2.0 + ang.cos() * speed * ease_out(age / life) * 2.0;
        // Thrown out, then lifted by the heat.
        let sy = py * 2.0 + ang.sin() * speed * ease_out(age / life) * 1.6 - age * age * 30.0;
        let a = (1.0 - age / life).powf(1.4) * (0.6 + 0.4 * hash(i, 13));
        cv.spark(Spark { x: sx, y: sy, color: lerp(ember, hot, hash(i, 17)), a });
    }
    cv.blit(buf, (area.x, area.y), ground, 1.0);
}

fn draw_video(buf: &mut Buffer, area: Rect, app: &mut App, pal: &Pal) {
    let Some(play) = app.video.as_mut() else {
        app.video_area = None;
        return;
    };
    if area.width < 20 || area.height < 8 {
        app.video_area = None;
        return;
    }
    play.poll();
    let max_w = area.width.saturating_sub(4).max(20).min(area.width);
    let max_h = area.height.saturating_sub(2).max(8).min(area.height);
    let inner_max_w = max_w.saturating_sub(2).max(16);
    let inner_max_h = max_h.saturating_sub(4).max(4);
    let min_bar_w = (play.title.width() + 28).max(48) as u16;
    let (w, h) = if let Some(err) = &play.err {
        let w = ((err.width() + 4) as u16).max((play.title.width() + 12) as u16).clamp(32.min(max_w), max_w);
        (w, 7.min(max_h))
    } else if let Some(frame) = &play.frame {
        let (cols, rows) = frame.fit_placement(usize::from(inner_max_w), usize::from(inner_max_h));
        let w = ((cols as u16) + 2).max(min_bar_w.min(max_w)).clamp(24.min(max_w), max_w);
        let h = ((rows as u16) + 4).clamp(8.min(max_h), max_h);
        (w, h)
    } else if let Some((dw, dh)) = play.dims {
        let probe_frame = crate::pic::kitty_frame(0, dw, dh, Vec::new());
        let (cols, rows) = probe_frame.fit_placement(usize::from(inner_max_w), usize::from(inner_max_h));
        let w = ((cols as u16) + 2).max(min_bar_w.min(max_w)).clamp(24.min(max_w), max_w);
        let h = ((rows as u16) + 4).clamp(8.min(max_h), max_h);
        (w, h)
    } else {
        (max_w, max_h)
    };
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let panel = Rect::new(x, y, w, h);
    fade_cells(buf, area, pal.ground, 0.25);
    app.video_area = Some(panel);
    for yy in panel.top()..panel.bottom() {
        for xx in panel.left()..panel.right() {
            if let Some(c) = buf.cell_mut((xx, yy)) {
                c.reset();
            }
        }
    }
    let bg = pal.wall;
    let edge = mix(pal.ground, pal.ink, 0.28);
    let base = Style::new().bg(bg).fg(pal.ink);
    buf.set_style(panel, base);
    let border_line = |l: &str, mid: &str, rr: &str| format!("{l}{}{rr}", mid.repeat(panel.width.saturating_sub(2) as usize));
    buf.set_string(panel.x, panel.y, border_line("╭", "─", "╮"), base.fg(edge));
    buf.set_string(panel.x, panel.bottom() - 1, border_line("╰", "─", "╯"), base.fg(edge));
    for yy in panel.y + 1..panel.bottom() - 1 {
        buf.set_string(panel.x, yy, "│", base.fg(edge));
        buf.set_string(panel.right() - 1, yy, "│", base.fg(edge));
    }
    let close_r = Rect::new(panel.right().saturating_sub(4), panel.y + 1, 3, 1);
    let close_st = Style::new().bg(mix(bg, pal.ink, 0.14)).fg(pal.ink).add_modifier(Modifier::BOLD);
    buf.set_string(close_r.x, close_r.y, " × ", close_st);
    app.hits.push((close_r, Hit::CloseVideo));
    let head_room = close_r.x.saturating_sub(panel.x + 3) as usize;
    let dim_txt = match (play.dims, play.fps) {
        (Some((pw, ph)), fps) => format!("  {pw}×{ph} · {fps:.0}fps"),
        _ => String::new(),
    };
    let name_room = head_room.saturating_sub(2 + dim_txt.width());
    let head_name = format!("▶ {}", fit(&play.title, name_room));
    let hw = head_name.width() as u16;
    buf.set_string(panel.x + 2, panel.y + 1, &head_name, base.add_modifier(Modifier::BOLD));
    if !dim_txt.is_empty() && hw as usize + dim_txt.width() <= head_room {
        buf.set_string(panel.x + 2 + hw, panel.y + 1, &dim_txt, base.fg(pal.dim));
    }
    let inner = Rect::new(panel.x + 1, panel.y + 2, panel.width.saturating_sub(2), panel.height.saturating_sub(3));
    if inner.height >= 2 && inner.width >= 4 {
        let canvas = Rect::new(inner.x, inner.y, inner.width, inner.height - 1);
        let bar = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        draw_video_surface(
            buf,
            canvas,
            Some(bar),
            play,
            pal.ground,
            bg,
            Hit::PopupVideoToggle,
            Hit::PopupVideoLoop,
            |x, w, duration| Hit::PopupVideoSeek { x, w, duration },
            &mut app.hits,
            pal,
        );
    }
}

fn draw_image_popup(buf: &mut Buffer, area: Rect, app: &mut App, pal: &Pal) {
    let Some(pop) = app.image_popup.as_mut() else { return };
    if area.width < 14 || area.height < 6 {
        pop.area = None;
        return;
    }
    let max_w = area.width.saturating_sub(6).max(16).min(area.width);
    let max_h = area.height.saturating_sub(4).max(6).min(area.height);
    let inner_max_w = max_w.saturating_sub(4).max(8);
    let inner_max_h = max_h.saturating_sub(3).max(1);
    let (w, h, cols, dims) = match &mut pop.res {
        Ok(pic) => {
            let dims = pic.dims();
            let (cols, lines) = pic.fit_lines(inner_max_w, inner_max_h);
            let dim_txt = format!("  {}×{}", dims.0, dims.1);
            let title_w = (pop.name.width() + dim_txt.width() + 10) as u16;
            let w = (cols + 4).max(title_w.min(max_w)).clamp(20.min(max_w), max_w);
            let h = (lines.len() as u16 + 3).clamp(5.min(max_h), max_h);
            (w, h, cols, Some(dims))
        }
        Err(err) => {
            let title_w = (pop.name.width() + 10) as u16;
            let msg_w = (err.width() + 4) as u16;
            let w = title_w.max(msg_w).clamp(24.min(max_w), max_w);
            (w, 5.min(max_h), 0, None)
        }
    };
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let panel = Rect::new(x, y, w, h);
    pop.area = Some(panel);
    for yy in panel.top()..panel.bottom() {
        for xx in panel.left()..panel.right() {
            if let Some(c) = buf.cell_mut((xx, yy)) {
                c.reset();
            }
        }
    }
    let bg = pal.wall;
    let edge = mix(pal.ground, pal.ink, 0.28);
    let base = Style::new().bg(bg).fg(pal.ink);
    buf.set_style(panel, base);
    let bar = |l: &str, mid: &str, rr: &str| format!("{l}{}{rr}", mid.repeat(panel.width.saturating_sub(2) as usize));
    buf.set_string(panel.x, panel.y, bar("╭", "─", "╮"), base.fg(edge));
    buf.set_string(panel.x, panel.bottom() - 1, bar("╰", "─", "╯"), base.fg(edge));
    for yy in panel.y + 1..panel.bottom() - 1 {
        buf.set_string(panel.x, yy, "│", base.fg(edge));
        buf.set_string(panel.right() - 1, yy, "│", base.fg(edge));
    }
    let close_r = Rect::new(panel.right().saturating_sub(4), panel.y + 1, 3, 1);
    let close_st = Style::new().bg(mix(bg, pal.ink, 0.14)).fg(pal.ink).add_modifier(Modifier::BOLD);
    buf.set_string(close_r.x, close_r.y, " × ", close_st);
    app.hits.push((close_r, Hit::CloseImagePopup));
    let head_room = close_r.x.saturating_sub(panel.x + 3) as usize;
    let dim_txt = dims.map(|(pw, ph)| format!("  {pw}×{ph}")).unwrap_or_default();
    let name_room = head_room.saturating_sub(2 + dim_txt.width());
    let head_name = format!("▣ {}", fit(&pop.name, name_room));
    let hw = head_name.width() as u16;
    buf.set_string(panel.x + 2, panel.y + 1, &head_name, base.add_modifier(Modifier::BOLD));
    if !dim_txt.is_empty() && (hw as usize + dim_txt.width() <= head_room) {
        buf.set_string(panel.x + 2 + hw, panel.y + 1, &dim_txt, base.fg(pal.dim));
    }
    let body_top = panel.y + 2;
    let body_h = panel.bottom().saturating_sub(1).saturating_sub(body_top);
    match &mut pop.res {
        Ok(pic) => {
            let (_, lines) = pic.fit_lines(inner_max_w, inner_max_h);
            let img_x = panel.x + 2 + panel.width.saturating_sub(4 + cols) / 2;
            let draw_w = cols.min(panel.width.saturating_sub(4));
            for (row_i, line) in lines.iter().take(body_h as usize).enumerate() {
                buf.set_line(img_x, body_top + row_i as u16, line, draw_w);
            }
        }
        Err(err) => {
            buf.set_string(panel.x + 2, body_top, fit(err, panel.width.saturating_sub(4) as usize), base.fg(pal.ember));
        }
    }
}

fn draw_update_overlay(buf: &mut Buffer, area: Rect, app: &App, pal: &Pal) {
    let Some((clock, progress, title, detail, hint)) = app.update_display() else {
        return;
    };
    fade_cells(buf, area, pal.ground, 0.16);
    crate::entrance::render_forge(buf, area, pal, clock, progress, title, &detail, hint);
}

/// The side panel's tab strip, after Zeron's: the open thing as a tab, + for
/// the Open list, × to close the panel.
fn draw_dock_tabs(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal, side_view: bool, lane: Option<usize>) {
    let base = Style::new().fg(pal.dim).bg(pal.ground);
    buf.set_style(r, base);
    if !app.dock_tabs.is_empty() {
        draw_dock_tab_row(buf, r, app, pal);
        return;
    }
    let (icon, name) = if side_view {
        match app.view {
            View::Todo { .. } => ("☐", "Todos".to_string()),
            View::Docs { .. } => ("▤", app.docs.open.as_ref().map(|o| if o.title.is_empty() { o.rel.clone() } else { o.title.clone() }).unwrap_or_else(|| "Docs".to_string())),
            View::File => ("▤", app.side_file.as_ref().and_then(|sf| sf.path.file_name()).and_then(|n| n.to_str()).unwrap_or("File").to_string()),
            View::Worktrees { .. } => ("⎇", "Worktrees".to_string()),
            _ => ("$", "Usage".to_string()),
        }
    } else if let Some(j) = lane {
        let t = &app.threads[j];
        (if t.meta.lane.is_some() { "◆" } else if t.meta.parent.is_some() { "◇" } else { "▤" }, t.meta.title.clone())
    } else if app.dock_details {
        ("≡", "Details".to_string())
    } else {
        ("▦", "Open".to_string())
    };
    let label = fit(&name, (r.width as usize).saturating_sub(12).min(28));
    let tw = label.width() as u16 + 5;
    let tab = Rect::new(r.x + 1, r.y, tw, 1);
    buf.set_style(tab, Style::new().bg(pal.wall).fg(pal.ink));
    buf.set_string(tab.x + 1, r.y, icon, Style::new().bg(pal.wall).fg(pal.beacon));
    buf.set_string(tab.x + 3, r.y, &label, Style::new().bg(pal.wall).fg(pal.ink).add_modifier(Modifier::BOLD));
    let plus = Rect::new(tab.right() + 1, r.y, 3, 1);
    if plus.right() < r.right() {
        buf.set_string(plus.x, r.y, " + ", base.fg(pal.ink));
        app.hits.push((plus, Hit::DockNew));
    }
    let close = Rect::new(r.right().saturating_sub(4), r.y, 3, 1);
    buf.set_string(close.x, r.y, " × ", base.fg(pal.dim));
    app.hits.push((close, Hit::DockClose));
}

fn draw_dock_tab_row(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    let base = Style::new().fg(pal.dim).bg(pal.ground);
    let tabs = app.dock_tabs.clone();
    let mut x = r.x + 1;
    let max_x = r.right().saturating_sub(8);
    let padding = 5;
    for (i, tab) in tabs.iter().enumerate() {
        let room = max_x.saturating_sub(x) as usize;
        if room <= padding {
            break;
        }
        let (icon, name) = dock_tab_label(app, tab);
        let live = app.tab_live(tab);
        let label = fit(&name, (room - padding).min(22));
        let tw = label.width() as u16 + padding as u16;
        if x + tw > max_x {
            break;
        }
        let tab_r = Rect::new(x, r.y, tw, 1);
        let bg = if live { pal.wall } else { pal.ground };
        let fg = if live { pal.ink } else { pal.dim };
        buf.set_style(tab_r, Style::new().bg(bg).fg(fg));
        buf.set_string(tab_r.x + 1, r.y, icon, Style::new().bg(bg).fg(pal.beacon));
        let name_st = Style::new().bg(bg).fg(fg);
        let name_st = if live { name_st.add_modifier(Modifier::BOLD) } else { name_st };
        buf.set_string(tab_r.x + 3, r.y, &label, name_st);
        app.hits.push((tab_r, Hit::DockTab(i)));
        x = tab_r.right() + 1;
    }
    let plus = Rect::new(x, r.y, 3, 1);
    if plus.right() < r.right() {
        buf.set_string(plus.x, r.y, " + ", base.fg(pal.ink));
        app.hits.push((plus, Hit::DockNew));
    }
    let close = Rect::new(r.right().saturating_sub(4), r.y, 3, 1);
    buf.set_string(close.x, r.y, " × ", base.fg(pal.dim));
    app.hits.push((close, Hit::DockClose));
}

fn dock_tab_label<'a>(app: &'a App, tab: &crate::app::DockTab) -> (&'a str, String) {
    use crate::app::DockTab;
    match tab {
        DockTab::Lane(id) => {
            let t = app.threads.iter().find(|t| t.meta.id == *id);
            let name = t.map(|t| t.meta.title.clone()).unwrap_or_else(|| "chat".into());
            let icon = if t.is_some_and(|t| t.busy || t.starting) { SPIN[(app.step() % 8) as usize] } else { "◇" };
            (icon, name)
        }
        DockTab::Todo => ("☐", "Todos".into()),
        DockTab::Docs => ("▤", "Docs".into()),
        DockTab::File => (
            "▤",
            app.side_file
                .as_ref()
                .and_then(|sf| sf.path.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("File")
                .into(),
        ),
        DockTab::Usage => ("$", "Usage".into()),
        DockTab::Worktrees => ("⎇", "Worktrees".into()),
    }
}

/// The Open list: where you are, then everything the panel can show, each
/// with its letter. Letters pick while the list has the keyboard (⌘\ opens it
/// that way); otherwise alt+letter, so typing never turns into an action.
fn draw_open_list(buf: &mut Buffer, r: Rect, app: &App, root: usize, pal: &Pal) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let t = &app.threads[root];
    let w = r.width.saturating_sub(6).min(46);
    let x = r.x + (r.width.saturating_sub(w)) / 2;
    let rows = 2 + 2 + crate::app::DOCK_ITEMS.len() as u16 * 2;
    let mut y = r.y + r.height.saturating_sub(rows) / 3;
    let ink = Style::new().fg(pal.ink);
    let dim = Style::new().fg(pal.dim);
    let proj = t.meta.cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "~".into());
    if y < r.bottom() {
        buf.set_string(x, y, "▤", dim);
        buf.set_string(x + 3, y, fit(&t.meta.title, w as usize - 3), ink);
    }
    y += 1;
    if y < r.bottom() {
        buf.set_string(x, y, "▢", dim);
        let mut p = proj;
        if let Some(b) = &t.meta.branch {
            p.push_str(&format!("  ⑂ {b}"));
        }
        buf.set_string(x + 3, y, fit(&p, w as usize - 3), dim);
    }
    y += 2;
    if y < r.bottom() {
        buf.set_string(x, y, "Open", dim);
    }
    y += 1;
    let keys = app.dock_keys;
    for (k, (icon, label, key)) in crate::app::DOCK_ITEMS.iter().enumerate() {
        if y >= r.bottom() {
            break;
        }
        let row = Rect::new(x.saturating_sub(1), y, w + 2, 1);
        let sel = keys && k == app.dock_sel;
        let st = if sel { Style::new().bg(pal.wall).fg(pal.ink) } else { ink };
        buf.set_style(row, st);
        buf.set_string(x, y, icon, st.fg(pal.beacon));
        buf.set_string(x + 3, y, label, st);
        let cap = format!(" {} ", key.to_ascii_uppercase());
        let cs = Style::new().bg(mix(pal.wall, pal.ink, 0.08)).fg(if keys { pal.ink } else { pal.dim });
        buf.set_string(x + w - 3, y, &cap, cs);
        hits.push((row, Hit::Key(KeyEvent::new(KeyCode::Char(*key), KeyModifiers::ALT))));
        y += 2;
    }
    if y < r.bottom() {
        let tip = if keys { "letter or ↑↓ ↵ · esc closes · type to go back" } else { "alt+letter · ⌘\\ to choose by key" };
        buf.set_string(x, y.min(r.bottom() - 1), fit(tip, w as usize), dim);
    }
    hits
}

/// The sidebar folded away: ☰ to bring it back, then one mark per room.
fn draw_rail(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    let side = mix(pal.ground, pal.wall, 0.45);
    buf.set_style(Rect::new(r.x, r.y, r.width - 1, r.height), Style::new().bg(side));
    for y in r.top()..r.bottom() {
        buf.set_string(r.right() - 1, y, "│", Style::new().fg(pal.haze).bg(pal.ground));
    }
    buf.set_string(r.x + 1, r.y + 1, "☰", Style::new().bg(side).fg(pal.ink));
    app.hits.push((Rect::new(r.x, r.y + 1, r.width - 1, 1), Hit::Sidebar));
    let step = app.step();
    let root = app.root_of(app.focus);
    let mut y = r.y + 3;
    for i in app.top().into_iter().rev() {
        if y + 1 >= r.bottom() {
            break;
        }
        let here = i == root;
        let st = if here { Style::new().bg(pal.wall).fg(pal.ink) } else { Style::new().bg(side).fg(pal.dim) };
        buf.set_style(Rect::new(r.x, y, r.width - 1, 1), st);
        let (mark, mst) = state_mark(&app.threads[i], step, pal, st);
        buf.set_string(r.x + 1, y, mark, mst);
        app.hits.push((Rect::new(r.x, y, r.width - 1, 1), Hit::Focus(i)));
        y += 2;
    }
}

/// Right-click on a room: what you can do with it, by click or by letter.
fn draw_room_menu(buf: &mut Buffer, area: Rect, app: &mut App, pal: &Pal) {
    let Some(m) = app.room_menu.as_ref() else { return };
    let Some(i) = app.threads.iter().position(|t| t.meta.id == m.room) else { return };
    let acts = crate::app::ROOM_ACTIONS;
    let w = 30u16.min(area.width);
    let h = acts.len() as u16 + 4;
    let x = m.x.min(area.right().saturating_sub(w));
    let y = if m.y + h > area.bottom() { m.y.saturating_sub(h) } else { m.y + 1 }.max(area.y);
    let card = Rect::new(x, y, w, h.min(area.height));
    let bg = mix(pal.wall, pal.ink, 0.06);
    let base = Style::new().bg(bg).fg(pal.ink);
    // Blank the cells first: sky half-blocks would otherwise show through.
    for yy in card.top()..card.bottom() {
        buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
    }
    buf.set_string(x + 2, y + 1, fit(&app.threads[i].meta.title, w as usize - 4), base.add_modifier(Modifier::BOLD));
    let (sel, confirm) = (m.sel, m.confirm);
    let mut hits = Vec::new();
    for (k, (label, key, what)) in acts.iter().enumerate() {
        let yy = y + 3 + k as u16;
        if yy >= card.bottom() {
            break;
        }
        let row = Rect::new(x, yy, w, 1);
        let danger = *what == "delete";
        let on = k == sel;
        let st = if on { base.bg(if danger && confirm { pal.signal } else { pal.wall }) } else { base };
        buf.set_style(row, st);
        let text = if danger && confirm { "Delete for good? click again" } else { label };
        buf.set_string(x + 2, yy, fit(text, w as usize - 7), st.fg(if danger { pal.signal } else { pal.ink }).fg(if danger && confirm && on { pal.ground } else if danger { pal.signal } else { pal.ink }));
        buf.set_string(x + w - 3, yy, key.to_ascii_uppercase().to_string(), st.fg(pal.dim));
        hits.push((row, Hit::RoomAct(k)));
    }
    app.hits.extend(hits);
}

fn draw_file_menu(buf: &mut Buffer, area: Rect, app: &mut App, pal: &Pal) {
    let Some(m) = app.file_menu.as_ref() else { return };
    let is_dir = m.path.is_dir();
    let acts = crate::app::file_menu_actions(is_dir, m.paste_dir.is_some());
    let w = 28u16.min(area.width);
    let h = acts.len() as u16 + 4;
    let x = m.x.min(area.right().saturating_sub(w));
    let y = if m.y + h > area.bottom() { m.y.saturating_sub(h) } else { m.y + 1 }.max(area.y);
    let card = Rect::new(x, y, w, h.min(area.height));
    let bg = mix(pal.wall, pal.ink, 0.06);
    let base = Style::new().bg(bg).fg(pal.ink);
    for yy in card.top()..card.bottom() {
        buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
    }
    let name = m.path.file_name().and_then(|n| n.to_str()).unwrap_or("File");
    buf.set_string(x + 2, y + 1, fit(name, w as usize - 4), base.add_modifier(Modifier::BOLD));
    let sel = m.sel.min(acts.len().saturating_sub(1));
    let mut hits = Vec::new();
    for (k, (label, key, _)) in acts.iter().enumerate() {
        let yy = y + 3 + k as u16;
        if yy >= card.bottom() {
            break;
        }
        let row = Rect::new(x, yy, w, 1);
        let st = if k == sel { base.bg(pal.wall) } else { base };
        buf.set_style(row, st);
        buf.set_string(x + 2, yy, fit(label, w as usize - 7), st.fg(if k == 0 { pal.beacon } else { pal.ink }));
        buf.set_string(x + w - 3, yy, key.to_ascii_uppercase().to_string(), st.fg(pal.dim));
        hits.push((row, Hit::FileAct(k)));
    }
    app.hits.extend(hits);
}

fn draw_popup_input(buf: &mut Buffer, r: Rect, text: &str, cursor: usize, focused: bool, pal: &Pal) -> Option<Position> {
    if r.width < 4 || r.height == 0 {
        return None;
    }
    let st = if focused {
        Style::new().bg(pal.ground).fg(pal.ink)
    } else {
        Style::new().bg(mix(pal.ground, pal.wall, 0.5)).fg(pal.dim)
    };
    buf.set_style(r, st);
    let inner_w = r.width.saturating_sub(2) as usize;
    let cur_byte = cursor.min(text.len());
    let cur_col = text[..cur_byte].width();
    let scroll_col = (cur_col + 1).saturating_sub(inner_w);
    let visible = crate::app::slice_cols(text, scroll_col, scroll_col + inner_w);
    buf.set_string(r.x + 1, r.y, &visible, st);
    if focused {
        let dx = cur_col.saturating_sub(scroll_col).min(inner_w) as u16;
        Some(Position::new(r.x + 1 + dx, r.y))
    } else {
        None
    }
}

fn draw_branch_menu(buf: &mut Buffer, area: Rect, app: &mut App, pal: &Pal) -> Option<Position> {
    use crate::app::{branch_menu_actions, BranchAction, BranchMenuMode, View};
    let Some(m) = app.branch_menu.as_ref() else { return None };
    let hidden = match &app.view {
        View::GitGraph(st) => Some(&st.hidden_branches),
        _ => None,
    };
    let bg = mix(pal.wall, pal.ink, 0.06);
    let base = Style::new().bg(bg).fg(pal.ink);
    let dim_st = base.fg(pal.dim);
    let sep_st = base.fg(pal.haze);
    let mut hits: Vec<(Rect, Hit)> = Vec::new();
    let mut cursor_pos = None;

    match &m.mode {
        BranchMenuMode::Menu => {
            let acts = branch_menu_actions(&m.target);
            let has_top_group = acts.iter().any(|a| matches!(a, BranchAction::Rename | BranchAction::Push));
            let has_copy = acts.iter().any(|a| matches!(a, BranchAction::CopyName));
            let div_count = usize::from(has_top_group) + usize::from(has_copy && acts.len() > 1);
            let w = 36u16.min(area.width);
            let h = (4 + acts.len() + div_count) as u16;
            let h = h.min(area.height);
            let x = m.x.min(area.right().saturating_sub(w));
            let y = if m.y + 1 + h <= area.bottom() { m.y + 1 } else { m.y.saturating_sub(h) }.max(area.y);
            let card = Rect::new(x, y, w, h);
            for yy in card.top()..card.bottom() {
                buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
            }
            hits.push((card, Hit::GraphBranchModalCard));

            let icon = if m.target.kind == crate::git::RefKind::Tag { "⚑" } else { "⎇" };
            let title = format!("{icon} {}", m.target.name);
            if y + 1 < card.bottom() {
                buf.set_string(x + 2, y + 1, fit(&title, w.saturating_sub(4) as usize), base.fg(pal.beacon).add_modifier(Modifier::BOLD));
            }
            let mut yy = y + 2;
            if yy < card.bottom() && w >= 4 {
                buf.set_string(x + 1, yy, "─".repeat(w.saturating_sub(2) as usize), sep_st);
                yy += 1;
            }
            for (k, act) in acts.iter().enumerate() {
                if yy >= card.bottom().saturating_sub(1) {
                    break;
                }
                if (*act == BranchAction::Archive && has_top_group)
                    || (*act == BranchAction::CopyName && acts.len() > 1)
                {
                    if w >= 4 {
                        buf.set_string(x + 1, yy, "─".repeat(w.saturating_sub(2) as usize), sep_st);
                    }
                    yy += 1;
                    if yy >= card.bottom().saturating_sub(1) {
                        break;
                    }
                }
                let (label, key) = match act {
                    BranchAction::Rename => ("Rename Branch…", "R"),
                    BranchAction::Push => ("Push Branch…", "P"),
                    BranchAction::Archive => ("Create Archive", "A"),
                    BranchAction::ToggleFilter => {
                        if hidden.is_some_and(|h| h.contains(&m.target.name)) {
                            ("Select in Branches Dropdown", "U")
                        } else {
                            ("Unselect in Branches Dropdown", "U")
                        }
                    }
                    BranchAction::CopyName => ("Copy Branch Name to Clipboard", "C"),
                };
                let row = Rect::new(x, yy, w, 1);
                let st = if k == m.sel { base.bg(pal.wall) } else { base };
                buf.set_style(row, st);
                buf.set_string(x + 2, yy, fit(label, w.saturating_sub(6) as usize), st);
                buf.set_string(x + w.saturating_sub(3), yy, key, st.fg(pal.dim));
                hits.push((row, Hit::GraphBranchAct(k)));
                yy += 1;
            }
        }
        BranchMenuMode::Rename { input, cursor } => {
            let w = 46u16.min(area.width);
            let h = 7u16.min(area.height);
            let x = m.x.min(area.right().saturating_sub(w));
            let y = if m.y + 1 + h <= area.bottom() { m.y + 1 } else { m.y.saturating_sub(h) }.max(area.y);
            let card = Rect::new(x, y, w, h);
            for yy in card.top()..card.bottom() {
                buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
            }
            hits.push((card, Hit::GraphBranchModalCard));

            let hdr = format!("Rename {}", m.target.name);
            buf.set_string(x + 2, y + 1, fit(&hdr, w.saturating_sub(4) as usize), base.fg(pal.beacon).add_modifier(Modifier::BOLD));
            if y + 3 < card.bottom() {
                let inp_r = Rect::new(x + 2, y + 3, w.saturating_sub(4), 1);
                cursor_pos = draw_popup_input(buf, inp_r, input, *cursor, true, pal);
                hits.push((inp_r, Hit::GraphBranchModalOpt(0)));
            }
            if y + 5 < card.bottom() {
                let save = " Rename ";
                let cancel = " Cancel ";
                let sr = Rect::new(x + 2, y + 5, save.width() as u16, 1);
                let cr = Rect::new(sr.right() + 2, y + 5, cancel.width() as u16, 1);
                buf.set_string(sr.x, sr.y, save, Style::new().bg(pal.beacon).fg(pal.on_light).add_modifier(Modifier::BOLD));
                if cr.right() < card.right() {
                    buf.set_string(cr.x, cr.y, cancel, Style::new().bg(pal.wall).fg(pal.dim));
                    hits.push((cr, Hit::GraphBranchModalCancel));
                }
                hits.push((sr, Hit::GraphBranchModalConfirm));
            }
        }
        BranchMenuMode::Push { remotes, remote_idx, force, sel } => {
            let w = 42u16.min(area.width);
            let h = if remotes.is_empty() { 6u16 } else { 9u16 }.min(area.height);
            let x = m.x.min(area.right().saturating_sub(w));
            let y = if m.y + 1 + h <= area.bottom() { m.y + 1 } else { m.y.saturating_sub(h) }.max(area.y);
            let card = Rect::new(x, y, w, h);
            for yy in card.top()..card.bottom() {
                buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
            }
            hits.push((card, Hit::GraphBranchModalCard));

            let hdr = format!("Push {}", m.target.name);
            buf.set_string(x + 2, y + 1, fit(&hdr, w.saturating_sub(4) as usize), base.fg(pal.beacon).add_modifier(Modifier::BOLD));
            if remotes.is_empty() {
                if y + 3 < card.bottom() {
                    buf.set_string(x + 2, y + 3, "No git remotes configured.", dim_st);
                }
                if y + 4 < card.bottom() {
                    let close = " Close ";
                    let cr = Rect::new(x + 2, y + 4, close.width() as u16, 1);
                    buf.set_string(cr.x, cr.y, close, Style::new().bg(pal.wall).fg(pal.ink));
                    hits.push((cr, Hit::GraphBranchModalCancel));
                }
            } else {
                let remote_name = remotes.get(*remote_idx).map(String::as_str).unwrap_or("origin");
                if y + 3 < card.bottom() {
                    let row = Rect::new(x, y + 3, w, 1);
                    let st = if *sel == 0 { base.bg(pal.wall) } else { base };
                    buf.set_style(row, st);
                    let val = if remotes.len() > 1 {
                        format!("Remote   ◀ {remote_name} ▶")
                    } else {
                        format!("Remote   {remote_name}")
                    };
                    buf.set_string(x + 2, y + 3, fit(&val, w.saturating_sub(4) as usize), st);
                    hits.push((row, Hit::GraphBranchModalOpt(0)));
                }
                if y + 4 < card.bottom() {
                    let row = Rect::new(x, y + 4, w, 1);
                    let st = if *sel == 1 { base.bg(pal.wall) } else { base };
                    buf.set_style(row, st);
                    let lbl = if *force { "[✓] Force with lease" } else { "[ ] Force with lease" };
                    buf.set_string(x + 2, y + 4, fit(lbl, w.saturating_sub(4) as usize), st.fg(if *force { pal.signal } else { pal.ink }));
                    hits.push((row, Hit::GraphBranchModalOpt(1)));
                }
                if y + 6 < card.bottom() {
                    let push_lbl = " Push ";
                    let cancel_lbl = " Cancel ";
                    let pr = Rect::new(x + 2, y + 6, push_lbl.width() as u16, 1);
                    let cr = Rect::new(pr.right() + 2, y + 6, cancel_lbl.width() as u16, 1);
                    let pst = if *sel == 2 {
                        Style::new().bg(pal.beacon).fg(pal.on_light).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().bg(pal.wall).fg(pal.beacon).add_modifier(Modifier::BOLD)
                    };
                    let cst = if *sel == 3 {
                        Style::new().bg(pal.wall).fg(pal.ink)
                    } else {
                        Style::new().bg(pal.wall).fg(pal.dim)
                    };
                    buf.set_string(pr.x, pr.y, push_lbl, pst);
                    hits.push((pr, Hit::GraphBranchModalConfirm));
                    if cr.right() < card.right() {
                        buf.set_string(cr.x, cr.y, cancel_lbl, cst);
                        hits.push((cr, Hit::GraphBranchModalCancel));
                    }
                }
            }
        }
        BranchMenuMode::Archive { input, cursor, format_idx, sel } => {
            let w = 56u16.min(area.width);
            let h = 9u16.min(area.height);
            let x = m.x.min(area.right().saturating_sub(w));
            let y = if m.y + 1 + h <= area.bottom() { m.y + 1 } else { m.y.saturating_sub(h) }.max(area.y);
            let card = Rect::new(x, y, w, h);
            for yy in card.top()..card.bottom() {
                buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
            }
            hits.push((card, Hit::GraphBranchModalCard));

            let hdr = format!("Create archive · {}", m.target.name);
            buf.set_string(x + 2, y + 1, fit(&hdr, w.saturating_sub(4) as usize), base.fg(pal.beacon).add_modifier(Modifier::BOLD));
            if y + 3 < card.bottom() {
                let inp_r = Rect::new(x + 2, y + 3, w.saturating_sub(4), 1);
                cursor_pos = draw_popup_input(buf, inp_r, input, *cursor, *sel == 0, pal);
                hits.push((inp_r, Hit::GraphBranchModalOpt(0)));
            }
            if y + 5 < card.bottom() {
                let row = Rect::new(x, y + 5, w, 1);
                let fst = if *sel == 1 { base.bg(pal.wall) } else { base };
                buf.set_style(row, fst);
                let z_lbl = if *format_idx == 0 { " (•) .zip " } else { " ( ) .zip " };
                let t_lbl = if *format_idx == 1 { " (•) .tar.gz " } else { " ( ) .tar.gz " };
                let zr = Rect::new(x + 2, y + 5, z_lbl.width() as u16, 1);
                let tr = Rect::new(zr.right() + 1, y + 5, t_lbl.width() as u16, 1);
                buf.set_string(zr.x, zr.y, z_lbl, fst.fg(if *format_idx == 0 { pal.beacon } else { pal.dim }));
                hits.push((zr, Hit::GraphBranchModalOpt(1)));
                if tr.right() < card.right() {
                    buf.set_string(tr.x, tr.y, t_lbl, fst.fg(if *format_idx == 1 { pal.beacon } else { pal.dim }));
                    hits.push((tr, Hit::GraphBranchModalOpt(2)));
                }
            }
            if y + 7 < card.bottom() {
                let create_lbl = " Create Archive ";
                let cancel_lbl = " Cancel ";
                let ar = Rect::new(x + 2, y + 7, create_lbl.width() as u16, 1);
                let cr = Rect::new(ar.right() + 2, y + 7, cancel_lbl.width() as u16, 1);
                let ast = if *sel == 0 || *sel == 2 {
                    Style::new().bg(pal.beacon).fg(pal.on_light).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().bg(pal.wall).fg(pal.beacon).add_modifier(Modifier::BOLD)
                };
                let cst = if *sel == 3 {
                    Style::new().bg(pal.wall).fg(pal.ink)
                } else {
                    Style::new().bg(pal.wall).fg(pal.dim)
                };
                buf.set_string(ar.x, ar.y, create_lbl, ast);
                hits.push((ar, Hit::GraphBranchModalConfirm));
                if cr.right() < card.right() {
                    buf.set_string(cr.x, cr.y, cancel_lbl, cst);
                    hits.push((cr, Hit::GraphBranchModalCancel));
                }
            }
        }
    }
    app.hits.extend(hits);
    cursor_pos
}

fn draw_branches_dropdown(buf: &mut Buffer, area: Rect, app: &mut App, pal: &Pal) {
    use crate::app::View;
    let (all_branches, refs, hidden) = match &app.view {
        View::GitGraph(st) => (st.all_branches, st.available_refs.clone(), st.hidden_branches.clone()),
        _ => return,
    };
    let Some(dd) = app.branches_dropdown.as_mut() else { return };
    let w = 40u16.min(area.width);
    let max_vis = area.height.saturating_sub(6).clamp(4, 14) as usize;
    let shown_refs = refs.len().min(max_vis);
    let h = (5 + shown_refs + usize::from(refs.is_empty())) as u16;
    let h = h.min(area.height);
    let x = dd.x.min(area.right().saturating_sub(w));
    let y = dd.y.min(area.bottom().saturating_sub(h)).max(area.y);
    let card = Rect::new(x, y, w, h);
    dd.area = Some(card);
    let bg = mix(pal.wall, pal.ink, 0.06);
    let base = Style::new().bg(bg).fg(pal.ink);
    for yy in card.top()..card.bottom() {
        buf.set_string(card.x, yy, " ".repeat(card.width as usize), base);
    }

    let mut hits = Vec::new();
    let r0 = Rect::new(x, y + 1, w, 1);
    let all_on = all_branches && hidden.is_empty();
    let st0 = if dd.sel == 0 { base.bg(pal.wall) } else { base };
    buf.set_style(r0, st0);
    let mark0 = if all_on { "●" } else { "○" };
    buf.set_string(x + 2, y + 1, format!("{mark0} All branches"), st0.fg(if all_on { pal.beacon } else { pal.ink }));
    hits.push((r0, Hit::GraphBranchFilterAll));

    if y + 2 < card.bottom() {
        let r1 = Rect::new(x, y + 2, w, 1);
        let st1 = if dd.sel == 1 { base.bg(pal.wall) } else { base };
        buf.set_style(r1, st1);
        let mark1 = if !all_branches { "●" } else { "○" };
        buf.set_string(x + 2, y + 2, format!("{mark1} Current branch only"), st1.fg(if !all_branches { pal.beacon } else { pal.ink }));
        hits.push((r1, Hit::GraphBranchFilterCurrent));
    }

    if y + 3 < card.bottom() && w >= 4 {
        buf.set_string(x + 1, y + 3, "─".repeat(w.saturating_sub(2) as usize), base.fg(pal.haze));
    }

    if refs.is_empty() {
        if y + 4 < card.bottom() {
            buf.set_string(x + 2, y + 4, "No branches found.", base.fg(pal.dim));
        }
    } else {
        let list_h = card.bottom().saturating_sub(y + 5).max(1) as usize;
        if dd.snap {
            if dd.sel >= 2 {
                let ridx = dd.sel - 2;
                if ridx < dd.scroll {
                    dd.scroll = ridx;
                } else if ridx >= dd.scroll + list_h {
                    dd.scroll = ridx + 1 - list_h;
                }
            } else {
                dd.scroll = 0;
            }
            dd.snap = false;
        }
        dd.scroll = dd.scroll.min(refs.len().saturating_sub(list_h));
        for (n, gref) in refs.iter().enumerate().skip(dd.scroll).take(list_h) {
            let yy = y + 4 + (n - dd.scroll) as u16;
            if yy >= card.bottom().saturating_sub(1) {
                break;
            }
            let row = Rect::new(x, yy, w, 1);
            let on = dd.sel == 2 + n;
            let st = if on { base.bg(pal.wall) } else { base };
            buf.set_style(row, st);
            let checked = !hidden.contains(&gref.name);
            let box_ch = if checked { "[✓]" } else { "[ ]" };
            let tag = match gref.kind {
                crate::git::RefKind::Head => "head",
                crate::git::RefKind::Branch => "branch",
                crate::git::RefKind::Remote => "remote",
                crate::git::RefKind::Tag => "tag",
            };
            let lbl = format!("{box_ch} {}", gref.name);
            buf.set_string(x + 2, yy, fit(&lbl, w.saturating_sub(11) as usize), st.fg(if checked { pal.ink } else { pal.dim }));
            buf.set_string(x + w.saturating_sub(8), yy, format!("{tag:>6}"), st.fg(pal.dim));
            hits.push((row, Hit::GraphBranchFilterToggle(gref.name.clone())));
        }
    }
    app.hits.extend(hits);
}

/// Turn sky half-blocks in `r` into plain cells of their average colour, so a
/// style laid over them (a highlight, a menu) can't light their top half.
fn flatten_sky(buf: &mut Buffer, r: Rect) {
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                if c.symbol() == "▀" || c.symbol().chars().next().is_some_and(|ch| ('\u{2800}'..='\u{28FF}').contains(&ch)) {
                    let flat = mix(c.fg, c.bg, 0.5);
                    c.set_char(' ').set_bg(flat);
                }
            }
        }
    }
}

fn put(buf: &mut Buffer, r: Rect, text: &str, style: Style) {
    if r.width>0 && r.height>0 {buf.set_string(r.x,r.y,fit(text,r.width as usize),style);}
}

fn draw_empty(buf: &mut Buffer, r: Rect, pal: &Pal, installed: &[(String, bool)]) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let width = r.width.saturating_sub(6).min(48);
    let x = r.x + (r.width - width) / 2;
    let mut y = r.y + r.height.saturating_sub(installed.len() as u16 + 10) / 3;
    if y < r.bottom() {
        buf.set_string(x, y, "Who works with you?", Style::new().fg(pal.ink).add_modifier(Modifier::BOLD));
        y += 2;
    }
    for (name, ready) in installed {
        if y >= r.bottom() { break; }
        let rect = Rect::new(x, y, width, 1);
        let style = Style::new().bg(pal.wall).fg(if *ready { pal.ink } else { pal.dim });
        let action = if *ready { "Start room → " } else { "Unavailable  " };
        buf.set_style(rect, style);
        buf.set_string(x + 1, y, fit(name, width as usize - action.width() - 2), style);
        buf.set_string(rect.right() - action.width() as u16, y, action, style.fg(if *ready { pal.beacon } else { pal.dim }));
        if *ready { hits.push((rect, Hit::Run(format!("new {name}")))); }
        y += 1;
    }
    hits
}

fn draw_diff(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    let has_turn = app.diff_has_turn();
    let (mode, nav) = match &app.view {
        View::Diff { mode, nav, .. } => (*mode, *nav),
        _ => return,
    };
    let View::Diff { tid, text, scroll, cache, sel, preview, confirm, .. } = &mut app.view else { return };
    if r.height == 0 || r.width < 12 {
        return;
    }
    let hs = Style::new().bg(pal.wall).fg(pal.ink);
    let targets = crate::app::diff_targets(text);
    let files: Vec<_> = targets.iter().enumerate().filter(|(_, t)| t.kind == crate::app::DiffKind::File).collect();
    let adds = text.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
    let dels = text.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
    buf.set_style(Rect::new(r.x, r.y, r.width, 1), hs);
    buf.set_string(r.x + 1, r.y, fit(&format!("Changes · {} files  +{adds} −{dels}", files.len()), r.width as usize - 6), hs);
    let refresh = Rect::new(r.right() - 4, r.y, 3, 1);
    buf.set_string(refresh.x, refresh.y, " ↻ ", hs.fg(pal.beacon));
    app.hits.push((refresh, Hit::RefreshChanges));

    let mut skip = 1;
    if r.height > 2 {
        use crate::app::DiffMode;
        let mut x = r.x + 1;
        for (m, label) in [(DiffMode::Unstaged, "Unstaged"), (DiffMode::Staged, "Staged"),
            (DiffMode::All, "All"), (DiffMode::Turn, "Turn")]
        {
            if m == DiffMode::Turn && !has_turn && mode != m {
                continue;
            }
            let w = label.width() as u16;
            if x + w >= r.right() {
                break;
            }
            let style = if m == mode { hs.fg(pal.beacon).add_modifier(Modifier::BOLD | Modifier::UNDERLINED) } else { Style::new().fg(pal.dim) };
            buf.set_string(x, r.y + 1, label, style);
            app.hits.push((Rect::new(x, r.y + 1, w, 1), Hit::DiffMode(m)));
            x += w + if r.width < 32 { 1 } else { 2 };
        }
        skip += 1;
    }

    *sel = (*sel).min(targets.len().saturating_sub(1));
    let current = files.partition_point(|(idx, _)| *idx <= *sel).saturating_sub(1);
    let mut body = Rect::new(r.x, r.y + skip, r.width, r.height - skip);
    if body.height == 0 {
        return;
    }
    let Some((_, file)) = files.get(current) else {
        for (n, line) in text.lines().take(body.height as usize).enumerate() {
            buf.set_string(body.x + 1, body.y + n as u16, fit(&workspace_line(line), body.width as usize - 2), Style::new().fg(pal.dim));
        }
        return;
    };
    let raw: Vec<_> = text.lines().collect();
    let list = if !*preview {
        Some(body)
    } else if body.width >= 66 {
        let width = (body.width / 3).clamp(20, 28);
        let list = Rect::new(body.x, body.y, width, body.height);
        for y in body.top()..body.bottom() {
            buf.set_string(body.x + width, y, "│", Style::new().fg(pal.haze));
        }
        body = Rect::new(body.x + width + 1, body.y, body.width - width - 1, body.height);
        Some(list)
    } else {
        None
    };

    if let Some(list) = list {
        app.sel_regions.push(list);
        let h = list.height as usize;
        let top = app.diff_list_top.unwrap_or_else(|| current.saturating_sub(h / 2)).min(files.len().saturating_sub(h));
        app.diff_list = Some((list, top));
        for (n, (idx, file)) in files.iter().skip(top).take(h).enumerate() {
            let row = Rect::new(list.x, list.y + n as u16, list.width, 1);
            let active = top + n == current;
            let base = Style::new().bg(if active { pal.wall } else { pal.ground }).fg(pal.ink);
            let meta = raw[file.line + 1..file.end_line.min(raw.len())].iter().take_while(|l| !l.starts_with("@@"));
            let (status, color) = if file.rename_from.is_some() { ("R", pal.beacon) }
                else if file.old_header == "--- /dev/null" || meta.clone().any(|l| l.starts_with("new file mode ")) { ("A", pal.ok) }
                else if file.new_header == "+++ /dev/null" || meta.clone().any(|l| l.starts_with("deleted file mode ")) { ("D", pal.ember) }
                else { ("M", pal.signal) };
            buf.set_style(row, base);
            buf.set_string(row.x + 1, row.y, if active && *preview { "▾" } else { "›" }, base.fg(pal.dim));
            buf.set_string(row.x + 3, row.y, fit(&one_line(&workspace_line(&file.path), 180), row.width.saturating_sub(9) as usize), base);
            buf.set_string(row.right() - 5, row.y, status, base.fg(color));
            app.hits.push((Rect::new(row.x, row.y, row.width - 4, 1), Hit::DiffFile(*idx)));

            let action = Rect::new(row.right() - 4, row.y, 3, 1);
            let (symbol, color) = if mode == crate::app::DiffMode::Staged { (" − ", pal.beacon) } else { (" + ", pal.ok) };
            buf.set_string(action.x, action.y, symbol, base.fg(color).add_modifier(Modifier::BOLD));
            app.hits.push((action, Hit::DiffIndex { tid: *tid, mode, path: file.path.clone() }));
        }
    }
    if !*preview {
        app.body_h = body.height.saturating_add(1);
        return;
    }

    let collapse = " ‹ Files ";
    let button = Rect::new(body.right() - collapse.width() as u16, body.y, collapse.width() as u16, 1);
    buf.set_style(Rect::new(body.x, body.y, body.width, 1), hs);
    buf.set_string(body.x + 1, body.y, fit(&one_line(&workspace_line(&file.path), 180), body.width.saturating_sub(button.width + 2) as usize),
        hs.add_modifier(Modifier::BOLD));
    buf.set_string(button.x, button.y, collapse, hs.fg(pal.beacon).add_modifier(Modifier::BOLD));
    app.hits.push((button, Hit::DiffClosePreview));
    body.y += 1;
    body.height -= 1;
    if body.height >= 2 {
        app.hits.extend(draw_diff_actions(buf, Rect::new(body.x, body.y, body.width, 1), pal, mode, *confirm, nav));
        body.y += 1;
        body.height -= 1;
    }
    if body.height == 0 {
        return;
    }

    let end = file.end_line.min(raw.len());
    let Some(start) = (file.line + 1..end).find(|i| raw[*i].starts_with("@@ ")) else {
        let message = if raw[file.line..end].iter().any(|l| l.starts_with("Binary files")) { "Binary file changed" } else { "No text changes" };
        buf.set_string(body.x + 1, body.y, fit(message, body.width as usize - 2), Style::new().fg(pal.dim));
        return;
    };
    app.body_h = body.height.saturating_add(1);
    let w = body.width.saturating_sub(4);
    app.sel_regions.push(Rect::new(body.x + 2, body.y, w, body.height));
    if cache.as_ref().is_none_or(|(cw, _)| *cw != w) {
        *cache = Some((w, diff_code_lines(&raw, w, pal)));
    }
    let lines = &cache.as_ref().unwrap().1;

    let selected = targets.get(*sel).cloned();
    let confirm = *confirm;

    let vis_start = lines.partition_point(|(raw_idx, _)| *raw_idx < start);
    let vis_end = lines.partition_point(|(raw_idx, _)| *raw_idx < end);
    let height = body.height as usize;
    *scroll = (*scroll).clamp(vis_start, vis_end.saturating_sub(height).max(vis_start));
    let mut hits: Vec<(Rect, Hit)> = Vec::new();
    for (k, (raw_idx, l)) in lines[vis_start..vis_end].iter().skip(*scroll - vis_start).take(height).enumerate() {
        let y = body.y + k as u16;
        let row = Rect::new(body.x, y, body.width, 1);
        let is_header = selected.as_ref().is_some_and(|t| t.line == *raw_idx);
        let in_body = selected.as_ref().is_some_and(|t| *raw_idx > t.line && *raw_idx < t.end_line);
        buf.set_line(body.x + 2, y, l, w);
        if is_header {
            let bg = if confirm { mix(pal.ground, pal.ember, 0.22) } else { pal.wall };
            let mark = if confirm { pal.ember } else { pal.beacon };
            buf.set_style(row, Style::new().bg(bg));
            buf.set_string(body.x, y, "▌", Style::new().bg(bg).fg(mark));
        } else if in_body {
            let mark = if confirm { pal.ember } else { pal.dim };
            buf.set_string(body.x, y, "│", Style::new().fg(mark));
        }
        if let Some(idx) = targets.partition_point(|t| t.line <= *raw_idx).checked_sub(1) {
            hits.push((row, Hit::DiffSel(idx)));
        }
    }
    app.hits.extend(hits);
}

fn draw_diff_actions(buf: &mut Buffer, r: Rect, pal: &Pal, mode: crate::app::DiffMode, confirm: bool, nav: bool) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let label = |short, hint| if nav { hint } else { short };
    let actions = if confirm {
        vec![(label("Confirm discard", "y Confirm discard"), Hit::DiffDiscard, pal.ember), (label("Cancel", "n Cancel"), Hit::DiffCancel, pal.ink)]
    } else if mode == crate::app::DiffMode::Staged {
        vec![(label("Unstage", "U Unstage"), Hit::DiffUnstage, pal.beacon), (label("Quote", "↵ Quote"), Hit::DiffQuote, pal.ink)]
    } else {
        vec![(label("Stage", "s Stage"), Hit::DiffStage, pal.ok), (label("Discard", "x Discard"), Hit::DiffDiscard, pal.ember),
            (label("Quote", "↵ Quote"), Hit::DiffQuote, pal.ink)]
    };
    let mut x = r.x + 1;
    for (label, hit, color) in actions {
        let w = label.width() as u16;
        if x + w > r.right() {
            break;
        }
        buf.set_string(x, r.y, label, Style::new().fg(color));
        hits.push((Rect::new(x, r.y, w, 1), hit));
        x += w + 2;
    }
    hits
}

fn parse_diff_hunk_header(hunk: &str) -> (usize, usize, String) {
    let mut ranges = hunk.split_whitespace();
    let first = |range: Option<&str>| range.and_then(|s| s.get(1..))
        .and_then(|s| s.split(',').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
    let old = first(ranges.next());
    let new = first(ranges.next());
    let title = format!("  Line {new}{}", hunk.split_once(" @@").map_or(String::new(), |(_, context)| workspace_line(context)));
    (old, new, title)
}

fn diff_code_lines(raw: &[&str], width: u16, pal: &Pal) -> Vec<(usize, Line<'static>)> {
    wrap_diff_lines(raw, "", width, pal, false)
}

fn diff_wrapped_file_lines(raw: &[&str], default_lang: &str, width: u16, pal: &Pal) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = wrap_diff_lines(raw, default_lang, width, pal, true)
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    if out.is_empty() {
        let msg = if raw.iter().any(|l| l.starts_with("Binary files ") || *l == "GIT binary patch") {
            "Binary file changed"
        } else {
            "No text changes"
        };
        out.push(Line::styled(fit(msg, width as usize), Style::new().fg(pal.dim)));
    }
    out
}

fn wrap_diff_lines(raw: &[&str], default_lang: &str, width: u16, pal: &Pal, blank_between_hunks: bool) -> Vec<(usize, Line<'static>)> {
    let mut lang = default_lang.to_string();
    let (mut old, mut new) = (0usize, 0usize);
    let mut in_hunk = false;
    let w = width as usize;
    let gutter = if w >= 36 { 12 } else { 6 };
    let code_w = w.saturating_sub(gutter + 2).max(1);
    let blank_nums = " ".repeat(gutter);
    let number = |n: Option<usize>| n.map(|n| n.to_string()).unwrap_or_default();
    let mut out = Vec::new();
    for (raw_idx, line) in raw.iter().enumerate() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
            lang = default_lang.to_string();
            continue;
        }
        if !in_hunk && let Some(path) = line.strip_prefix("+++ ")
            && let Some(path) = crate::app::unquote_diff_header_path(path, "b/")
        {
            lang = crate::hl::lang_of(&path).to_string();
        }
        if let Some(hunk) = line.strip_prefix("@@ ") {
            let title;
            (old, new, title) = parse_diff_hunk_header(hunk);
            in_hunk = true;
            if blank_between_hunks && !out.is_empty() {
                out.push((raw_idx, Line::default()));
            }
            let title_style = Style::new().fg(pal.beacon);
            let inner = title.trim_start();
            let wrap_w = w.saturating_sub(2).max(1);
            for range in preview_wrap(inner, wrap_w) {
                let text = format!("  {}", inner[range].trim_start());
                out.push((raw_idx, Line::styled(fit(&text, w), title_style)));
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        let (before, after, sign, color, bg, code) = match line.as_bytes().first() {
            Some(b'+') => {
                new += 1;
                (None, Some(new - 1), "+", pal.ok, mix(pal.ground, pal.ok, 0.12), &line[1..])
            }
            Some(b'-') => {
                old += 1;
                (Some(old - 1), None, "−", pal.ember, mix(pal.ground, pal.ember, 0.12), &line[1..])
            }
            Some(b' ') => {
                old += 1;
                new += 1;
                (Some(old - 1), Some(new - 1), " ", pal.dim, pal.ground, &line[1..])
            }
            _ => {
                let text = workspace_line(line);
                let style = Style::new().fg(pal.dim);
                for range in preview_wrap(&text, w.max(1)) {
                    out.push((raw_idx, Line::styled(text[range].to_string(), style)));
                }
                continue;
            }
        };
        let nums = if gutter == 12 {
            format!("{:>5} {:>5} ", number(before), number(after))
        } else {
            format!("{:>5} ", number(after.or(before)))
        };
        let code_text = workspace_line(code);
        let base = Style::new().bg(bg).fg(pal.ink);
        for (range, body) in wrap_highlighted_ranges(&code_text, &lang, base, &pal.syn, code_w) {
            let first = range.start == 0;
            let mut spans = vec![
                Span::styled(if first { fit(&nums, gutter) } else { blank_nums.clone() }, base.fg(pal.dim)),
                Span::styled(if first { format!("{sign} ") } else { "  ".to_string() }, base.fg(color)),
            ];
            let chunk_w = code_text[range].width();
            spans.extend(body);
            let pad = w.saturating_sub(gutter + 2 + chunk_w);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), base));
            }
            out.push((raw_idx, Line::from(spans)));
        }
    }
    out
}

fn workspace_line(line: &str) -> String {
    line.replace('\t', "    ").replace(char::is_control, "�")
}

fn preview_wrap(line: &str, width: usize) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    if line.width() <= width {
        rows.push(0..line.len());
        return rows;
    }

    let mut start = 0;
    let mut end = 0;
    let mut col = 0;
    let mut gap = None;
    let mut seen_text = false;
    for grapheme in Span::raw(line).styled_graphemes(Style::new()) {
        let w = grapheme.symbol.width();
        if col + w > width && start < end {
            let (cut, cut_col) = gap.take().unwrap_or((end, col));
            rows.push(start..cut);
            start = cut;
            col -= cut_col;
            if col + w > width && start < end {
                rows.push(start..end);
                start = end;
                col = 0;
            }
            seen_text = start < end;
        }
        end += grapheme.symbol.len();
        col += w;
        if grapheme.symbol == " " {
            if seen_text {
                gap = Some((end, col));
            }
        } else {
            seen_text = true;
        }
    }
    rows.push(start..end);
    rows
}

fn wrap_highlighted_ranges(line: &str, lang: &str, base: Style, syn: &crate::theme::Syn, width: usize) -> Vec<(std::ops::Range<usize>, Vec<Span<'static>>)> {
    let highlighted = crate::hl::line(line, lang, syn, base);
    let mut spans = highlighted.iter().peekable();
    let mut offset = 0;
    let mut out = Vec::new();
    for range in preview_wrap(line, width) {
        let mut row = Vec::new();
        while let Some(span) = spans.peek() {
            let end = offset + span.content.len();
            let start_in_span = range.start.saturating_sub(offset);
            let end_in_span = range.end.min(end).saturating_sub(offset);
            if start_in_span < end_in_span {
                row.push(Span::styled(span.content[start_in_span..end_in_span].to_string(), span.style));
            }
            if range.end < end {
                break;
            }
            spans.next();
            offset = end;
        }
        out.push((range, row));
    }
    out
}

fn file_preview_layout(contents: &str, lang: &str, width: u16, pal: &Pal) -> crate::explorer::PreviewLayout {
    use crate::explorer::{PreviewLayout, PreviewRow};

    let numbers = contents.lines().count().to_string().len().max(2);
    let gutter = numbers + 2;
    let text_width = (width as usize).saturating_sub(gutter + 1).max(2);
    let base = Style::new().bg(pal.ground).fg(pal.ink);
    let mut rows = Vec::new();

    for (number, line) in contents.lines().enumerate() {
        let line = workspace_line(line);
        for (range, body) in wrap_highlighted_ranges(&line, lang, base, &pal.syn, text_width) {
            let label = if range.start == 0 { format!(" {:>numbers$} ", number + 1) } else { " ".repeat(gutter) };
            let mut row = vec![Span::styled(label, base.fg(pal.dim))];
            row.extend(body);
            rows.push(PreviewRow { origin: (number, range.start), line: Line::from(row) });
        }
    }
    PreviewLayout { width, gutter: gutter as u16, rows }
}

/// Both file viewers use the same title and action rows. The returned rectangle
/// is the content viewport, so scrolling and mouse targets follow the layout.
fn file_header(
    buf: &mut Buffer, r: Rect, path: &std::path::Path, title: &str, status: &str,
    explorer: bool, actions: Vec<(&str, &str, Hit)>, hits: &mut Vec<(Rect, Hit)>, pal: &Pal,
) -> Rect {
    let header = Style::new().bg(pal.wall).fg(pal.ink);
    buf.set_style(Rect::new(r.x, r.y, r.width, 1), header);
    let mut end = r.right();
    if explorer {
        end -= 3;
        buf.set_string(end, r.y, " × ", header.fg(pal.dim));
        hits.push((Rect::new(end, r.y, 3, 1), Hit::FileClosePreview));
    }
    let more = if r.width >= 32 { " Actions ▾ " } else { " ⋯ " };
    end -= more.width() as u16;
    buf.set_string(end, r.y, more, header.fg(pal.beacon));
    hits.push((Rect::new(end, r.y, more.width() as u16, 1), Hit::FileOptions(path.to_owned())));

    let mut x = r.x + 1;
    if !status.is_empty() && end.saturating_sub(x) as usize >= status.width() + 7 {
        buf.set_string(x, r.y, status, header.fg(pal.beacon));
        x += status.width() as u16 + 1;
    }
    let name = tail(&workspace_line(title), end.saturating_sub(x + 1) as usize);
    buf.set_string(x, r.y, name, header.add_modifier(Modifier::BOLD));
    if !explorer {
        hits.push((Rect::new(r.x, r.y, end - r.x, 1), Hit::FileSideFocus));
    }

    let mut y = r.y + 1;
    if r.height >= 3 && !actions.is_empty() {
        let compact = actions.iter().map(|(long, _, _)| long.width() + 3).sum::<usize>() > r.width as usize;
        let button = header.bg(mix(pal.wall, pal.ink, 0.09));
        let mut x = r.x + 1;
        for (long, short, hit) in actions {
            let label = if compact { short } else { long };
            let w = label.width() as u16 + 2;
            if x + w > r.right() {
                if y == r.y + 1 && r.height >= 9 {
                    x = r.x + 1;
                    y += 1;
                } else {
                    break;
                }
            }
            if x + w > r.right() { continue; }
            let style = match hit {
                Hit::FileSideSave => button.fg(pal.ok).add_modifier(Modifier::BOLD),
                Hit::FileSideDelRow => button.fg(pal.ember),
                _ => button,
            };
            buf.set_string(x, y, format!(" {label} "), style);
            hits.push((Rect::new(x, y, w, 1), hit));
            x += w + 1;
        }
        y += 1;
    }
    Rect::new(r.x, y, r.width, r.bottom().saturating_sub(y))
}

fn draw_files(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::explorer::{Kind, Preview};
    if r.height < 3 || r.width < 16 {
        return;
    }
    let files = &mut app.explorer;
    let header = Style::new().bg(pal.wall).fg(pal.ink);
    let plain = Style::new().bg(pal.ground).fg(pal.ink);
    buf.set_style(r, plain);
    buf.set_style(Rect::new(r.x, r.y, r.width, 1), header);
    let name = files.root.file_name().unwrap_or(files.root.as_os_str()).to_string_lossy();
    let refresh_label = if r.width >= 40 { " ↻ Refresh " } else { " ↻ " };
    let refresh = Rect::new(r.right() - refresh_label.width() as u16, r.y, refresh_label.width() as u16, 1);
    let title = fit(&format!("Files · {}", workspace_line(&name)), (refresh.x - r.x - 2) as usize);
    buf.set_string(r.x + 1, r.y, &title, header.add_modifier(Modifier::BOLD));
    let hint = if r.width >= 82 { "Click to preview · double-click or Enter to open" } else { "Enter to open" };
    let hx = r.x + title.width() as u16 + 4;
    if hx + (hint.width() as u16) < refresh.x {
        buf.set_string(hx, r.y, hint, header.fg(pal.dim));
    }
    buf.set_string(refresh.x, refresh.y, refresh_label, header.fg(pal.beacon));
    app.hits.push((refresh, Hit::FileRefresh));

    let body = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    let (tree, preview) = if files.preview_path.is_none() {
        (body, None)
    } else if body.width >= 58 {
        let width = (body.width / 3).clamp(20, 32);
        for y in body.top()..body.bottom() {
            buf.set_string(body.x + width, y, "│", plain.fg(pal.haze));
        }
        (Rect::new(body.x, body.y, width, body.height),
            Some(Rect::new(body.x + width + 1, body.y, body.width - width - 1, body.height)))
    } else if body.height >= 9 {
        let height = (body.height / 3).clamp(3, 7);
        (Rect::new(body.x, body.y, body.width, height),
            Some(Rect::new(body.x, body.y + height, body.width, body.height - height)))
    } else {
        (Rect::default(), Some(body))
    };

    if tree.height > 0 {
        app.sel_regions.push(tree);
        files.tree_area = Some(tree);
        let top = files.top;
        let rows = files.rows();
        let top = top.min(rows.len().saturating_sub(tree.height as usize));
        for (n, (entry, depth)) in rows.iter().skip(top).take(tree.height as usize).enumerate() {
            let row = Rect::new(tree.x, tree.y + n as u16, tree.width, 1);
            let active = files.selected.as_ref() == Some(&entry.path);
            let base = if active {
                header.bg(mix(pal.wall, pal.beacon, 0.15)).add_modifier(Modifier::BOLD)
            } else { plain };
            let icon = match entry.kind {
                Kind::Folder if files.expanded.contains(&entry.path) => match files.folders.get(&entry.path) {
                    Some(Some(Err(_))) => "!",
                    Some(Some(Ok(_))) => "▾",
                    _ => "…",
                },
                Kind::Folder => "▸",
                Kind::File => "·",
                Kind::Link => "↗",
                Kind::Other => "◇",
            };
            let name = entry.path.file_name().unwrap_or_default().to_string_lossy();
            let indent = (depth * 2).min(tree.width.saturating_sub(10) as usize);
            let line = fit(&format!("{}{icon} {}", " ".repeat(indent), one_line(&workspace_line(&name), 160)), tree.width as usize - 2);
            buf.set_style(row, base);
            if active { buf.set_string(row.x, row.y, "▌", base.fg(pal.beacon)); }
            buf.set_string(row.x + 1, row.y, line, base);
            app.hits.push((row, Hit::FileEntry(entry.path.clone())));
        }
        let used = rows.len().saturating_sub(top).min(tree.height as usize) as u16;
        if used < tree.height {
            app.hits.push((Rect::new(tree.x, tree.y + used, tree.width, tree.height - used), Hit::FileEntry(files.root.clone())));
        }
        if rows.is_empty() {
            let message = match files.folders.get(&files.root) {
                Some(Some(Ok(_))) => "This folder is empty.",
                Some(Some(Err(error))) => error,
                _ => "Reading workspace…",
            };
            buf.set_string(tree.x + 1, tree.y, fit(message, tree.width as usize - 2), plain.fg(pal.dim));
        }
        files.top = top;
    }
    let (Some(preview), Some(path)) = (preview, files.preview_path.as_ref()) else { return };
    let rel = path.strip_prefix(&files.root).unwrap_or(path).to_string_lossy();
    let truncated = matches!(&files.preview, Some(Ok(Preview::Text(t))) if t.truncated);
    let mut actions = Vec::new();
    if matches!(&files.preview, Some(Ok(Preview::Text(_) | Preview::Pdf { .. }))) {
        actions.push(("Copy contents", "Text", Hit::FileCopyContents(path.clone())));
    }
    actions.push(("Open file", "Open", Hit::FileSideOpenFull(path.clone())));
    actions.push(("Open beside chat", "Beside chat", Hit::FileSideOpen(path.clone())));
    let status = if truncated { "Read-only preview" } else { "Preview" };
    let view = file_header(buf, preview, path, &rel, status, true, actions, &mut app.hits, pal);
    files.preview_area = Some(view);
    if view.height == 0 {
        return;
    }
    match &mut files.preview {
        Some(Ok(Preview::Text(text))) => {
            app.sel_regions.push(view);
            if files.preview_layout.as_ref().is_none_or(|layout| layout.width != view.width) {
                let anchor = files.preview_layout.as_ref().and_then(|layout| layout.rows.get(files.preview_top)).map(|row| row.origin);
                let path_name = path.to_string_lossy();
                let layout = if let Some(delim) = crate::csv::delim_of(path) {
                    csv_preview_layout(&text.contents, delim, view.width, pal)
                } else {
                    file_preview_layout(&text.contents, crate::hl::lang_of(&path_name), view.width, pal)
                };
                if let Some(anchor) = anchor {
                    files.preview_top = layout.rows.partition_point(|row| row.origin <= anchor).saturating_sub(1);
                }
                files.preview_layout = Some(layout);
            }
            let layout = files.preview_layout.as_ref().unwrap();
            let gutter = layout.gutter;
            let rows = &layout.rows;
            let h = view.height as usize;
            files.preview_top = files.preview_top.min(rows.len().saturating_sub(h));
            for (k, row) in rows.iter().skip(files.preview_top).take(h).enumerate() {
                buf.set_line(view.x, view.y + k as u16, &row.line, view.width);
            }
            if rows.is_empty() {
                buf.set_string(view.x + 1, view.y, "Empty file", plain.fg(pal.dim));
            }
            app.sel_regions.push(Rect::new(view.x + gutter, view.y, view.width.saturating_sub(gutter), view.height));
        }
        Some(Ok(Preview::Image(picture))) => {
            draw_file_picture(buf, view, picture, &mut files.preview_top);
        }
        Some(Ok(Preview::Video(play))) => {
            draw_file_video(buf, view, play, &mut app.hits, pal);
        }
        Some(Ok(Preview::Pdf { index, pages, picture })) => {
            let label = format!("Page {}/{}", *index + 1, *pages);
            buf.set_style(Rect::new(view.x, view.y, view.width, 1), header);
            buf.set_string(view.x + 4, view.y, fit(&label, view.width as usize - 8), header);
            for (enabled, x, arrow, delta) in [
                (*index > 0, view.x, " ‹ ", -1),
                (*index + 1 < *pages, view.right() - 3, " › ", 1),
            ] {
                buf.set_string(x, view.y, arrow, header.fg(if enabled { pal.beacon } else { pal.dim }));
                if enabled {
                    app.hits.push((Rect::new(x, view.y, 3, 1), Hit::FilePdfPage(delta)));
                }
            }
            let page = Rect::new(view.x, view.y + 1, view.width, view.height - 1);
            files.preview_area = Some(page);
            draw_file_picture(buf, page, picture, &mut files.preview_top);
        }
        Some(Ok(Preview::PdfDoc(_))) => {}
        Some(Ok(Preview::PdfNeedsEngine { installing })) => {
            let label = if *installing { " Installing PDFium… " } else { " Install PDFium (~4 MB) " };
            let btn_st = if *installing {
                plain.fg(pal.dim)
            } else {
                Style::new().bg(pal.wall).fg(pal.beacon).add_modifier(Modifier::BOLD)
            };
            let max_w = view.width.saturating_sub(2) as usize;
            let shown = fit(label, max_w);
            buf.set_string(view.x + 1, view.y, &shown, btn_st);
            if !*installing && max_w > 0 {
                app.hits.push((Rect::new(view.x + 1, view.y, shown.width() as u16, 1), Hit::FilePdfInstall));
                if view.height > 1 {
                    buf.set_string(view.x + 1, view.y + 1, fit("Click or press Enter · one-time download to view PDFs", max_w), plain.fg(pal.dim));
                }
            }
        }
        Some(Err(error)) => {
            buf.set_string(view.x + 1, view.y, fit(&one_line(error, 160), view.width as usize - 2), plain.fg(pal.dim));
        }
        None => {
            buf.set_string(view.x + 1, view.y, "Opening…", plain.fg(pal.dim));
        }
    }
}

fn draw_file_picture(buf: &mut Buffer, r: Rect, picture: &mut crate::explorer::Picture, top: &mut usize) {
    if r.height == 0 {
        return;
    }
    let lines = picture.lines(r.width);
    *top = (*top).min(lines.len().saturating_sub(r.height as usize));
    for (n, line) in lines.iter().skip(*top).take(r.height as usize).enumerate() {
        buf.set_line(r.x, r.y + n as u16, line, r.width);
    }
}

fn draw_zoomed_picture(
    buf: &mut Buffer,
    r: Rect,
    picture: &mut crate::explorer::Picture,
    zoom: f32,
    pan_x: &mut usize,
    scroll_y: &mut usize,
    shown_pan_x: &mut f32,
    shown_scroll: &mut f32,
    max_pan: &mut (usize, usize),
) {
    if r.height == 0 || r.width == 0 {
        *max_pan = (0, 0);
        return;
    }
    let vw = r.width as usize;
    let vh = r.height as usize;
    let (_, cols, rows) = picture.zoomed_lines(r.width, r.height, zoom, 0, 0);
    let mx = cols.saturating_sub(vw);
    let my = rows.saturating_sub(vh);
    *max_pan = (mx, my);
    *pan_x = (*pan_x).min(mx);
    *scroll_y = (*scroll_y).min(my);
    *shown_pan_x = (*shown_pan_x).clamp(0.0, mx as f32);
    *shown_scroll = (*shown_scroll).clamp(0.0, my as f32);
    let x0 = (*shown_pan_x).round() as usize;
    let y0 = (*shown_scroll).round() as usize;
    let (lines, _, _) = picture.zoomed_lines(r.width, r.height, zoom, x0, y0);
    let top_y = r.y + r.height.saturating_sub(lines.len() as u16) / 2;
    for (n, line) in lines.iter().take(r.height as usize).enumerate() {
        buf.set_line(r.x, top_y + n as u16, line, r.width);
    }
}

fn draw_pdf_bar(
    buf: &mut Buffer,
    view: Rect,
    header: Style,
    index: usize,
    pages: usize,
    pdf_zoom: f32,
    hits: &mut Vec<(Rect, Hit)>,
    pal: &Pal,
) {
    let zoom_pct = (pdf_zoom * 100.0).round() as u16;
    let pct_label = format!(" {zoom_pct}% ");
    let pct_w = pct_label.width() as u16;
    buf.set_style(Rect::new(view.x, view.y, view.width, 1), header);
    let mut right_edge = view.right().saturating_sub(3);
    if view.width >= 6 {
        for (enabled, x, arrow, delta) in [
            (index > 0, view.x, " ‹ ", -1),
            (index + 1 < pages, view.right().saturating_sub(3), " › ", 1),
        ] {
            buf.set_string(x, view.y, arrow, header.fg(if enabled { pal.beacon } else { pal.dim }));
            if enabled {
                hits.push((Rect::new(x, view.y, 3, 1), Hit::FilePdfPage(delta)));
            }
        }
    }
    let zoom_w = 3 + pct_w + 3;
    if view.width >= 16 + zoom_w {
        let zx = right_edge.saturating_sub(zoom_w);
        let out_st = header.fg(if pdf_zoom > 0.26 { pal.ink } else { pal.dim });
        let pct_st = header.fg(if (pdf_zoom - 1.0).abs() >= 0.01 { pal.beacon } else { pal.ink });
        let in_st = header.fg(if pdf_zoom < 3.99 { pal.ink } else { pal.dim });
        buf.set_string(zx, view.y, " − ", out_st);
        hits.push((Rect::new(zx, view.y, 3, 1), Hit::FilePdfZoom(-1)));
        buf.set_string(zx + 3, view.y, &pct_label, pct_st);
        hits.push((Rect::new(zx + 3, view.y, pct_w, 1), Hit::FilePdfZoom(0)));
        buf.set_string(zx + 3 + pct_w, view.y, " + ", in_st);
        hits.push((Rect::new(zx + 3 + pct_w, view.y, 3, 1), Hit::FilePdfZoom(1)));
        right_edge = zx;
    }
    let label_x = view.x + if view.width >= 6 { 4 } else { 1 };
    let label_w = right_edge.saturating_sub(label_x + 1) as usize;
    let label = format!("Page {}/{}", index + 1, pages);
    buf.set_string(label_x, view.y, fit(&label, label_w), header);
}

fn draw_pdf_book(
    buf: &mut Buffer,
    r: Rect,
    book: &mut crate::explorer::PdfBook,
    zoom: f32,
    pan_x: &mut usize,
    scroll_y: &mut usize,
    shown_pan_x: &mut f32,
    shown_scroll: &mut f32,
    max_pan: &mut (usize, usize),
    pal: &Pal,
) {
    if r.height == 0 || r.width == 0 || book.dims.is_empty() {
        *max_pan = (0, 0);
        return;
    }
    let (layout, total_h, doc_w) = book.layout(r.width, r.height, zoom);
    let vw = r.width as usize;
    let vh = r.height as usize;
    let mx = doc_w.saturating_sub(vw);
    let my = total_h.saturating_sub(vh);
    *max_pan = (mx, my);
    *pan_x = (*pan_x).min(mx);
    *scroll_y = (*scroll_y).min(my);
    *shown_pan_x = (*shown_pan_x).clamp(0.0, mx as f32);
    *shown_scroll = (*shown_scroll).clamp(0.0, my as f32);
    let x0 = (*shown_pan_x).round() as usize;
    let y0 = (*shown_scroll).round() as usize;
    let mid = y0 + vh / 2;
    book.current_page = layout
        .iter()
        .enumerate()
        .find(|&(_, &(ys, _, rh))| mid < ys + rh + 1)
        .map(|(i, _)| i)
        .unwrap_or_else(|| book.pages().saturating_sub(1));
    let base_y = r.y + r.height.saturating_sub(total_h as u16) / 2;
    let view_end = y0 + vh;
    let gap_st = Style::new().bg(pal.ground).fg(pal.haze);
    let box_st = Style::new().bg(pal.wall).fg(pal.dim);
    for (idx, &(ys, cols, rows)) in layout.iter().enumerate() {
        if ys >= view_end {
            break;
        }
        if ys + rows > y0 {
            let vis_start = ys.max(y0);
            let vis_end = (ys + rows).min(view_end);
            let view_off = (vis_start - y0) as u16;
            let local_y0 = vis_start - ys;
            let slice_h = (vis_end - vis_start) as u16;
            if let Some(pic) = &mut book.pictures[idx] {
                let lines = pic.zoomed_slice(cols, rows, x0, local_y0, r.width, slice_h);
                for (n, line) in lines.iter().enumerate() {
                    buf.set_line(r.x, base_y + view_off + n as u16, line, r.width);
                }
            } else {
                let box_w = cols.min(vw) as u16;
                let pad_x = r.width.saturating_sub(box_w) / 2;
                let mid_local = rows / 2;
                let msg = book
                    .errors
                    .get(&idx)
                    .map(|e| format!("Page {}: {}", idx + 1, one_line(e, 60)))
                    .unwrap_or_else(|| format!("Page {}…", idx + 1));
                for dy in 0..slice_h {
                    let y = base_y + view_off + dy;
                    buf.set_style(Rect::new(r.x + pad_x, y, box_w, 1), box_st);
                    if local_y0 + dy as usize == mid_local && box_w > 4 {
                        let shown = fit(&msg, box_w.saturating_sub(2) as usize);
                        let tx = r.x + pad_x + box_w.saturating_sub(shown.width() as u16) / 2;
                        buf.set_string(tx, y, shown, box_st);
                    }
                }
            }
        }
        let gap_y = ys + rows;
        if idx + 1 < book.pages() && gap_y >= y0 && gap_y < view_end {
            let y = base_y + (gap_y - y0) as u16;
            let sep = format!("── page {} ──", idx + 2);
            let shown = fit(&sep, r.width as usize);
            let sx = r.x + r.width.saturating_sub(shown.width() as u16) / 2;
            buf.set_string(sx, y, shown, gap_st);
        }
    }
}

fn format_media_time(secs: f64) -> String {
    let total = secs.round().max(0.0) as u64;
    let mins = total / 60;
    let rem = total % 60;
    if mins >= 60 {
        format!("{}:{:02}:{:02}", mins / 60, mins % 60, rem)
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

fn draw_video_surface(
    buf: &mut Buffer,
    canvas: Rect,
    bar: Option<Rect>,
    play: &mut crate::video::Play,
    surface_bg: Color,
    bar_bg: Color,
    toggle_hit: Hit,
    loop_hit: Hit,
    seek_hit: impl Fn(u16, u16, f64) -> Hit,
    hits: &mut Vec<(Rect, Hit)>,
    pal: &Pal,
) {
    let plain = Style::new().bg(surface_bg).fg(pal.ink);
    let header = Style::new().bg(bar_bg).fg(pal.ink);
    buf.set_style(canvas, plain);
    if let Some(err) = play.err.clone() {
        if canvas.height > 0 && canvas.width > 2 {
            buf.set_string(canvas.x + 1, canvas.y, fit(&one_line(&err, 160), canvas.width as usize - 2), plain.fg(pal.ember));
        }
    } else if let Some(lines) = play.frame_lines_fit(canvas.width, canvas.height) {
        let top_y = canvas.y + canvas.height.saturating_sub(lines.len() as u16) / 2;
        for (i, line) in lines.iter().enumerate() {
            if i >= canvas.height as usize {
                break;
            }
            buf.set_line(canvas.x, top_y + i as u16, line, canvas.width);
        }
        hits.push((canvas, toggle_hit.clone()));
    } else if canvas.height > 0 && canvas.width > 2 {
        buf.set_string(canvas.x + 1, canvas.y, fit("Opening video…", canvas.width as usize - 2), plain.fg(pal.dim));
    }

    let Some(bar) = bar else { return };
    if bar.width < 10 {
        return;
    }
    buf.set_style(bar, header);
    let mut cursor_x = bar.x;
    let toggle_label = if play.ended {
        " ↻ Replay "
    } else if play.paused {
        " ▶ Play "
    } else {
        " ⏸ Pause "
    };
    let toggle_w = (toggle_label.width() as u16).min(bar.width);
    let toggle_r = Rect::new(cursor_x, bar.y, toggle_w, 1);
    buf.set_string(toggle_r.x, toggle_r.y, fit(toggle_label, toggle_w as usize), header.fg(pal.beacon).add_modifier(Modifier::BOLD));
    hits.push((toggle_r, toggle_hit));
    cursor_x = toggle_r.right();

    let loop_label = if play.looping { " ↻ loop " } else { " loop " };
    let loop_w = loop_label.width() as u16;
    if cursor_x + loop_w + 10 < bar.right() {
        let loop_r = Rect::new(cursor_x, bar.y, loop_w, 1);
        let loop_st = if play.looping { header.fg(pal.beacon).add_modifier(Modifier::BOLD) } else { header.fg(pal.dim) };
        buf.set_string(loop_r.x, loop_r.y, loop_label, loop_st);
        hits.push((loop_r, loop_hit));
        cursor_x = loop_r.right();
    }

    let elapsed = format_media_time(play.elapsed_secs());
    let time_str = match play.duration {
        Some(d) => format!(" {elapsed} / {} ", format_media_time(d)),
        None => format!(" {elapsed} "),
    };
    let time_w = time_str.width() as u16;
    let meta_str = match play.dims {
        Some((w, h)) => format!(" {w}×{h} · {:.0}fps ", play.fps),
        None => String::new(),
    };
    let meta_w = meta_str.width() as u16;
    let mut right_x = bar.right();
    if cursor_x + time_w < right_x {
        right_x -= time_w;
        buf.set_string(right_x, bar.y, &time_str, header);
    }
    if !meta_str.is_empty() && cursor_x + meta_w + 8 < right_x {
        right_x -= meta_w;
        buf.set_string(right_x, bar.y, &meta_str, header.fg(pal.dim));
    }

    if let Some(dur) = play.duration.filter(|d| *d > 0.0) {
        let track_start = cursor_x + 1;
        let track_end = right_x.saturating_sub(1);
        if track_end > track_start + 5 {
            let track_w = track_end - track_start;
            let track_r = Rect::new(track_start, bar.y, track_w, 1);
            let frac = (play.elapsed_secs() / dur).clamp(0.0, 1.0);
            let knob = ((f64::from(track_w - 1)) * frac).round() as u16;
            if knob > 0 {
                buf.set_string(track_start, bar.y, "━".repeat(knob as usize), header.fg(pal.beacon));
            }
            buf.set_string(track_start + knob, bar.y, "●", header.fg(pal.ink));
            let rest = track_w.saturating_sub(knob + 1);
            if rest > 0 {
                buf.set_string(track_start + knob + 1, bar.y, "─".repeat(rest as usize), header.fg(pal.haze));
            }
            hits.push((track_r, seek_hit(track_start, track_w, dur)));
        }
    }
}

fn draw_file_video(buf: &mut Buffer, view: Rect, play: &mut crate::video::Play, hits: &mut Vec<(Rect, Hit)>, pal: &Pal) {
    play.poll();
    let (canvas, bar) = if view.height >= 3 {
        (
            Rect::new(view.x, view.y, view.width, view.height - 1),
            Some(Rect::new(view.x, view.bottom() - 1, view.width, 1)),
        )
    } else {
        (view, None)
    };
    draw_video_surface(
        buf,
        canvas,
        bar,
        play,
        pal.ground,
        pal.wall,
        Hit::FileVideoToggle,
        Hit::FileVideoLoop,
        |x, w, duration| Hit::FileVideoSeek { x, w, duration },
        hits,
        pal,
    );
}

fn looks_like_file_span(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty()
        && !t.contains(char::is_whitespace)
        && (t.contains('/') || t.contains('.'))
        && !t.starts_with("http://")
        && !t.starts_with("https://")
}

fn csv_preview_layout(contents: &str, delim: char, width: u16, pal: &Pal) -> crate::explorer::PreviewLayout {
    use crate::explorer::{PreviewLayout, PreviewRow};

    let sheet = crate::csv::Sheet::parse(contents, delim);
    if sheet.rows.is_empty() {
        return PreviewLayout { width, gutter: 0, rows: Vec::new() };
    }
    let natural = crate::csv::col_widths(&sheet.rows);
    let cols = natural.len();
    let num_w = sheet.rows.len().to_string().len().max(2) + 2;
    let sep_w = cols.saturating_sub(1) * 3;
    let budget = (width as usize).saturating_sub(num_w + sep_w + 1).max(cols * 3);
    let widths = crate::csv::fit_widths(&natural, budget);
    let base = Style::new().bg(pal.ground).fg(pal.ink);
    let alt = Style::new().bg(mix(pal.ground, pal.wall, 0.45)).fg(pal.ink);
    let head = Style::new().bg(pal.wall).fg(pal.ink).add_modifier(Modifier::BOLD);
    let rule_fg = base.fg(pal.haze);
    let mut rows = Vec::with_capacity(sheet.rows.len() * 2);
    for (r_idx, row) in sheet.rows.iter().enumerate() {
        let st = if r_idx == 0 { head } else if r_idx % 2 == 0 { alt } else { base };
        let wrapped: Vec<Vec<String>> = widths
            .iter()
            .enumerate()
            .map(|(c_idx, &w)| crate::csv::wrap_cell(row.get(c_idx).map_or("", String::as_str), w))
            .collect();
        let row_h = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for sub_y in 0..row_h {
            let label = if sub_y > 0 {
                " ".repeat(num_w)
            } else if r_idx == 0 {
                format!(" {:>w$} ", "#", w = num_w - 2)
            } else {
                format!(" {:>w$} ", r_idx, w = num_w - 2)
            };
            let mut spans = vec![Span::styled(label, st.fg(pal.dim))];
            for (c_idx, &w) in widths.iter().enumerate() {
                if c_idx > 0 {
                    spans.push(Span::styled(" │ ", st.fg(pal.haze)));
                }
                let cell_line = wrapped[c_idx].get(sub_y).map_or("", String::as_str);
                spans.push(Span::styled(crate::csv::pad_line(cell_line, w), st));
            }
            rows.push(PreviewRow { origin: (r_idx, sub_y), line: Line::from(spans) });
        }
        if r_idx == 0 {
            let mut div = vec![Span::styled("─".repeat(num_w), rule_fg)];
            for (c_idx, &w) in widths.iter().enumerate() {
                if c_idx > 0 {
                    div.push(Span::styled("─┼─", rule_fg));
                }
                div.push(Span::styled("─".repeat(w), rule_fg));
            }
            rows.push(PreviewRow { origin: (0, row_h), line: Line::from(div) });
        }
    }
    PreviewLayout { width, gutter: num_w as u16, rows }
}

fn draw_side_file(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::explorer::Preview;

    if r.height < 3 || r.width < 14 {
        return;
    }
    let header = Style::new().bg(pal.wall).fg(pal.ink);
    let plain = Style::new().bg(pal.ground).fg(pal.ink);
    buf.set_style(r, plain);
    buf.set_style(Rect::new(r.x, r.y, r.width, 1), header);
    let Some(sf) = app.side_file.as_mut() else {
        buf.set_string(r.x + 2, r.y + 1, "No file open", plain.fg(pal.dim));
        return;
    };

    let truncated = matches!(&sf.preview, Some(Ok(Preview::Text(t))) if t.truncated);
    let is_text = matches!(&sf.preview, Some(Ok(Preview::Text(_))));
    let is_csv = sf.csv.is_some();
    let is_editing = sf.is_editing();
    let confirm_del = sf.csv.as_ref().and_then(|c| c.confirm_del).is_some();

    let mut actions = Vec::new();
    if is_editing {
        actions.push(("Save", "Save", Hit::FileSideSave));
        actions.push(("Cancel", "Cancel", Hit::FileSideCancelEdit));
    }
    if is_text || sf.preview_is_pdf() {
        actions.push(("Copy contents", "Copy", Hit::FileCopyContents(sf.path.clone())));
    }
    if !is_editing && is_text && !truncated {
        actions.push(("Edit", "Edit", Hit::FileSideEdit));
    }
    let toggle = if sf.full { ("Beside chat", "Split") } else { ("Full screen", "Full") };
    actions.push((toggle.0, toggle.1, Hit::FileSideToggleFull));
    if is_csv && !is_editing {
        if !sf.raw_mode && !truncated {
            actions.push(("Add row", "+ Row", Hit::FileSideAddRow));
            actions.push((if confirm_del { "Confirm delete" } else { "Delete row" },
                if confirm_del { "Confirm" } else { "− Row" }, Hit::FileSideDelRow));
        }
        if !sf.raw_mode {
            actions.push((if sf.csv_wrap { "Clip cells" } else { "Wrap cells" },
                if sf.csv_wrap { "Clip" } else { "Wrap" }, Hit::FileSideToggleWrap));
        }
        actions.push((if sf.raw_mode { "Table view" } else { "Raw text" },
            if sf.raw_mode { "Table" } else { "Raw" }, Hit::FileSideToggleRaw));
    }
    actions.push(("Open externally", "External", Hit::FileSideExternal));
    let status = if sf.dirty { "Unsaved".into() } else if is_editing { "Editing".into() }
        else if truncated { "Read-only preview".into() }
        else if let Some(csv) = sf.csv.as_ref().filter(|_| !sf.raw_mode) {
            format!("Table · {}×{}", csv.sheet.rows.len().saturating_sub(1), csv.sheet.col_count())
        } else { String::new() };
    let view = file_header(buf, r, &sf.path, &sf.rel, &status, false, actions, &mut app.hits, pal);
    sf.area = Some(view);
    app.hits.push((view, Hit::FileSideFocus));

    if let Some(edit) = &mut sf.edit {
        draw_side_text_edit(buf, view, edit, sf.dirty, &sf.path, &mut sf.caret, &mut app.hits, pal);
        return;
    }

    if !sf.raw_mode && sf.csv.is_some() {
        draw_side_csv(buf, view, sf, &mut app.sel_regions, &mut app.hits, pal);
        return;
    }

    match &mut sf.preview {
        Some(Ok(Preview::Text(text))) => {
            app.sel_regions.push(view);
            if sf.layout.as_ref().is_none_or(|l| l.width != view.width) {
                let anchor = sf.layout.as_ref().and_then(|l| l.rows.get(sf.scroll)).map(|row| row.origin);
                let path_name = sf.path.to_string_lossy();
                let layout = file_preview_layout(&text.contents, crate::hl::lang_of(&path_name), view.width, pal);
                if let Some(anchor) = anchor {
                    sf.scroll = layout.rows.partition_point(|row| row.origin <= anchor).saturating_sub(1);
                }
                sf.layout = Some(layout);
            }
            let layout = sf.layout.as_ref().unwrap();
            let gutter = layout.gutter;
            let rows = &layout.rows;
            let h = view.height as usize;
            sf.scroll = sf.scroll.min(rows.len().saturating_sub(h));
            for (k, row) in rows.iter().skip(sf.scroll).take(h).enumerate() {
                let y = view.y + k as u16;
                if sf.target_line.is_some_and(|t| row.origin.0 + 1 == t) {
                    buf.set_style(Rect::new(view.x, y, view.width, 1), Style::new().bg(pal.wall));
                }
                buf.set_line(view.x, y, &row.line, view.width);
            }
            if rows.is_empty() {
                buf.set_string(view.x + 1, view.y, "Empty file", plain.fg(pal.dim));
            }
            app.sel_regions.push(Rect::new(view.x + gutter, view.y, view.width.saturating_sub(gutter), view.height));
        }
        Some(Ok(Preview::Image(picture))) => {
            draw_file_picture(buf, view, picture, &mut sf.scroll);
        }
        Some(Ok(Preview::Video(play))) => {
            draw_file_video(buf, view, play, &mut app.hits, pal);
        }
        Some(Ok(Preview::PdfDoc(book))) => {
            let page = Rect::new(view.x, view.y + 1, view.width, view.height.saturating_sub(1));
            sf.area = Some(page);
            draw_pdf_book(
                buf,
                page,
                book,
                sf.pdf_zoom,
                &mut sf.pan_x,
                &mut sf.scroll,
                &mut sf.shown_pan_x,
                &mut sf.shown_scroll,
                &mut sf.pdf_max_pan,
                pal,
            );
            draw_pdf_bar(buf, view, header, book.current_page, book.pages(), sf.pdf_zoom, &mut app.hits, pal);
        }
        Some(Ok(Preview::Pdf { index, pages, picture })) => {
            draw_pdf_bar(buf, view, header, *index, *pages, sf.pdf_zoom, &mut app.hits, pal);
            let page = Rect::new(view.x, view.y + 1, view.width, view.height.saturating_sub(1));
            sf.area = Some(page);
            draw_zoomed_picture(
                buf,
                page,
                picture,
                sf.pdf_zoom,
                &mut sf.pan_x,
                &mut sf.scroll,
                &mut sf.shown_pan_x,
                &mut sf.shown_scroll,
                &mut sf.pdf_max_pan,
            );
        }
        Some(Ok(Preview::PdfNeedsEngine { installing })) => {
            let label = if *installing { " Installing PDFium… " } else { " Install PDFium (~4 MB) " };
            let btn_st = if *installing {
                plain.fg(pal.dim)
            } else {
                Style::new().bg(pal.wall).fg(pal.beacon).add_modifier(Modifier::BOLD)
            };
            let max_w = view.width.saturating_sub(2) as usize;
            let shown = fit(label, max_w);
            buf.set_string(view.x + 1, view.y, &shown, btn_st);
            if !*installing && max_w > 0 {
                app.hits.push((Rect::new(view.x + 1, view.y, shown.width() as u16, 1), Hit::FilePdfInstall));
                if view.height > 1 {
                    buf.set_string(view.x + 1, view.y + 1, fit("Click or press Enter · one-time download to view PDFs", max_w), plain.fg(pal.dim));
                }
            }
        }
        Some(Err(error)) => {
            buf.set_string(view.x + 1, view.y, fit(&one_line(error, 160), view.width as usize - 2), plain.fg(pal.ember));
        }
        None => {
            buf.set_string(view.x + 1, view.y, "Opening…", plain.fg(pal.dim));
        }
    }
}

fn draw_side_csv(buf: &mut Buffer, view: Rect, sf: &mut crate::app::SideFile, sel_regions: &mut Vec<Rect>, hits: &mut Vec<(Rect, Hit)>, pal: &Pal) {
    let wrap = sf.csv_wrap;
    let Some(csv) = &mut sf.csv else { return };
    if csv.sheet.rows.is_empty() {
        buf.set_string(view.x + 1, view.y, "Empty CSV", Style::new().bg(pal.ground).fg(pal.dim));
        return;
    }
    let bar_h = if view.height >= 6 { 2 } else { 0 };
    let table_r = Rect::new(view.x, view.y, view.width, view.height.saturating_sub(bar_h));
    sel_regions.push(table_r);
    let total_rows = csv.sheet.rows.len();
    let total_cols = csv.sheet.col_count().max(1);
    csv.sel_row = csv.sel_row.min(total_rows - 1);
    csv.sel_col = csv.sel_col.min(total_cols - 1);

    let natural = crate::csv::col_widths(&csv.sheet.rows);
    let num_w = total_rows.to_string().len().max(2) + 2;
    let avail = (table_r.width as usize).saturating_sub(num_w + 1);
    if csv.sel_col < csv.col_offset {
        csv.col_offset = csv.sel_col;
    }
    let mut end_col = (csv.col_offset + 1).min(total_cols);
    while end_col < total_cols {
        let next = end_col + 1;
        let span = next - csv.col_offset;
        let min_need: usize = natural[csv.col_offset..next].iter().map(|&w| w.min(10).max(4)).sum::<usize>()
            + span.saturating_sub(1) * 3;
        if min_need > avail {
            break;
        }
        end_col = next;
    }
    while csv.sel_col >= end_col && csv.col_offset < csv.sel_col {
        csv.col_offset += 1;
        end_col = (csv.col_offset + 1).min(total_cols);
        while end_col <= csv.sel_col && end_col < total_cols {
            end_col += 1;
        }
    }
    let vis_slice = &natural[csv.col_offset..end_col];
    let sep_w = vis_slice.len().saturating_sub(1) * 3;
    let col_budget = avail.saturating_sub(sep_w).max(vis_slice.len() * 3);
    let widths = crate::csv::fit_widths(vis_slice, col_budget);
    csv.col_widths = widths.clone();

    let plain = Style::new().bg(pal.ground).fg(pal.ink);
    let alt_st = Style::new().bg(mix(pal.ground, pal.wall, 0.45)).fg(pal.ink);
    let head_st = Style::new().bg(pal.wall).fg(pal.ink).add_modifier(Modifier::BOLD);
    let sel_row_bg = Style::new().bg(pal.wall).fg(pal.ink);
    let sel_cell_bg = mix(pal.wall, pal.beacon, 0.30);
    let sel_cell_st = Style::new().bg(sel_cell_bg).fg(pal.ink).add_modifier(Modifier::BOLD);
    let rule_fg = plain.fg(pal.haze);

    let row_cells = |r_idx: usize| -> (Vec<Vec<String>>, usize) {
        let cells: Vec<Vec<String>> = widths
            .iter()
            .enumerate()
            .map(|(k, &w)| {
                let val = csv.sheet.rows[r_idx].get(csv.col_offset + k).map_or("", String::as_str);
                if wrap {
                    crate::csv::wrap_cell(val, w)
                } else {
                    vec![crate::csv::format_cell(val, w)]
                }
            })
            .collect();
        let h = cells.iter().map(Vec::len).max().unwrap_or(1);
        (cells, h)
    };

    let (head_cells, head_lines) = row_cells(0);
    let header_h = if table_r.height as usize >= head_lines + 2 { head_lines + 1 } else { 0 };
    if header_h > 0 {
        for sub_y in 0..head_lines {
            let hy = table_r.y + sub_y as u16;
            buf.set_style(Rect::new(table_r.x, hy, table_r.width, 1), head_st);
            if sub_y == 0 {
                buf.set_string(table_r.x, hy, format!(" {:>w$} ", "#", w = num_w - 2), head_st.fg(pal.dim));
            }
            let mut cx = table_r.x + num_w as u16;
            for (k, &w) in widths.iter().enumerate() {
                let c_idx = csv.col_offset + k;
                if k > 0 && cx + 3 <= table_r.right() {
                    buf.set_string(cx, hy, " │ ", head_st.fg(pal.haze));
                    cx += 3;
                }
                let cw = (w as u16).min(table_r.right().saturating_sub(cx));
                if cw == 0 {
                    break;
                }
                let text = head_cells[k].get(sub_y).map_or("", String::as_str);
                let st = if csv.sel_row == 0 && csv.sel_col == c_idx { sel_cell_st } else { head_st };
                buf.set_string(cx, hy, crate::csv::pad_line(text, cw as usize), st);
                hits.push((Rect::new(cx, hy, cw, 1), Hit::FileSideCsvCell { row: 0, col: c_idx }));
                cx += cw;
            }
        }
        let dy = table_r.y + head_lines as u16;
        buf.set_string(table_r.x, dy, "─".repeat(num_w), rule_fg);
        let mut dx = table_r.x + num_w as u16;
        for (k, &w) in widths.iter().enumerate() {
            if k > 0 && dx + 3 <= table_r.right() {
                buf.set_string(dx, dy, "─┼─", rule_fg);
                dx += 3;
            }
            let cw = (w as u16).min(table_r.right().saturating_sub(dx));
            if cw == 0 {
                break;
            }
            buf.set_string(dx, dy, "─".repeat(cw as usize), rule_fg);
            dx += cw;
        }
    }

    let data_h = (table_r.height as usize).saturating_sub(header_h);
    let max_scroll = total_rows.saturating_sub(2);
    sf.scroll = sf.scroll.min(max_scroll);
    if csv.sel_row >= 1 && data_h > 0 {
        if csv.sel_row < 1 + sf.scroll {
            sf.scroll = csv.sel_row - 1;
        } else {
            while 1 + sf.scroll < csv.sel_row {
                let used: usize = (1 + sf.scroll..=csv.sel_row).map(|r| row_cells(r).1).sum();
                if used <= data_h {
                    break;
                }
                sf.scroll += 1;
            }
        }
    }

    let mut dy = 0usize;
    let mut r_idx = 1 + sf.scroll;
    while r_idx < total_rows && dy < data_h {
        let (cells, r_h) = row_cells(r_idx);
        let is_row = csv.sel_row == r_idx;
        let row_st = if is_row {
            sel_row_bg
        } else if r_idx % 2 == 0 {
            alt_st
        } else {
            plain
        };
        for sub_y in 0..r_h {
            if dy >= data_h {
                break;
            }
            let y = table_r.y + header_h as u16 + dy as u16;
            buf.set_style(Rect::new(table_r.x, y, table_r.width, 1), row_st);
            if sub_y == 0 {
                buf.set_string(table_r.x, y, format!(" {:>w$} ", r_idx, w = num_w - 2), row_st.fg(pal.dim));
            }
            let mut cx = table_r.x + num_w as u16;
            for (k, &w) in widths.iter().enumerate() {
                let c_idx = csv.col_offset + k;
                if k > 0 && cx + 3 <= table_r.right() {
                    buf.set_string(cx, y, " │ ", row_st.fg(pal.haze));
                    cx += 3;
                }
                let cw = (w as u16).min(table_r.right().saturating_sub(cx));
                if cw == 0 {
                    break;
                }
                let text = cells[k].get(sub_y).map_or("", String::as_str);
                let st = if is_row && csv.sel_col == c_idx { sel_cell_st } else { row_st };
                buf.set_string(cx, y, crate::csv::pad_line(text, cw as usize), st);
                hits.push((Rect::new(cx, y, cw, 1), Hit::FileSideCsvCell { row: r_idx, col: c_idx }));
                cx += cw;
            }
            dy += 1;
        }
        r_idx += 1;
    }

    if bar_h == 2 {
        let by = view.bottom() - 2;
        buf.set_style(Rect::new(view.x, by, view.width, 2), Style::new().bg(pal.wall));
        let col_name = csv.sheet.rows[0].get(csv.sel_col).map_or("col", String::as_str);
        if let Some(ed) = &csv.editing {
            let tag = format!(" edit [{}] › ", fit(col_name, 16));
            let tag_w = tag.width() as u16;
            buf.set_string(view.x, by, &tag, Style::new().bg(pal.wall).fg(pal.beacon).add_modifier(Modifier::BOLD));
            let text_x = view.x + tag_w;
            let avail = view.width.saturating_sub(tag_w + 1) as usize;
            let caret = unicode_width::UnicodeWidthStr::width(&ed.text[..floor_at(&ed.text, ed.cursor)]);
            let start = caret.saturating_sub(avail.saturating_sub(1));
            let shown = crate::app::slice_cols(&ed.text, start, start + avail);
            buf.set_string(text_x, by, &shown, Style::new().bg(pal.wall).fg(pal.ink));
            sf.caret = Some((text_x + (caret - start) as u16, by));
            buf.set_string(view.x + 1, by + 1, fit("↵ save cell · tab next cell · esc cancel", view.width.saturating_sub(2) as usize), Style::new().bg(pal.wall).fg(pal.dim));
        } else {
            let val = csv.sheet.rows[csv.sel_row].get(csv.sel_col).map_or("", String::as_str);
            let row_tag = if csv.sel_row == 0 { "H".to_string() } else { format!("R{}", csv.sel_row) };
            let prefix = format!(" {row_tag} · {}: ", fit(col_name, 18));
            let pw = prefix.width();
            buf.set_string(view.x, by, &prefix, Style::new().bg(pal.wall).fg(pal.beacon));
            let shown = if val.is_empty() { "(empty)".to_string() } else { crate::csv::display_cell(val) };
            let vst = Style::new().bg(pal.wall).fg(if val.is_empty() { pal.dim } else { pal.ink });
            buf.set_string(view.x + pw as u16, by, fit(&shown, (view.width as usize).saturating_sub(pw + 1)), vst);
            let hint = if csv.confirm_del.is_some() {
                "click − Row again to delete · esc cancel"
            } else {
                "Enter to edit cell · arrow keys to move"
            };
            buf.set_string(view.x + 1, by + 1, fit(hint, view.width.saturating_sub(2) as usize), Style::new().bg(pal.wall).fg(pal.dim));
        }
    }
}

fn draw_side_text_edit(
    buf: &mut Buffer,
    view: Rect,
    edit: &mut crate::app::TextEdit,
    dirty: bool,
    path: &std::path::Path,
    caret_out: &mut Option<(u16, u16)>,
    hits: &mut Vec<(Rect, Hit)>,
    pal: &Pal,
) {
    if view.height < 2 {
        return;
    }
    let body = Rect::new(view.x, view.y, view.width, view.height - 1);
    let foot = Rect::new(view.x, view.bottom() - 1, view.width, 1);
    let total = edit.lines.len().max(1);
    edit.row = edit.row.min(total - 1);
    let numbers = total.to_string().len().max(2);
    let gutter = numbers + 2;
    let text_x = body.x + gutter as u16;
    let text_w = body.width.saturating_sub(gutter as u16 + 1).max(4) as usize;
    let h = body.height as usize;

    let mut vrows: Vec<(usize, std::ops::Range<usize>, bool)> = Vec::new();
    let mut cur_vrow = 0usize;
    let cur_col_byte = floor_at(&edit.lines[edit.row], edit.col);
    for (ln, line_str) in edit.lines.iter().enumerate() {
        let segs = preview_wrap(line_str, text_w);
        let seg_count = segs.len();
        for (si, range) in segs.into_iter().enumerate() {
            let is_last = si + 1 == seg_count;
            if ln == edit.row && cur_col_byte >= range.start && (cur_col_byte < range.end || is_last) {
                cur_vrow = vrows.len();
            }
            vrows.push((ln, range, si == 0));
        }
    }
    if cur_vrow < edit.scroll {
        edit.scroll = cur_vrow;
    } else if cur_vrow >= edit.scroll + h {
        edit.scroll = cur_vrow + 1 - h;
    }
    edit.scroll = edit.scroll.min(vrows.len().saturating_sub(h));

    let cur_line = &edit.lines[edit.row];
    let cur_col_px = unicode_width::UnicodeWidthStr::width(&cur_line[..cur_col_byte]);
    let path_name = path.to_string_lossy();
    let lang = crate::hl::lang_of(&path_name);
    let plain = Style::new().bg(pal.ground).fg(pal.ink);
    let cur_bg = Style::new().bg(pal.wall).fg(pal.ink);

    for (k, &(ln, ref range, first_seg)) in vrows.iter().skip(edit.scroll).take(h).enumerate() {
        let y = body.y + k as u16;
        let is_cur_line = ln == edit.row;
        let base = if is_cur_line { cur_bg } else { plain };
        buf.set_style(Rect::new(body.x, y, body.width, 1), base);
        let label = if first_seg { format!(" {:>numbers$} ", ln + 1) } else { " ".repeat(gutter) };
        buf.set_string(body.x, y, label, base.fg(if is_cur_line { pal.beacon } else { pal.dim }));
        let slice = &edit.lines[ln][range.clone()];
        let spans = crate::hl::line(slice, lang, &pal.syn, base);
        buf.set_line(text_x, y, &Line::from(spans), text_w as u16);
        hits.push((Rect::new(body.x, y, body.width, 1), Hit::FileSideTextClick { row: ln, offset: range.start, col: text_x }));
        if is_cur_line && cur_col_byte >= range.start && (cur_col_byte < range.end || range.end == edit.lines[ln].len()) && caret_out.is_none() {
            let rel_px = unicode_width::UnicodeWidthStr::width(&edit.lines[ln][range.start..cur_col_byte]);
            *caret_out = Some(((text_x + rel_px as u16).min(body.right().saturating_sub(1)), y));
        }
    }

    let foot_st = Style::new().bg(pal.wall).fg(pal.dim);
    buf.set_style(foot, foot_st);
    let mark = if dirty { " • unsaved" } else { "" };
    let msg = format!(" line {}/{} · col {}{} · ctrl-s save · esc done", edit.row + 1, total, cur_col_px + 1, mark);
    buf.set_string(foot.x, foot.y, fit(&msg, foot.width as usize), foot_st);
}

fn draw_docs(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    if r.height < 3 || r.width < 12 {
        return;
    }
    let hs = Style::new().bg(pal.wall).fg(pal.dim);
    let ground = Style::new().bg(pal.ground);
    for y in r.y..r.bottom() {
        buf.set_string(r.x, y, " ".repeat(r.width as usize), ground);
    }
    buf.set_string(r.x, r.y, " ".repeat(r.width as usize), hs);
    let body = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    let w = body.width as usize;
    let dim = Style::new().fg(pal.dim).bg(pal.ground);
    if let Some(o) = app.docs.open.as_mut() {
        // Header: back, the title, where you are.
        buf.set_string(r.x + 1, r.y, "←", hs.fg(pal.beacon));
        app.hits.push((Rect::new(r.x, r.y, 3, 1), Hit::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))));
        let width = body.width.saturating_sub(4).max(8);
        if o.cache.as_ref().is_none_or(|c| c.0 != width || c.1 != o.pages.len()) {
            let mut lines: Vec<Line<'static>> = Vec::new();
            let mut starts = Vec::new();
            let paged = o.total.is_some_and(|n| n > 1);
            if !paged {
                lines.push(Line::default());
            }
            for (n, page) in o.pages.iter().enumerate() {
                starts.push(lines.len());
                if paged {
                    let label = format!(" {} ", n + 1);
                    let side = (width as usize).saturating_sub(label.width()) / 2;
                    lines.push(Line::styled(format!("{}{label}{}", "╌".repeat(side), "╌".repeat(side)), Style::new().fg(pal.haze)));
                    lines.push(Line::default());
                }
                doc_page_lines(page, &o.figs, width as usize, pal, &mut lines);
                lines.push(Line::default());
            }
            o.cache = Some((width, o.pages.len(), lines, starts));
        }
        let Some((_, _, lines, starts)) = o.cache.as_ref() else { return };
        let view = body.height as usize;
        if let Some(p) = o.at_page {
            let last = o.total.unwrap_or(usize::MAX).saturating_sub(1);
            let p = p.min(last);
            if let Some(&s) = starts.get(p) {
                o.scroll = s;
                o.at_page = None;
            } else if o.err.is_some() || o.total.is_some_and(|t| o.pages.len() >= t) {
                o.at_page = None;
            }
        }
        let max = lines.len().saturating_sub(view.saturating_sub(2));
        o.scroll = o.scroll.min(max);
        let page_now = starts.iter().rposition(|&s| s <= o.scroll).unwrap_or(0) + 1;
        let mut right = match o.total {
            Some(t) if t > 1 => format!("p {page_now}/{t}"),
            _ => String::new(),
        };
        if o.err.is_none() && !o.needs_engine && o.total.is_none_or(|t| o.pages.len() < t) {
            right = if o.total.is_some() { format!("{right} · reading {}/{}", o.pages.len(), o.total.unwrap_or(0)) } else { "opening…".to_string() };
        }
        let title = if o.title.is_empty() { o.rel.clone() } else { o.title.clone() };
        let rw = right.width() + 2;
        // The title opens the file in its own app (Preview, Word, a browser…).
        let shown = format!("{} ↗", fit(&title, w.saturating_sub(rw + 7)));
        buf.set_string(r.x + 3, r.y, &shown, hs.fg(pal.ink).add_modifier(Modifier::BOLD));
        app.hits.push((Rect::new(r.x + 3, r.y, shown.width() as u16, 1), Hit::DocExternal));
        if rw < w {
            buf.set_string(r.right() - rw as u16, r.y, &right, hs);
        }
        if o.needs_engine {
            let lines: Vec<(String, Style)> = vec![
                ("Reading PDFs needs PDFium".to_string(), Style::new().fg(pal.ink).bg(pal.ground).add_modifier(Modifier::BOLD)),
                (String::new(), dim),
                ("Google's PDF engine, the one inside Chrome.".to_string(), dim),
                ("kiln fetches one pinned build (about 4 MB) from".to_string(), dim),
                ("github.com/bblanchon/pdfium-binaries, checks its".to_string(), dim),
                ("SHA-256 and keeps it in kiln's data folder.".to_string(), dim),
                (String::new(), dim),
                (if o.installing { "downloading…".to_string() } else { "enter  download it now      esc  not now".to_string() }, Style::new().fg(pal.beacon).bg(pal.ground)),
            ];
            for (k, (l, st)) in lines.iter().enumerate() {
                if (k as u16) + 1 < body.height {
                    buf.set_string(body.x + 3, body.y + 1 + k as u16, fit(l, w.saturating_sub(4)), *st);
                }
            }
            if let Some(e) = &o.err {
                buf.set_string(body.x + 3, body.y + 10, fit(e, w.saturating_sub(4)), Style::new().fg(pal.ember).bg(pal.ground));
            }
            if !o.installing {
                app.hits.push((Rect::new(body.x + 3, body.y + 8, 22, 1), Hit::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))));
            }
            return;
        }
        if let Some(e) = &o.err {
            buf.set_string(body.x + 2, body.y + 1, fit(e, w.saturating_sub(4)), Style::new().fg(pal.ember).bg(pal.ground));
            return;
        }
        for (n, line) in lines.iter().skip(o.scroll).take(view).enumerate() {
            buf.set_line(body.x + 2, body.y + n as u16, line, width);
        }
        app.sel_regions.push(Rect::new(body.x + 2, body.y, width, body.height));
        // A thin scroll thumb on the right edge; the track is draggable.
        if lines.len() > view && view > 2 {
            let h = ((view * view) / lines.len()).max(1);
            let top = (o.scroll * (view - h)) / max.max(1);
            for y in 0..h {
                buf.set_string(body.right() - 1, body.y + (top + y) as u16, "▐", Style::new().fg(pal.haze).bg(pal.ground));
            }
            app.hits.push((Rect::new(body.right() - 2, body.y, 2, body.height), Hit::DocBar { y: body.y, h: body.height, max }));
        }
        return;
    }
    let root = crate::usage::short(&app.docs.root.to_string_lossy());
    buf.set_string(r.x + 2, r.y, "docs", hs.fg(pal.ink).add_modifier(Modifier::BOLD));
    let Some(list) = app.docs.entries.as_ref() else {
        buf.set_string(body.x + 3, body.y + 1, "looking for documents…", dim);
        return;
    };
    buf.set_string(r.x + 8, r.y, fit(&format!("{} in {root}", list.len()), w.saturating_sub(10)), hs);
    if list.is_empty() {
        let lines = [
            "no documents in this project yet.".to_string(),
            String::new(),
            "PDFs and papers, epub, docx, pptx, xlsx, html, markdown and".to_string(),
            "text files show up here. Agents read them too: ask".to_string(),
            "“what does the paper in docs/ say about…”".to_string(),
        ];
        for (k, l) in lines.iter().enumerate() {
            if (k as u16) + 1 < body.height {
                buf.set_string(body.x + 3, body.y + 1 + k as u16, fit(l, w.saturating_sub(4)), if k == 0 { Style::new().fg(pal.ink).bg(pal.ground) } else { dim });
            }
        }
        return;
    }
    let View::Docs { sel, scroll } = &mut app.view else { return };
    *sel = (*sel).min(list.len() - 1);
    let view = body.height.saturating_sub(1) as usize;
    if *sel < *scroll {
        *scroll = *sel;
    } else if *sel >= *scroll + view {
        *scroll = *sel + 1 - view;
    }
    *scroll = (*scroll).min(list.len().saturating_sub(view));
    let (sel, scroll) = (*sel, *scroll);
    for (n, e) in list.iter().enumerate().skip(scroll).take(view) {
        let y = body.y + 1 + (n - scroll) as u16;
        let base = Style::new().bg(if n == sel { pal.wall } else { pal.ground });
        buf.set_string(body.x, y, " ".repeat(w), base);
        if n == sel {
            buf.set_string(body.x, y, "▌", base.fg(pal.beacon));
        }
        let paged = matches!(e.kind, crate::doc::Kind::Pdf | crate::doc::Kind::Book | crate::doc::Kind::Office);
        buf.set_string(body.x + 2, y, e.kind.icon(), base.fg(if paged { pal.beacon } else { pal.dim }));
        let size = crate::doc::size_label(e.size);
        let room = w.saturating_sub(size.width() + 8);
        let (dir, file) = match e.rel.rsplit_once('/') {
            Some((d, f)) => (format!("{d}/"), f.to_string()),
            None => (String::new(), e.rel.clone()),
        };
        let file_w = file.width().min(room);
        let dir = if dir.width() + file_w > room { fit_left(&dir, room.saturating_sub(file_w)) } else { dir };
        let x = body.x + 4;
        buf.set_string(x, y, &dir, base.fg(pal.dim));
        buf.set_string(x + dir.width() as u16, y, fit(&file, room.saturating_sub(dir.width())), base.fg(pal.ink));
        if size.width() + 6 < w {
            buf.set_string(body.right() - size.width() as u16 - 2, y, &size, base.fg(pal.haze));
        }
        app.hits.push((Rect::new(body.x, y, body.width, 1), Hit::Doc(n)));
    }
}

/// A page of a document: its Markdown, with each line that is only a picture (a
/// PDF figure marker or `![alt](src)`) drawn as the picture itself when kiln has it.
fn doc_page_lines(page: &str, figs: &std::collections::HashMap<String, crate::pic::Pic>, width: usize, pal: &Pal, out: &mut Vec<Line<'static>>) {
    if figs.is_empty() {
        out.extend(md::render(page, width, pal));
        return;
    }
    let mut chunk = String::new();
    let mut fence = false;
    for line in page.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fence = !fence;
        }
        let pic = if fence { None } else { crate::pic::key_of(line).and_then(|k| figs.get(k)) };
        match pic {
            Some(pic) => {
                if !chunk.trim().is_empty() {
                    out.extend(md::render(&chunk, width, pal));
                    out.push(Line::default());
                }
                chunk.clear();
                out.extend(pic.lines(width));
                out.push(Line::default());
            }
            None => {
                chunk.push_str(line);
                chunk.push('\n');
            }
        }
    }
    if !chunk.trim().is_empty() {
        out.extend(md::render(&chunk, width, pal));
    }
}

/// The end of `s` in `w` columns, with an ellipsis in front when cut.
fn fit_left(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_string();
    }
    if w == 0 {
        return String::new();
    }
    let mut out: Vec<char> = Vec::new();
    let mut used = 1;
    for c in s.chars().rev() {
        let cw = c.to_string().width();
        if used + cw > w {
            break;
        }
        used += cw;
        out.push(c);
    }
    out.reverse();
    format!("…{}", out.into_iter().collect::<String>())
}

/// Todos and reminders: a header with the scope, then one clickable row each.
fn draw_todo(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    if r.height < 2 {
        return;
    }
    let project = app.todo_project();
    let rows = app.todo_rows();
    let (all, mut sel, mut scroll) = match &app.view {
        View::Todo { all, sel, scroll } => (*all, *sel, *scroll),
        _ => return,
    };
    sel = sel.min(rows.len().saturating_sub(1));
    let hs = Style::new().bg(pal.wall).fg(pal.dim);
    buf.set_string(r.x, r.y, " ".repeat(r.width as usize), hs);
    buf.set_string(r.x + 2, r.y, "todo", hs.fg(pal.ink).add_modifier(Modifier::BOLD));
    let open = rows.iter().filter(|&&k| !app.todos[k].done).count();
    buf.set_string(r.x + 8, r.y, format!("{open} open"), hs);
    // Scope toggle at the right: click flips it.
    let scope = if all { "all projects".to_string() } else { crate::usage::short(&project) };
    let sw = scope.width() as u16 + 2;
    if r.width > sw + 20 {
        let sx = r.right() - sw - 1;
        buf.set_string(sx, r.y, format!(" {scope} "), hs.fg(pal.beacon));
        app.hits.push((Rect::new(sx, r.y, sw, 1), Hit::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))));
    }
    let box_h: u16 = if r.height >= 6 { 2 } else { 0 };
    let body = Rect::new(r.x, r.y + 1, r.width, r.height - 1 - box_h);
    let dim = Style::new().fg(pal.dim);
    if rows.is_empty() {
        let lines = [
            "nothing to do here.",
            "",
            "type in the box below and press enter; end it with @10m, @3pm",
            "or @tomorrow 9:00 to ring a reminder. Or ask any agent:",
            "“add check the flaky test to my todo” · “remind me at 4 to deploy”",
        ];
        for (k, l) in lines.iter().enumerate() {
            if (k as u16) + 1 < body.height {
                buf.set_string(body.x + 3, body.y + 1 + k as u16, fit(l, body.width as usize - 4), if k == 0 { Style::new().fg(pal.ink) } else { dim });
            }
        }
        if let View::Todo { sel: s, scroll: sc, .. } = &mut app.view {
            *s = sel;
            *sc = scroll;
        }
        paint_todo_box(buf, r, app, pal);
        return;
    }
    let view = body.height.saturating_sub(1) as usize;
    if sel < scroll {
        scroll = sel;
    } else if sel >= scroll + view {
        scroll = sel + 1 - view;
    }
    scroll = scroll.min(rows.len().saturating_sub(view));
    let now = crate::todo::now();
    let off = crate::usage::utc_offset();
    let w = body.width as usize;
    for (n, &k) in rows.iter().enumerate().skip(scroll).take(view) {
        let y = body.y + 1 + (n - scroll) as u16;
        let t = &app.todos[k];
        let lit = app.ringing.contains(&t.id);
        let row_bg = if n == sel { pal.wall } else { pal.ground };
        let base = Style::new().bg(row_bg);
        buf.set_string(body.x, y, " ".repeat(w), base);
        if n == sel {
            buf.set_string(body.x, y, "▌", base.fg(pal.beacon));
        }
        let (box_, ink) = if t.done { ("☑", base.fg(pal.dim).add_modifier(Modifier::CROSSED_OUT)) } else { ("☐", base.fg(pal.ink)) };
        buf.set_string(body.x + 2, y, box_, base.fg(if t.done { pal.dim } else { pal.ink }));
        app.hits.push((Rect::new(body.x + 1, y, 3, 1), Hit::TodoToggle(t.id)));
        // Right side: when it rings, the project (in "all"), and a delete.
        let mut right = String::new();
        if let Some(d) = t.due.filter(|_| !t.done) {
            right.push_str(&format!("⏰ {}", crate::todo::at_label(d, now, off)));
        }
        if all {
            if !right.is_empty() {
                right.push_str("  ");
            }
            right.push_str(&crate::usage::short(&t.project));
        }
        let rw = right.width() as u16;
        let del_x = body.right().saturating_sub(4);
        buf.set_string(del_x, y, " × ", base.fg(pal.dim));
        app.hits.push((Rect::new(del_x, y, 3, 1), Hit::TodoDel(t.id)));
        let rx = del_x.saturating_sub(rw + 2);
        let late = t.due.is_some_and(|d| d <= now) && !t.done;
        let rst = if lit { Style::new().bg(pal.signal).fg(pal.on_light) } else if late { base.fg(pal.ember) } else { base.fg(pal.dim) };
        if rw > 0 && rx > body.x + 12 {
            buf.set_string(rx, y, &right, rst);
        }
        let tw = (if rw > 0 { rx } else { del_x }).saturating_sub(body.x + 6) as usize;
        buf.set_string(body.x + 5, y, fit(&t.text, tw), ink);
        app.hits.push((Rect::new(body.x + 4, y, (tw as u16).max(1), 1), Hit::TodoEdit(t.id)));
    }
    if let View::Todo { sel: s, scroll: sc, .. } = &mut app.view {
        *s = sel;
        *sc = scroll;
    }
    paint_todo_box(buf, r, app, pal);
}

fn paint_todo_box(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    if r.height < 6 {
        app.todo_caret = None;
        return;
    }
    let y = r.bottom() - 2;
    let w = r.width.saturating_sub(2);
    let box_r = Rect::new(r.x + 1, y, w, 2);
    buf.set_style(box_r, Style::new().bg(pal.ground));
    let label = if app.todo_edit.is_some() { "edit" } else { "add " };
    buf.set_string(box_r.x, y, format!(" {label} "), Style::new().fg(pal.beacon).bg(pal.wall));
    let text_x = box_r.x + 7;
    let avail = (box_r.width as usize).saturating_sub(8);
    let caret = unicode_width::UnicodeWidthStr::width(&app.todo_input[..floor_at(&app.todo_input, app.todo_cur)]);
    let start = caret.saturating_sub(avail.saturating_sub(1));
    let shown = crate::app::slice_cols(&app.todo_input, start, start + avail);
    buf.set_string(text_x, y, &shown, Style::new().fg(pal.ink).bg(pal.ground));
    buf.set_string(box_r.x, y + 1, " @10m, @3pm or @tomorrow 9:00 sets a reminder", Style::new().fg(pal.haze));
    app.todo_caret = app.todo_box.then_some((text_x + (caret - start) as u16, y));
    app.hits.push((box_r, Hit::TodoBox));
}

fn floor_at(s: &str, at: usize) -> usize {
    if at >= s.len() {
        s.len()
    } else {
        let mut i = at;
        while i > 0 && !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

/// Worktree manager: inspect, merge, and prune leftover room worktrees.
fn draw_worktree_confirm_bar(
    buf: &mut Buffer,
    body: &mut Rect,
    hits: &mut Vec<(Rect, Hit)>,
    pal: &Pal,
    accent: Color,
    label: &str,
    confirm_btn: &str,
    confirm_hit: Option<Hit>,
) {
    if body.height < 2 {
        return;
    }
    let cancel_btn = " [Cancel] ";
    let bw = (confirm_btn.width() + cancel_btn.width() + 2) as u16;
    let bar_style = Style::new().bg(pal.wall).fg(accent).add_modifier(Modifier::BOLD);
    buf.set_string(body.x, body.y, " ".repeat(body.width as usize), bar_style);
    buf.set_string(body.x + 2, body.y, fit(label, body.width.saturating_sub(bw + 4) as usize), bar_style);
    if body.width > bw + 6 {
        let cx = body.right().saturating_sub(cancel_btn.width() as u16 + 1);
        buf.set_string(cx, body.y, cancel_btn, Style::new().bg(pal.wall).fg(pal.dim));
        hits.push((Rect::new(cx, body.y, cancel_btn.width() as u16, 1), Hit::WorktreeCancelConfirm));
        if let Some(hit) = confirm_hit {
            let fx = cx.saturating_sub(confirm_btn.width() as u16 + 1);
            buf.set_string(fx, body.y, confirm_btn, Style::new().bg(accent).fg(pal.on_light).add_modifier(Modifier::BOLD));
            hits.push((Rect::new(fx, body.y, confirm_btn.width() as u16, 1), hit));
        }
    }
    *body = Rect::new(body.x, body.y + 1, body.width, body.height - 1);
}

fn draw_worktrees(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::app::WorktreeOwner;
    if r.height < 2 || r.width < 16 {
        return;
    }
    let View::Worktrees { items, sel, scroll, main_dirty, confirm_merge, confirm_remove, busy, error, .. } = &mut app.view else { return };
    let hs = Style::new().bg(pal.wall).fg(pal.dim);
    buf.set_string(r.x, r.y, " ".repeat(r.width as usize), hs);
    buf.set_string(r.x + 2, r.y, "worktrees", hs.fg(pal.ink).add_modifier(Modifier::BOLD));

    let count = items.as_ref().map_or(0, Vec::len);
    let clean_orphans = items
        .as_ref()
        .map_or(0, |l| l.iter().filter(|it| matches!(it.owner, WorktreeOwner::Orphaned) && !it.wt.dirty && it.wt.ahead == 0).count());
    let summary = if *busy {
        "working…".to_string()
    } else if items.is_none() {
        "loading…".to_string()
    } else if *main_dirty {
        format!("{count} · main dirty")
    } else {
        format!("{count}")
    };
    buf.set_string(r.x + 13, r.y, &summary, hs);

    // Header actions on the right: Prune orphaned (when available) + Refresh.
    let mut rx = r.right().saturating_sub(1);
    let refresh_lbl = " ↻ refresh ";
    let rw = refresh_lbl.width() as u16;
    if rx >= r.x + 24 + rw {
        rx -= rw;
        buf.set_string(rx, r.y, refresh_lbl, hs.fg(pal.ink));
        app.hits.push((Rect::new(rx, r.y, rw, 1), Hit::WorktreeRefresh));
    }
    if clean_orphans > 0 {
        let prune_lbl = format!(" prune {clean_orphans} orphaned ");
        let pw = prune_lbl.width() as u16;
        if rx >= r.x + 24 + pw + 1 {
            rx -= pw + 1;
            buf.set_string(rx, r.y, &prune_lbl, hs.fg(pal.beacon));
            app.hits.push((Rect::new(rx, r.y, pw, 1), Hit::WorktreePruneOrphaned));
        }
    }

    let mut body = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    if let Some(err) = error.as_ref() {
        if body.height >= 2 {
            buf.set_string(body.x + 2, body.y, fit(&format!("! {err}"), body.width as usize - 4), Style::new().fg(pal.ember));
            body = Rect::new(body.x, body.y + 1, body.width, body.height - 1);
        }
    }
    if let Some(confirm_path) = confirm_remove.as_ref() {
        let matching_idx = items.as_ref().and_then(|l| l.iter().position(|it| &it.wt.path == confirm_path));
        let item = matching_idx.and_then(|idx| items.as_ref()?.get(idx));
        let label = item
            .map(|it| {
                let b = it.wt.branch.as_deref().unwrap_or("worktree");
                match (it.wt.dirty, it.wt.ahead) {
                    (true, n @ 1..) => format!("⚠ Force remove dirty {b} (+{n} ahead; branch kept)?"),
                    (true, 0) => format!("⚠ Force remove dirty {b}?"),
                    (false, n @ 1..) => format!("⚠ Remove {b} (+{n} unmerged; branch kept)?"),
                    (false, 0) => format!("⚠ Remove active {b} (stops live session)?"),
                }
            })
            .unwrap_or_else(|| "⚠ Remove worktree?".into());
        let btn = if item.is_some_and(|it| it.wt.dirty) { " [Confirm force remove] " } else { " [Confirm remove] " };
        draw_worktree_confirm_bar(
            buf,
            &mut body,
            &mut app.hits,
            pal,
            pal.ember,
            &label,
            btn,
            matching_idx.map(|idx| Hit::WorktreeRemove(idx, true)),
        );
    } else if let Some(confirm_path) = confirm_merge.as_ref() {
        let matching_idx = items.as_ref().and_then(|l| l.iter().position(|it| &it.wt.path == confirm_path));
        let label = matching_idx
            .and_then(|idx| items.as_ref()?.get(idx))
            .map(|it| {
                let b = it.wt.branch.as_deref().unwrap_or("worktree");
                match (it.wt.dirty, it.wt.ahead) {
                    (true, n @ 1..) => format!("⚠ Merge {b} (+{n} commit(s); dirty files stay in worktree)?"),
                    (true, 0) => format!("⚠ Merge {b} into main (dirty files stay in worktree)?"),
                    (false, n @ 1..) => format!("⚠ Merge {b} (+{n} commit(s)) into main?"),
                    (false, 0) => format!("⚠ Merge {b} into main?"),
                }
            })
            .unwrap_or_else(|| "⚠ Merge branch into main?".into());
        draw_worktree_confirm_bar(
            buf,
            &mut body,
            &mut app.hits,
            pal,
            pal.beacon,
            &label,
            " [Confirm merge] ",
            matching_idx.map(|idx| Hit::WorktreeMerge(idx, true)),
        );
    }

    let dim = Style::new().fg(pal.dim);
    let Some(list) = items.as_ref() else {
        if body.height >= 2 {
            buf.set_string(body.x + 3, body.y + 1, "loading worktrees…", dim);
        }
        return;
    };
    if list.is_empty() {
        let lines = [
            "no kiln worktrees.",
            "",
            "start a room in its own worktree with /new wt, or pick",
            "\"New room in its own worktree\" from ctrl-k.",
        ];
        for (k, l) in lines.iter().enumerate() {
            if (k as u16) + 1 < body.height {
                buf.set_string(body.x + 3, body.y + 1 + k as u16, fit(l, body.width as usize - 4), if k == 0 { Style::new().fg(pal.ink) } else { dim });
            }
        }
        return;
    }

    *sel = (*sel).min(list.len().saturating_sub(1));
    let footer_h = u16::from(body.height >= 4);
    let view = body.height.saturating_sub(1 + footer_h) as usize;
    if *sel < *scroll {
        *scroll = *sel;
    } else if *sel >= *scroll + view {
        *scroll = *sel + 1 - view;
    }
    *scroll = (*scroll).min(list.len().saturating_sub(view));
    let (sel_i, scroll_i) = (*sel, *scroll);
    let confirm_remove_path = confirm_remove.clone();
    let confirm_merge_path = confirm_merge.clone();
    let w = body.width as usize;

    for (n, item) in list.iter().enumerate().skip(scroll_i).take(view) {
        let y = body.y + 1 + (n - scroll_i) as u16;
        let on = n == sel_i;
        let row_bg = if on { pal.wall } else { pal.ground };
        let base = Style::new().bg(row_bg);
        buf.set_string(body.x, y, " ".repeat(w), base);
        if on {
            buf.set_string(body.x, y, "▌", base.fg(pal.beacon));
        }

        let dot_color = match &item.owner {
            WorktreeOwner::Active { busy: true, .. } => pal.signal,
            WorktreeOwner::Active { .. } => pal.ok,
            WorktreeOwner::Archived { .. } => pal.beacon,
            WorktreeOwner::Orphaned => pal.ember,
        };
        buf.set_string(body.x + 2, y, "●", base.fg(dot_color));

        // Right-aligned inline action chips.
        let mut right_x = body.right().saturating_sub(1);
        let confirming_this = confirm_remove_path.as_ref().is_some_and(|p| p == &item.wt.path);
        let rem_lbl = if confirming_this { " [confirm!] " } else { " [remove] " };
        let rem_w = rem_lbl.width() as u16;
        if right_x > body.x + 28 + rem_w {
            right_x -= rem_w;
            let rem_st = if confirming_this {
                Style::new().bg(pal.ember).fg(pal.on_light).add_modifier(Modifier::BOLD)
            } else {
                base.fg(if item.wt.dirty || item.wt.ahead > 0 { pal.ember } else { pal.dim })
            };
            buf.set_string(right_x, y, rem_lbl, rem_st);
            app.hits.push((Rect::new(right_x, y, rem_w, 1), Hit::WorktreeRemove(n, confirming_this)));
        }
        if item.wt.branch.is_some() {
            let confirming_merge = confirm_merge_path.as_ref().is_some_and(|p| p == &item.wt.path);
            let merge_lbl = if confirming_merge { " [confirm!] " } else { " [merge] " };
            let mw = merge_lbl.width() as u16;
            if right_x > body.x + 28 + mw {
                right_x -= mw;
                let merge_st = if confirming_merge {
                    Style::new().bg(pal.beacon).fg(pal.on_light).add_modifier(Modifier::BOLD)
                } else {
                    base.fg(if on { pal.ink } else { pal.dim })
                };
                buf.set_string(right_x, y, merge_lbl, merge_st);
                app.hits.push((Rect::new(right_x, y, mw, 1), Hit::WorktreeMerge(n, confirming_merge)));
            }
        }
        if !matches!(item.owner, WorktreeOwner::Orphaned) {
            let focus_lbl = match item.owner {
                WorktreeOwner::Archived { .. } => " [restore] ",
                _ => " [focus] ",
            };
            let fw = focus_lbl.width() as u16;
            if right_x > body.x + 28 + fw {
                right_x -= fw;
                buf.set_string(right_x, y, focus_lbl, base.fg(if on { pal.beacon } else { pal.dim }));
                app.hits.push((Rect::new(right_x, y, fw, 1), Hit::WorktreeFocus(n)));
            }
        }

        // Left: branch, owner, and git status badges.
        let branch = item.wt.branch.as_deref().unwrap_or("(detached)");
        let owner_text = match &item.owner {
            WorktreeOwner::Active { title, agent, busy: true, .. } => format!("active: {title} · {agent} (running)"),
            WorktreeOwner::Active { title, agent, .. } => format!("active: {title} · {agent}"),
            WorktreeOwner::Archived { title, agent, .. } => format!("archived: {title} · {agent}"),
            WorktreeOwner::Orphaned => "orphaned".to_string(),
        };
        let mut status_parts = Vec::new();
        if item.wt.prunable || !item.wt.path.exists() {
            status_parts.push("missing".to_string());
        } else if item.wt.dirty {
            status_parts.push("dirty".to_string());
        }
        if item.wt.ahead > 0 {
            status_parts.push(format!("+{}", item.wt.ahead));
        }
        if item.wt.behind > 0 {
            status_parts.push(format!("-{}", item.wt.behind));
        }
        if status_parts.is_empty() {
            status_parts.push("clean".to_string());
        }
        let status = status_parts.join(" ");

        let avail = right_x.saturating_sub(body.x + 5) as usize;
        let line = format!("{branch}  ·  {owner_text}  ·  {status}");
        let st = if on { base.fg(pal.ink).add_modifier(Modifier::BOLD) } else { base.fg(pal.ink) };
        buf.set_string(body.x + 4, y, fit(&line, avail), st);
        app.hits.push((Rect::new(body.x + 1, y, right_x.saturating_sub(body.x + 1).max(1), 1), Hit::WorktreeSel(n)));
    }

    if footer_h > 0 {
        if let Some(item) = list.get(sel_i) {
            let fy = body.bottom() - 1;
            let sha = item.wt.head.get(..7).unwrap_or(&item.wt.head);
            let detail = if sha.is_empty() {
                item.wt.path.display().to_string()
            } else {
                format!("{}  ({sha})", item.wt.path.display())
            };
            buf.set_string(body.x + 2, fy, fit(&detail, body.width.saturating_sub(4) as usize), dim);
        }
    }
}

fn graph_lane_color(idx: usize, pal: &Pal) -> Color {
    [pal.beacon, pal.hues[1], pal.hues[2], pal.hues[3], pal.hues[4], pal.hues[0]][idx % 6]
}

fn format_commit_time(ts: i64, off: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let local = ts + off;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let hour = secs / 3600;
    let min = (secs % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}")
}

fn graph_ref_style(r: &crate::git::GraphRef, pal: &Pal) -> Style {
    use crate::git::RefKind;
    if r.is_head {
        Style::new().bg(mix(pal.wall, pal.beacon, 0.28)).fg(pal.signal).add_modifier(Modifier::BOLD)
    } else {
        match r.kind {
            RefKind::Head => Style::new().bg(mix(pal.wall, pal.beacon, 0.28)).fg(pal.signal).add_modifier(Modifier::BOLD),
            RefKind::Branch => Style::new().bg(pal.wall).fg(pal.ok).add_modifier(Modifier::BOLD),
            RefKind::Remote => Style::new().bg(pal.wall).fg(pal.hues[1]),
            RefKind::Tag => Style::new().bg(pal.wall).fg(pal.hues[4]),
        }
    }
}

fn draw_ref_pills(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    max_x: u16,
    refs: &[crate::git::GraphRef],
    cap_each: usize,
    hidden: Option<&std::collections::BTreeSet<String>>,
    pal: &Pal,
    hits: &mut Vec<(Rect, Hit)>,
) -> u16 {
    for (idx, r) in refs.iter().enumerate() {
        let label = if r.is_head && r.name != "HEAD" {
            format!(" HEAD → {} ", r.name)
        } else if r.kind == crate::git::RefKind::Tag {
            format!(" ⚑ {} ", r.name)
        } else {
            format!(" {} ", r.name)
        };
        let room = max_x.saturating_sub(x) as usize;
        let lim = if cap_each > 0 { room.min(cap_each) } else { room };
        if lim < 5 {
            let left = refs.len() - idx;
            let more = format!("+{left}");
            if max_x.saturating_sub(x) as usize >= more.len() {
                buf.set_string(x, y, &more, Style::new().fg(pal.dim));
                x += more.len() as u16 + 1;
            }
            break;
        }
        let shown = fit(&label, lim);
        let w = shown.width() as u16;
        let st = if hidden.is_some_and(|h| h.contains(&r.name)) {
            Style::new().bg(pal.wall).fg(pal.dim)
        } else {
            graph_ref_style(r, pal)
        };
        buf.set_string(x, y, &shown, st);
        if w > 0 {
            hits.push((Rect::new(x, y, w, 1), Hit::GraphRef(r.clone())));
        }
        x += w + 1;
    }
    x
}

fn commit_message_lines(subject: &str, body: &str, width: usize, info_bg: Style, pal: &Pal) -> Vec<Line<'static>> {
    let w = width.max(12);
    let subj_st = info_bg.fg(pal.ink).add_modifier(Modifier::BOLD);
    let mut out = md::wrap(&[Span::styled(subject.to_string(), subj_st)], w, Span::raw(""), Span::raw(""));
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return out;
    }
    let body_st = info_bg.fg(pal.dim);
    let mut prev_blank = false;
    for raw in trimmed.lines() {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if !prev_blank {
                out.push(Line::default());
                prev_blank = true;
            }
            continue;
        }
        prev_blank = false;
        let indent = if line.starts_with("- ") || line.starts_with("* ") || line.starts_with("• ") {
            "  "
        } else {
            ""
        };
        out.extend(md::wrap(
            &[Span::styled(line.to_string(), body_st)],
            w,
            Span::raw(""),
            Span::styled(indent.to_string(), body_st),
        ));
    }
    out
}

fn draw_git_graph(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::app::{GraphFocus, View};
    if r.height < 4 || r.width < 20 {
        return;
    }
    let off = crate::usage::utc_offset();
    let now = crate::app::unix_now() as i64;
    let active_bg = mix(pal.wall, pal.haze, 0.55);
    let plain = Style::new().bg(pal.ground).fg(pal.ink);
    let hs = Style::new().bg(pal.wall).fg(pal.dim);
    buf.set_style(r, plain);
    buf.set_style(Rect::new(r.x, r.y, r.width, 1), hs);

    let View::GitGraph(st) = &mut app.view else { return };
    st.graph_area = None;
    st.files_area = None;
    st.diff_area = None;

    let repo_label = st
        .repo
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "no repo".to_string());

    let mut rx = r.right().saturating_sub(1);
    let refresh_lbl = " ↻ ";
    let rw = refresh_lbl.width() as u16;
    if rx > r.x + rw + 14 {
        rx -= rw;
        buf.set_string(rx, r.y, refresh_lbl, hs.fg(pal.beacon));
        app.hits.push((Rect::new(rx, r.y, rw, 1), Hit::GraphRefresh));
    }
    let det_lbl = if st.detail_open { " ▾ details " } else { " ▸ details " };
    let dw = det_lbl.width() as u16;
    if rx > r.x + dw + 14 {
        rx -= dw + 1;
        buf.set_string(rx, r.y, det_lbl, hs.fg(if st.detail_open { pal.ink } else { pal.dim }));
        app.hits.push((Rect::new(rx, r.y, dw, 1), Hit::GraphToggleDetail));
    }
    let total_refs = st.available_refs.len();
    let shown_refs = st.available_refs.iter().filter(|r| !st.hidden_branches.contains(&r.name)).count();
    let drop_lbl = if !st.all_branches {
        " branches ▾ ".to_string()
    } else if !st.hidden_branches.is_empty() && total_refs > 0 {
        format!(" {shown_refs}/{total_refs} branches ▾ ")
    } else {
        " branches ▾ ".to_string()
    };
    let drw = drop_lbl.width() as u16;
    if rx > r.x + drw + 14 {
        rx -= drw + 1;
        let active = app.branches_dropdown.is_some() || (st.all_branches && !st.hidden_branches.is_empty());
        buf.set_string(rx, r.y, &drop_lbl, hs.fg(if active { pal.beacon } else { pal.dim }));
        app.hits.push((Rect::new(rx, r.y, drw, 1), Hit::GraphBranchesMenu));
    }
    let br_lbl = if st.all_branches { " all " } else { " current " };
    let bw = br_lbl.width() as u16;
    if rx > r.x + bw + 14 {
        rx -= bw + 1;
        buf.set_string(rx, r.y, br_lbl, hs.fg(if st.all_branches && st.hidden_branches.is_empty() { pal.beacon } else { pal.ink }));
        app.hits.push((Rect::new(rx, r.y, bw, 1), Hit::GraphToggleBranches));
    }

    let mut lx = r.x + 1;
    let repo_room = rx.saturating_sub(lx + 1) as usize;
    let repo_shown = fit(&repo_label, repo_room.min(18));
    let repo_w = repo_shown.width() as u16;
    buf.set_string(lx, r.y, &repo_shown, hs.fg(pal.ink).add_modifier(Modifier::BOLD));
    lx += repo_w + 2;

    if lx + 8 < rx {
        let search_txt = if st.searching {
            format!(" / {}▏", st.query)
        } else if !st.query.is_empty() {
            format!(" / {} ", st.query)
        } else {
            " / search… ".to_string()
        };
        let search_st = if st.searching {
            Style::new().bg(active_bg).fg(pal.beacon).add_modifier(Modifier::BOLD)
        } else if !st.query.is_empty() {
            Style::new().bg(active_bg).fg(pal.ink)
        } else {
            hs.fg(pal.dim)
        };
        let sw = (search_txt.width() as u16).min(rx.saturating_sub(lx + 1));
        buf.set_string(lx, r.y, fit(&search_txt, sw as usize), search_st);
        app.hits.push((Rect::new(lx, r.y, sw, 1), Hit::GraphSearch));
    }

    let has_col_hdr = r.height >= 12 && r.width >= 48;
    if has_col_hdr {
        let cy = r.y + 1;
        buf.set_string(r.x + 2, cy, "Commit", plain.fg(pal.dim));
        let mut cx = r.right().saturating_sub(8);
        buf.set_string(cx, cy, "SHA", plain.fg(pal.dim));
        cx = cx.saturating_sub(6);
        buf.set_string(cx, cy, "Age", plain.fg(pal.dim));
        if r.width >= 62 {
            cx = cx.saturating_sub(14);
            buf.set_string(cx, cy, "Author", plain.fg(pal.dim));
        }
    }

    let top_off = 1 + u16::from(has_col_hdr);
    let body = Rect::new(r.x, r.y + top_off, r.width, r.height - top_off);
    if let Some(err) = &st.error {
        buf.set_string(body.x + 2, body.y + 1, fit(err, body.width.saturating_sub(4) as usize), plain.fg(pal.ember));
        return;
    }
    if st.busy && st.commits.is_empty() {
        buf.set_string(body.x + 2, body.y + 1, "loading git graph…", plain.fg(pal.dim));
        return;
    }

    let filtered = st.filtered_commits();
    if filtered.is_empty() {
        let msg = if st.query.is_empty() { "No commits in this repository." } else { "No matching commits." };
        buf.set_string(body.x + 2, body.y + 1, fit(msg, body.width.saturating_sub(4) as usize), plain.fg(pal.dim));
        return;
    }

    st.sel = st.sel.min(filtered.len() - 1);
    let show_detail = st.detail_open && body.height >= 12;
    let has_body = st.detail.as_ref().is_some_and(|d| !d.body.trim().is_empty());
    let graph_h = if show_detail {
        let pct = if has_body { 34 } else { 42 };
        (body.height * pct / 100).clamp(4, body.height.saturating_sub(7))
    } else {
        body.height
    };
    let graph_r = Rect::new(body.x, body.y, body.width, graph_h);
    st.graph_area = Some(graph_r);

    enum VisualRow<'a> {
        Commit { filtered_idx: usize, commit_idx: usize, row: Option<&'a crate::git::GraphRow> },
        Connector { spans: &'a [crate::git::GraphSpan] },
    }
    let mut visual: Vec<VisualRow<'_>> = Vec::new();
    let mut sel_vis = 0usize;
    if st.query.trim().is_empty() {
        for (idx, c_idx) in filtered.iter().enumerate() {
            if idx == st.sel {
                sel_vis = visual.len();
            }
            let row = st.rows.get(*c_idx);
            visual.push(VisualRow::Commit { filtered_idx: idx, commit_idx: *c_idx, row });
            if let Some(conn) = row.and_then(|r| r.connector.as_deref()) {
                visual.push(VisualRow::Connector { spans: conn });
            }
        }
    } else {
        for (idx, c_idx) in filtered.iter().enumerate() {
            if idx == st.sel {
                sel_vis = visual.len();
            }
            visual.push(VisualRow::Commit { filtered_idx: idx, commit_idx: *c_idx, row: None });
        }
    }

    let vh = graph_r.height as usize;
    let max_scroll = visual.len().saturating_sub(vh);
    if st.snap_sel {
        if sel_vis < st.list_scroll {
            st.list_scroll = sel_vis;
        } else if sel_vis >= st.list_scroll + vh {
            st.list_scroll = sel_vis + 1 - vh;
        }
        st.snap_sel = false;
    }
    st.list_scroll = st.list_scroll.min(max_scroll);

    for (n, vrow) in visual.iter().skip(st.list_scroll).take(vh).enumerate() {
        let y = graph_r.y + n as u16;
        let row_r = Rect::new(graph_r.x, y, graph_r.width, 1);
        match vrow {
            VisualRow::Connector { spans } => {
                let mut gx = graph_r.x + 1;
                for sp in *spans {
                    if gx >= graph_r.right() {
                        break;
                    }
                    if sp.ch != ' ' {
                        buf.set_string(gx, y, sp.ch.to_string(), plain.fg(graph_lane_color(sp.color, pal)));
                    }
                    gx += 1;
                }
            }
            VisualRow::Commit { filtered_idx, commit_idx, row } => {
                let c = &st.commits[*commit_idx];
                let selected = *filtered_idx == st.sel;
                let row_st = if selected { Style::new().bg(active_bg).fg(pal.ink) } else { plain };
                buf.set_style(row_r, row_st);
                let accent = row.map_or(pal.beacon, |gr| graph_lane_color(gr.color, pal));
                if selected {
                    let bar_col = if st.focus == GraphFocus::Commits { accent } else { pal.dim };
                    buf.set_string(graph_r.x, y, "▌", row_st.fg(bar_col));
                }

                let mut lx = graph_r.x + 1;
                if let Some(gr) = row {
                    for sp in &gr.node {
                        if lx + 2 >= graph_r.right() {
                            break;
                        }
                        if sp.ch != ' ' {
                            buf.set_string(lx, y, sp.ch.to_string(), row_st.fg(graph_lane_color(sp.color, pal)));
                        }
                        lx += 1;
                    }
                    lx += 2;
                } else {
                    let glyph = if c.uncommitted > 0 { "○" } else if c.refs.iter().any(|r| r.is_head) { "◉" } else { "●" };
                    buf.set_string(lx, y, glyph, row_st.fg(accent));
                    lx += 2;
                }

                let mut right_edge = graph_r.right().saturating_sub(1);
                if graph_r.width >= 38 {
                    let hash_w = 7u16;
                    let hx = right_edge.saturating_sub(hash_w);
                    let hst = if c.uncommitted > 0 { row_st.fg(pal.beacon) } else { row_st.fg(pal.hues[4]) };
                    buf.set_string(hx, y, fit(&c.short, hash_w as usize), hst);
                    right_edge = hx.saturating_sub(1);

                    let age = if c.uncommitted > 0 { "now".to_string() } else { clock(now.saturating_sub(c.time).max(0) as u64) };
                    if right_edge > lx + 12 {
                        let ax = right_edge.saturating_sub(5);
                        buf.set_string(ax, y, format!("{age:>4}"), row_st.fg(pal.dim));
                        right_edge = ax.saturating_sub(1);
                    }
                    if graph_r.width >= 62 && right_edge > lx + 20 {
                        let auth_w = 12u16;
                        let aux = right_edge.saturating_sub(auth_w);
                        buf.set_string(aux, y, fit(&c.author, auth_w as usize), row_st.fg(pal.dim));
                        right_edge = aux.saturating_sub(2);
                    }
                }

                if !c.refs.is_empty() && lx + 20 < right_edge {
                    let pill_max = right_edge.saturating_sub(18).max(lx);
                    lx = draw_ref_pills(buf, lx, y, pill_max, &c.refs, 22, Some(&st.hidden_branches), pal, &mut app.hits);
                }
                if lx < right_edge {
                    let msg_st = if c.uncommitted > 0 {
                        row_st.fg(pal.beacon).add_modifier(Modifier::BOLD)
                    } else if selected {
                        row_st.add_modifier(Modifier::BOLD)
                    } else {
                        row_st
                    };
                    buf.set_string(lx, y, fit(&c.subject, (right_edge - lx) as usize), msg_st);
                }
                app.hits.push((row_r, Hit::GraphSelect(*filtered_idx)));
            }
        }
    }

    if !show_detail {
        return;
    }

    let detail_r = Rect::new(body.x, body.y + graph_h, body.width, body.height - graph_h);
    for x in detail_r.left()..detail_r.right() {
        buf.set_string(x, detail_r.y, "─", plain.fg(pal.haze));
    }
    let detail_body = Rect::new(detail_r.x, detail_r.y + 1, detail_r.width, detail_r.height.saturating_sub(1));
    if detail_body.height < 4 {
        return;
    }

    let selected_hash = st.commits[filtered[st.sel]].hash.clone();
    if st.detail_loading.as_deref() == Some(selected_hash.as_str()) && st.detail.as_ref().is_none_or(|d| d.hash != selected_hash) {
        buf.set_string(detail_body.x + 2, detail_body.y + 1, "loading commit details…", plain.fg(pal.dim));
        return;
    }
    let Some(detail) = st.detail.as_ref() else {
        buf.set_string(detail_body.x + 2, detail_body.y + 1, "Select a commit to inspect its changes.", plain.fg(pal.dim));
        return;
    };

    let mut dy = detail_body.y;
    let info_bg = Style::new().bg(pal.wall).fg(pal.ink);
    let is_wt = detail.hash.is_empty();
    let has_sep = detail_body.height >= 6;
    let dt = if is_wt { String::new() } else { format_commit_time(detail.time, off) };
    let rel = if is_wt { String::new() } else { clock(now.saturating_sub(detail.time).max(0) as u64) };
    let when = if dt.is_empty() { rel } else { format!("{dt} ({rel})") };
    let who = if detail.email.is_empty() {
        detail.author.clone()
    } else {
        format!("{} <{}>", detail.author, detail.email)
    };
    let meta = format!("{who}  ·  {when}");
    let parent_pills: Vec<(String, String)> = detail.parents.iter()
        .map(|p| (p.clone(), format!(" {} ", p.chars().take(7).collect::<String>())))
        .collect();
    let parents_w: usize = if parent_pills.is_empty() {
        0
    } else {
        "parents ".len() + parent_pills.iter().map(|(_, lbl)| lbl.width() + 1).sum::<usize>()
    };
    let inline_parents = !is_wt && !parent_pills.is_empty()
        && detail_body.width as usize >= meta.width() + parents_w + 6;
    let separate_parents = !is_wt && !parent_pills.is_empty() && !inline_parents;

    let msg_w = detail_body.width.saturating_sub(4) as usize;
    let all_msg = if is_wt {
        Vec::new()
    } else {
        commit_message_lines(&detail.subject, &detail.body, msg_w, info_bg, pal)
    };
    let min_split = 5u16.min(detail_body.height / 2);
    let (card_h, shown_msg) = if is_wt {
        (1u16.min(detail_body.height.saturating_sub(2)), 0usize)
    } else {
        let meta_rows = 2u16 + u16::from(separate_parents);
        let msg_cap = (detail_body.height.saturating_sub(meta_rows + 1 + u16::from(has_sep) + min_split) as usize).max(1);
        let shown = all_msg.len().min(msg_cap);
        let h = (meta_rows + shown as u16 + 1).min(detail_body.height.saturating_sub(2 + u16::from(has_sep)));
        (h, shown)
    };
    let header_h = card_h + u16::from(has_sep);
    buf.set_style(Rect::new(detail_body.x, dy, detail_body.width, card_h), info_bg);

    let close_lbl = " × ";
    let close_r = Rect::new(detail_body.right().saturating_sub(close_lbl.width() as u16), dy, close_lbl.width() as u16, 1);
    buf.set_string(close_r.x, dy, close_lbl, info_bg.fg(pal.dim));
    app.hits.push((close_r, Hit::GraphToggleDetail));

    let mut hdr_end = close_r.x.saturating_sub(1);
    if is_wt {
        let total_adds: usize = detail.files.iter().map(|f| f.adds).sum();
        let total_dels: usize = detail.files.iter().map(|f| f.dels).sum();
        let fc = detail.files.len();
        let title = format!("Uncommitted · {fc} file{}", if fc == 1 { "" } else { "s" });
        let mut hx = detail_body.x + 2;
        let shown = fit(&title, hdr_end.saturating_sub(hx) as usize);
        buf.set_string(hx, dy, &shown, info_bg.fg(pal.beacon).add_modifier(Modifier::BOLD));
        hx += shown.width() as u16 + 2;
        if hx + 6 <= hdr_end && (total_adds > 0 || total_dels > 0) {
            let add_s = format!("+{total_adds}");
            buf.set_string(hx, dy, &add_s, info_bg.fg(pal.ok));
            hx += add_s.width() as u16 + 1;
            let del_s = format!("−{total_dels}");
            if hx + (del_s.width() as u16) <= hdr_end {
                buf.set_string(hx, dy, &del_s, info_bg.fg(pal.ember));
            }
        }
    } else {
        if hdr_end > detail_body.x + 20 {
            let copy_lbl = " copy ";
            let copy_r = Rect::new(hdr_end.saturating_sub(copy_lbl.width() as u16), dy, copy_lbl.width() as u16, 1);
            buf.set_string(copy_r.x, dy, copy_lbl, info_bg.fg(pal.beacon));
            app.hits.push((copy_r, Hit::GraphCopyHash));
            hdr_end = copy_r.x.saturating_sub(1);
        }

        let hash_lbl = if detail_body.width >= 68 {
            format!("commit {}", detail.hash)
        } else {
            format!("commit {}", detail.hash.chars().take(12).collect::<String>())
        };
        let mut hx = detail_body.x + 2;
        let hw = hdr_end.saturating_sub(hx) as usize;
        let shown_hash = fit(&hash_lbl, hw);
        buf.set_string(hx, dy, &shown_hash, info_bg.fg(pal.beacon).add_modifier(Modifier::BOLD));
        hx += shown_hash.width() as u16 + 1;
        if !detail.refs.is_empty() && hx + 6 < hdr_end {
            draw_ref_pills(buf, hx, dy, hdr_end, &detail.refs, 0, Some(&st.hidden_branches), pal, &mut app.hits);
        }
        dy += 1;

        let card_bottom = detail_body.y + card_h;
        if dy < card_bottom {
            let meta_max = if inline_parents {
                detail_body.width.saturating_sub(4 + parents_w as u16) as usize
            } else {
                detail_body.width.saturating_sub(4) as usize
            };
            buf.set_string(detail_body.x + 2, dy, fit(&meta, meta_max), info_bg.fg(pal.dim));
            if inline_parents {
                let mut px = detail_body.right().saturating_sub(parents_w as u16 + 1);
                buf.set_string(px, dy, "parents ", info_bg.fg(pal.dim));
                px += 8;
                for (p, lbl) in &parent_pills {
                    let pw = lbl.width() as u16;
                    buf.set_string(px, dy, lbl, info_bg.fg(pal.hues[1]).add_modifier(Modifier::UNDERLINED));
                    app.hits.push((Rect::new(px, dy, pw, 1), Hit::GraphJumpHash(p.clone())));
                    px += pw + 1;
                }
            }
            dy += 1;
        }

        if separate_parents && dy < card_bottom {
            buf.set_string(detail_body.x + 2, dy, "parents ", info_bg.fg(pal.dim));
            let mut px = detail_body.x + 10;
            for (p, lbl) in &parent_pills {
                let pw = lbl.width() as u16;
                if px + pw >= detail_body.right() {
                    break;
                }
                buf.set_string(px, dy, lbl, info_bg.fg(pal.hues[1]).add_modifier(Modifier::UNDERLINED));
                app.hits.push((Rect::new(px, dy, pw, 1), Hit::GraphJumpHash(p.clone())));
                px += pw + 1;
            }
            dy += 1;
        }

        let truncated_msg = all_msg.len() > shown_msg;
        for (idx, line) in all_msg.iter().take(shown_msg).enumerate() {
            if dy >= card_bottom {
                break;
            }
            if truncated_msg && idx + 1 == shown_msg && shown_msg >= 2 {
                let rem = all_msg.len() - (shown_msg - 1);
                buf.set_string(detail_body.x + 2, dy, fit(&format!("… +{rem} more lines"), msg_w), info_bg.fg(pal.haze));
            } else {
                buf.set_line(detail_body.x + 2, dy, line, msg_w as u16);
            }
            dy += 1;
        }

        if dy < card_bottom {
            let total_adds: usize = detail.files.iter().map(|f| f.adds).sum();
            let total_dels: usize = detail.files.iter().map(|f| f.dels).sum();
            let fc = detail.files.len();
            let summary = format!("{fc} file{} changed", if fc == 1 { "" } else { "s" });
            let mut sx = detail_body.x + 2;
            let max_x = detail_body.right().saturating_sub(1);
            let sw = summary.width().min(max_x.saturating_sub(sx) as usize);
            buf.set_string(sx, dy, fit(&summary, sw), info_bg.fg(pal.dim));
            sx += sw as u16 + 2;
            if sx + 10 <= max_x && (total_adds > 0 || total_dels > 0) {
                let add_s = format!("+{total_adds}");
                buf.set_string(sx, dy, &add_s, info_bg.fg(pal.ok));
                sx += add_s.width() as u16 + 1;
                let del_s = format!("−{total_dels}");
                if sx + (del_s.width() as u16) <= max_x {
                    buf.set_string(sx, dy, &del_s, info_bg.fg(pal.ember));
                }
            }
        }
    }

    let split_area = Rect::new(detail_body.x, detail_body.y + header_h, detail_body.width, detail_body.height.saturating_sub(header_h));
    if has_sep {
        let sep_y = detail_body.y + card_h;
        for x in detail_body.left()..detail_body.right() {
            buf.set_string(x, sep_y, "─", plain.fg(pal.haze));
        }
        if split_area.width >= 66 {
            let fw = (split_area.width / 3).clamp(22, 34);
            buf.set_string(split_area.x + fw, sep_y, "┬", plain.fg(pal.haze));
        }
    }
    if split_area.height < 2 {
        return;
    }
    let (files_r, diff_r) = if split_area.width >= 66 {
        let fw = (split_area.width / 3).clamp(22, 34);
        for y in split_area.top()..split_area.bottom() {
            buf.set_string(split_area.x + fw, y, "│", plain.fg(pal.haze));
        }
        (
            Rect::new(split_area.x, split_area.y, fw, split_area.height),
            Rect::new(split_area.x + fw + 1, split_area.y, split_area.width - fw - 1, split_area.height),
        )
    } else {
        let fh = (detail.files.len() as u16).clamp(1, (split_area.height / 3).clamp(2, 5));
        (
            Rect::new(split_area.x, split_area.y, split_area.width, fh),
            Rect::new(split_area.x, split_area.y + fh, split_area.width, split_area.height.saturating_sub(fh)),
        )
    };

    st.files_area = Some(files_r);
    st.diff_area = Some(diff_r);

    if detail.files.is_empty() {
        buf.set_string(files_r.x + 1, files_r.y, "No file changes", plain.fg(pal.dim));
    } else {
        st.file_sel = st.file_sel.min(detail.files.len() - 1);
        let fh = files_r.height as usize;
        if st.focus == GraphFocus::Files && fh > 0 {
            if st.file_sel < st.file_scroll {
                st.file_scroll = st.file_sel;
            } else if st.file_sel >= st.file_scroll + fh {
                st.file_scroll = st.file_sel + 1 - fh;
            }
        }
        st.file_scroll = st.file_scroll.min(detail.files.len().saturating_sub(fh));
        for (n, file) in detail.files.iter().skip(st.file_scroll).take(fh).enumerate() {
            let idx = st.file_scroll + n;
            let y = files_r.y + n as u16;
            let f_row = Rect::new(files_r.x, y, files_r.width, 1);
            let active = idx == st.file_sel;
            let fst = if active { Style::new().bg(active_bg).fg(pal.ink) } else { plain };
            buf.set_style(f_row, fst);
            if active {
                let bar_col = if st.focus == GraphFocus::Files { pal.beacon } else { pal.dim };
                buf.set_string(files_r.x, y, "▌", fst.fg(bar_col));
            }
            let sc = match file.status {
                'A' => pal.ok,
                'D' => pal.ember,
                'R' => pal.beacon,
                _ => pal.signal,
            };
            buf.set_string(files_r.x + 1, y, file.status.to_string(), fst.fg(sc).add_modifier(Modifier::BOLD));
            let stat = format!("+{} −{}", file.adds, file.dels);
            let sw = stat.width() as u16;
            let show_stat = files_r.width > sw + 10;
            if show_stat {
                let sx = files_r.right().saturating_sub(sw + 1);
                let add_s = format!("+{}", file.adds);
                let del_s = format!("−{}", file.dels);
                buf.set_string(sx, y, &add_s, fst.fg(pal.ok));
                buf.set_string(sx + add_s.width() as u16 + 1, y, &del_s, fst.fg(pal.ember));
            }
            let name_room = files_r.width.saturating_sub(4 + if show_stat { sw + 2 } else { 0 }) as usize;
            let label = match &file.old_path {
                Some(old) => format!("{old} → {}", file.path),
                None => file.path.clone(),
            };
            buf.set_string(files_r.x + 3, y, fit(&one_line(&workspace_line(&label), 180), name_room), fst);
            app.hits.push((f_row, Hit::GraphFile(idx)));
        }
    }

    if diff_r.height > 0 && diff_r.width > 4 {
        let w = diff_r.width.saturating_sub(2);
        app.sel_regions.push(Rect::new(diff_r.x + 1, diff_r.y, w, diff_r.height));
        if detail.diff.is_empty() {
            buf.set_string(diff_r.x + 2, diff_r.y, "No text diff", plain.fg(pal.dim));
            return;
        }
        let file_sel = st.file_sel.min(detail.files.len().saturating_sub(1));
        let need_rebuild = st.diff_cache.as_ref().is_none_or(|(cw, h, fs, _)| *cw != w || h != &detail.hash || *fs != file_sel);
        if need_rebuild {
            let raw: Vec<&str> = detail.diff.lines().collect();
            let lines = if let Some(file) = detail.files.get(file_sel) {
                let start = file.diff_line.min(raw.len());
                let end = raw[start..].iter().enumerate().skip(1)
                    .find(|(_, l)| l.starts_with("diff --git "))
                    .map_or(raw.len(), |(off, _)| start + off);
                diff_wrapped_file_lines(&raw[start..end], crate::hl::lang_of(&file.path), w, pal)
            } else {
                diff_wrapped_file_lines(&raw, "", w, pal)
            };
            st.diff_cache = Some((w, detail.hash.clone(), file_sel, lines));
        }
        let lines = &st.diff_cache.as_ref().unwrap().3;
        let dh = diff_r.height as usize;
        st.diff_scroll = st.diff_scroll.min(lines.len().saturating_sub(dh));
        for (n, l) in lines.iter().skip(st.diff_scroll).take(dh).enumerate() {
            buf.set_line(diff_r.x + 1, diff_r.y + n as u16, l, w);
        }
    }
}

fn draw_usage(buf: &mut Buffer, r: Rect, app: &mut App, pal: &Pal) {
    use crate::usage::{dollars, group, short, today, tokens, Row, Sum};
    if r.height == 0 {
        return;
    }
    let project = app.usage_project();
    let View::Usage { rows, range, all, scroll } = &mut app.view else { return };
    let (range, all) = (*range, *all);
    // Header band: periods and scope, the chosen ones lit.
    let hs = Style::new().bg(pal.wall).fg(pal.dim);
    buf.set_string(r.x, r.y, " ".repeat(r.width as usize), hs);
    buf.set_string(r.x + 2, r.y, "spend", hs.fg(pal.ink).add_modifier(Modifier::BOLD));
    let mut x = r.x + 10;
    for (k, l) in ["today", "7 days", "30 days", "all time"].iter().enumerate() {
        let st = if k == range { hs.fg(pal.ink).add_modifier(Modifier::BOLD | Modifier::UNDERLINED) } else { hs };
        buf.set_string(x, r.y, *l, st);
        app.hits.push((Rect::new(x, r.y, l.len() as u16, 1), Hit::Range(k)));
        x += l.len() as u16 + 3;
    }
    let scope = if all { "all projects".to_string() } else { short(&project) };
    let sx = (r.x + r.width).saturating_sub(scope.width() as u16 + 2);
    if sx > x {
        buf.set_string(sx, r.y, &scope, hs.fg(pal.beacon));
        app.hits.push((Rect::new(sx, r.y, scope.width() as u16, 1), Hit::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))));
    }
    let body = Rect::new(r.x, r.y + 1, r.width, r.height - 1);
    let Some((rows, off)) = rows else {
        buf.set_string(body.x + 2, body.y + 1, "reading agent logs…", Style::new().fg(pal.dim));
        return;
    };
    let now = today(*off);
    let from = [now, now - 6, now - 29, i64::MIN][range];
    let loaded = rows;
    let scoped_ever: u64 = loaded.iter().filter(|r| all || r.project == project).map(|r| r.input + r.output).sum();
    let mine: Vec<Row>;
    let rows: &[Row] = if all {
        loaded
    } else {
        mine = loaded.iter().filter(|r| r.project == project).cloned().collect();
        &mine
    };
    let w = body.width.saturating_sub(4) as usize;
    let mut lines: Vec<Line> = Vec::new();
    let (total, _) = group(rows, from, |_| String::new());
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(format!(" {}", dollars(&total)), Style::new().fg(pal.ink).add_modifier(Modifier::BOLD)),
        Span::styled(format!("   {} tokens", tokens(total.tokens)), Style::new().fg(pal.dim)),
        Span::styled(format!("   {} from cache", pct(total.cread, total.tokens)), Style::new().fg(pal.haze)),
    ]));
    // Daily strip over the period (capped to what fits).
    let days = match range { 0 => 1, 1 => 7, 2 => 30, _ => (w / 2).max(1) as i64 };
    let days = days.min(w as i64 / 2);
    if days > 1 {
        let mut per = vec![0f64; days as usize];
        for r in rows {
            let k = r.day - (now - days + 1);
            if (0..days).contains(&k) {
                per[k as usize] += if r.cost > 0.0 { r.cost } else { r.input as f64 * 1e-6 };
            }
        }
        let max = per.iter().cloned().fold(0.0, f64::max).max(1e-9);
        let bars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let strip: String = per.iter().map(|v| if *v <= 0.0 { ' ' } else { bars[((v / max) * 7.0).round() as usize] }).flat_map(|c| [c, ' ']).collect();
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![Span::raw(" "), Span::styled(strip, Style::new().fg(pal.beacon))]));
        lines.push(Line::styled(format!(" {days} days ago{:>1$}", "today", (days as usize * 2).saturating_sub(13)), Style::new().fg(pal.haze)));
    }
    let max_cost = |g: &[(String, Sum)]| g.iter().map(|x| x.1.cost).fold(0.0, f64::max);
    let section = |title: &str, g: Vec<(String, Sum)>, lines: &mut Vec<Line>| {
        if g.is_empty() {
            return;
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!(" {title}"), Style::new().fg(pal.dim).add_modifier(Modifier::BOLD)));
        let mc = max_cost(&g).max(1e-9);
        let mt = g.iter().map(|x| x.1.tokens).max().unwrap_or(1).max(1) as f64;
        let name_w = (w / 3).clamp(12, 34);
        let bar_w = w.saturating_sub(name_w + 24).min(30);
        for (k, s) in g.iter().take(10) {
            let frac = if mc > 1e-9 && s.cost > 0.0 { s.cost / mc } else { s.tokens as f64 / mt };
            let n = ((frac * bar_w as f64).round() as usize).max(1).min(bar_w);
            let lit = if s.cost > 0.0 { pal.beacon } else { pal.haze };
            lines.push(Line::from(vec![
                Span::styled(format!("   {:<1$}", fit(k, name_w), name_w), Style::new().fg(pal.ink)),
                Span::styled(format!("{:>10}", dollars(s)), Style::new().fg(pal.ink)),
                Span::styled(format!("{:>9}  ", tokens(s.tokens)), Style::new().fg(pal.dim)),
                Span::styled("━".repeat(n), Style::new().fg(lit)),
            ]));
        }
    };
    // Every project in this period, even when the header is this room's project.
    section("by project", group(loaded, from, |r| short(&r.project)).1, &mut lines);
    section("by agent", group(rows, from, |r| if r.origin == r.agent { r.agent.clone() } else { format!("{} · {}", r.agent, r.origin) }).1, &mut lines);
    section("by model", group(rows, from, |r| r.model.clone()).1, &mut lines);
    if total.tokens == 0 {
        lines.push(Line::raw(""));
        let mut note = String::from(" nothing in this period");
        if scoped_ever > 0 {
            note.push_str(&format!(" \u{00b7} {} in this project over all time", tokens(scoped_ever)));
        }
        let elsewhere: u64 = loaded.iter().filter(|r| r.day >= from && !all && r.project != project).map(|r| r.input + r.output).sum();
        if elsewhere > 0 {
            note.push_str(&format!(" \u{00b7} {} in other projects", tokens(elsewhere)));
        }
        lines.push(Line::styled(note, Style::new().fg(pal.dim)));
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(" API-equivalent list price; a subscription isn't billed per token.", Style::new().fg(pal.haze)));
    if total.unpriced {
        lines.push(Line::styled(" has no known price; add one to prices.json in the kiln data folder.", Style::new().fg(pal.haze)));
    }
    *scroll = (*scroll).min(lines.len().saturating_sub(body.height as usize));
    for (k, l) in lines.iter().skip(*scroll).take(body.height as usize).enumerate() {
        buf.set_line(body.x + 1, body.y + k as u16, l, body.width.saturating_sub(2));
    }
}

fn pct(a: u64, b: u64) -> String {
    if b == 0 { "0%".into() } else { format!("{:.0}%", a as f64 * 100.0 / b as f64) }
}

// ───────────────────────────── bottom ─────────────────────────────

fn approval_lines(app: &App, i: usize, width: u16) -> Vec<Line<'static>> {
    let pal = &app.pal;
    let Some(t) = app.threads.get(i) else { return vec![] };
    let Some(req) = t.approvals.front() else { return vec![] };
    let w = width as usize;
    let on = Style::new().fg(pal.on_light).bg(pal.signal);
    if app.deferred && i == app.focus {
        return vec![Line::from(vec![
            Span::styled(" needs you ", on.add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {} ", fit(&req.title, w.saturating_sub(32))), Style::new().fg(pal.ink)),
            Span::styled(" ctrl-g to answer", Style::new().fg(pal.dim)),
        ])];
    }
    let head = format!(" {} needs you · {} ", t.meta.kind.name(), req.title);
    let head = fit(&head, w);
    let mut out = vec![Line::from(vec![
        Span::styled(head.clone(), on.add_modifier(Modifier::BOLD)),
        Span::styled(" ".repeat(w.saturating_sub(head.width())), on),
    ])];
    let band = mix(pal.ground, pal.signal, 0.07);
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
        out.push(Line::styled(format!("  … {more} more lines"), Style::new().fg(pal.dim).bg(band)));
    }
    let mut choices = vec![Span::raw(" ")];
    for c in &req.choices {
        choices.push(Span::styled(format!(" {} ", c.key), on.add_modifier(Modifier::BOLD)));
        choices.push(Span::styled(format!(" {}   ", c.label), Style::new().fg(pal.ink)));
    }
    choices.push(Span::styled(" esc ", Style::new().fg(pal.ink).bg(pal.haze)));
    choices.push(Span::styled(" later", Style::new().fg(pal.dim)));
    if t.approvals.len() > 1 {
        choices.push(Span::styled(format!("   +{} waiting", t.approvals.len() - 1), Style::new().fg(pal.dim)));
    }
    out.push(Line::from(choices));
    out
}

fn attachment_chips(attach: &[String], width: u16, rows: u16) -> Vec<(u16, u16, String)> {
    let mut chips = Vec::new();
    let mut x = 2;
    let mut y = 0;
    for (k, p) in attach.iter().enumerate() {
        let name = p.rsplit('/').next().unwrap_or(p);
        let more = if k + 1 < attach.len() { format!(" +{}", attach.len() - k - 1).width() as u16 } else { 0 };
        let name_width = width.saturating_sub(9 + if y + 1 == rows { more } else { 0 });
        if name_width == 0 {
            break;
        }
        let mut chip = format!(" {} {} ", attach_icon(name), fit(name, usize::from(name_width.min(24))));
        if x + chip.width() as u16 + 3 > width && y + 1 < rows {
            x = 2;
            y += 1;
            let name_width = width.saturating_sub(9 + if y + 1 == rows { more } else { 0 });
            chip = format!(" {} {} ", attach_icon(name), fit(name, usize::from(name_width.min(24))));
        }
        let end = x + chip.width() as u16 + 3;
        if end + if y + 1 == rows { more } else { 0 } > width {
            break;
        }
        chips.push((x, y, chip));
        x = end + 1;
    }
    chips
}

fn draw_attach(buf: &mut Buffer, r: Rect, chips: &[(u16, u16, String)], total: usize, pal: &Pal) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let badge = Style::new().fg(pal.on_light).bg(pal.beacon);
    let mut end = (r.x, r.y);
    for (k, (x, y, label)) in chips.iter().enumerate() {
        let (x, y) = (r.x + x, r.y + y);
        let button = x + label.width() as u16;
        buf.set_string(x, y, label, badge);
        buf.set_string(button, y, " × ", badge.add_modifier(Modifier::BOLD));
        hits.push((Rect::new(button, y, 3, 1), Hit::Unattach(k)));
        end = (button + 3, y);
    }
    if chips.len() < total {
        buf.set_stringn(end.0, end.1, format!(" +{}", total - chips.len()), r.right().saturating_sub(end.0) as usize, Style::new().fg(pal.dim));
    }
    hits
}

/// The chip icon for an attached file: a picture, a document of its kind, or a file.
fn attach_icon(name: &str) -> &'static str {
    if crate::app::is_image(name) {
        "▣"
    } else {
        crate::doc::kind_of(std::path::Path::new(name)).map_or("◇", |k| k.icon())
    }
}

fn draw_rule(buf: &mut Buffer, r: Rect, app: &App, i: Option<usize>, live: bool, two: bool, pal: &Pal) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let Some(i) = i.filter(|&i| i < app.threads.len()) else {
        let line = if live && two { pal.dim } else { pal.haze };
        buf.set_string(r.x, r.y, "─".repeat(r.width as usize), Style::new().fg(line));
        return hits;
    };
    let t = &app.threads[i];
    let edge = |buf: &mut Buffer, dx: u16, c: Color| buf.set_string(r.x + dx, r.y, "▂", Style::new().fg(c).bg(pal.ground));
    match light(t, app) {
        Light::Hot(on) => {
            let c = if on { pal.signal } else { mix(pal.wall, pal.signal, 0.6) };
            (0..r.width).for_each(|dx| edge(buf, dx, c));
        }
        Light::Ember => (0..r.width).for_each(|dx| edge(buf, dx, pal.ember)),
        Light::Lit(_) | Light::Glow | Light::Dark => {
            let c = if live { mix(pal.wall, pal.haze, 0.5) } else { pal.wall };
            (0..r.width).for_each(|dx| edge(buf, dx, c));
        }
    }
    // The placeholder already names the agent; the edge only speaks when there is
    // something to say (a queue, a comparison), or in a split where two composers show.
    let st = Style::new().fg(pal.hue(&t.meta.kind)).bg(pal.ground);
    let mut x = r.x + 2;
    if two || !t.queue.is_empty() {
        let label = format!(" to {} ", t.meta.kind.name());
        buf.set_string(r.x + 2, r.y, &label, st);
        x += label.width() as u16;
    }
    if !t.queue.is_empty() {
        // "· 2 queued ×": click takes the last queued message back into the composer.
        let q = format!("· {} queued ", t.queue.len());
        buf.set_string(x, r.y, &q, st);
        let xx = x + q.width() as u16;
        buf.set_string(xx, r.y, " × ", Style::new().fg(pal.on_light).bg(pal.hue(&t.meta.kind)));
        hits.push((Rect::new(x, r.y, q.width() as u16 + 3, 1), Hit::Unqueue(i)));
        x = xx + 4;
    }
    // A comparison owns the rule while it runs, with its own stop.
    if t.meta.lane.is_none() && live && matches!(app.view, View::Chat) {
        if let Some(run) = app.comparisons.get(&t.meta.id) {
            let phase = format!(" {} · {}/6 ", crate::harness::STAGES[run.stage], run.stage + 1);
            let stop = if r.width >= 46 { " ■ Stop comparison " } else { " ■ Stop " };
            buf.set_string(x, r.y, phase, st);
            let rx = r.right() - stop.width() as u16 - 1;
            buf.set_string(rx, r.y, stop, Style::new().bg(pal.beacon).fg(pal.on_light));
            hits.push((Rect::new(rx, r.y, stop.width() as u16, 1), Hit::CancelCompare));
        }
    }
    hits
}

/// Composer lines with a hard wrap at `w`; returns the cursor (col, row).
fn composer_lines(app: &App, ti: Option<usize>, live: bool, w: u16) -> (Vec<Line<'static>>, (u16, u16)) {
    let pal = &app.pal;
    let w = w.max(8) as usize;
    let t = ti.and_then(|i| app.threads.get(i));
    let (text, at) = match t {
        Some(_) if ti == Some(app.focus) => (app.input.as_str(), app.cursor),
        Some(t) => (t.draft.as_str(), t.draft_cur),
        _ => (app.input.as_str(), app.cursor),
    };
    let hue = t.map(|t| pal.hue(&t.meta.kind)).unwrap_or(pal.ink);
    let prompt = Style::new().fg(if live { hue } else { pal.haze }).add_modifier(Modifier::BOLD);
    if text.is_empty() {
        let who = t.map(|t| t.meta.kind.name().to_string()).unwrap_or_else(|| "an agent".into());
        let busy = t.is_some_and(|t| t.busy);
        let sub = t.is_some_and(|t| t.meta.lane.is_some());
        let side = t.is_some_and(|t| t.meta.parent.is_some());
        let ph = if matches!(app.view, View::Docs { .. }) && live && app.docs.open.is_some() {
            format!("ask {who} about this document · ←/→ pages · esc back to the list")
        } else if matches!(app.view, View::Docs { .. }) && live {
            format!("↑↓ enter to read · or ask {who}: “open the attention paper”, “summarize the spec”")
        } else if matches!(app.view, View::File) && live {
            if let Some(sf) = &app.side_file && sf.is_editing() {
                "editing on the right · esc finishes editing".to_string()
            } else {
                format!("ask {who} about this file · ↑↓←→ move · ↵ edit · esc close")
            }
        } else if sub {
            "a subagent's lane is read-only · ctrl-l next lane · esc back to the room".to_string()
        } else if app.threads.is_empty() {
            format!("Message {} to start a room…", app.default_kind().name())
        } else if !live {
            if side { "ask the side chat…".to_string() } else { format!("message {who}…") }
        } else if busy { format!("{who} is working · enter queues · ctrl-enter steers") } else if side { format!("ask the side chat · {who} · esc back to the room") } else { format!("Message {who}…") };
        return (vec![Line::from(vec![Span::styled("› ", prompt), Span::styled(ph, Style::new().fg(pal.dim))])], (0, 0));
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut row = String::new();
    let mut col = 0usize;
    let mut cursor = (0u16, 0u16);
    let text_style = Style::new().fg(if live { pal.ink } else { pal.dim });
    let push_row = |row: &mut String, lines: &mut Vec<Line<'static>>| {
        let p = if lines.is_empty() { "› " } else { "  " };
        lines.push(Line::from(vec![Span::styled(p, prompt), Span::styled(std::mem::take(row), text_style)]));
    };
    for (bi, ch) in text.char_indices() {
        if bi == at {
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
    if at >= text.len() {
        if col >= w {
            push_row(&mut row, &mut lines);
            col = 0;
        }
        cursor = (col as u16, lines.len() as u16);
    }
    push_row(&mut row, &mut lines);
    (lines, cursor)
}

fn draw_hint(buf: &mut Buffer, r: Rect, app: &App, pal: &Pal, composer: bool) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let key = |c: KeyCode, m: KeyModifiers| Hit::Key(KeyEvent::new(c, m));
    let none = KeyModifiers::NONE;
    let ctrl = KeyModifiers::CONTROL;
    let run = |s: &str| Hit::Run(s.into());
    // The toolbar: every action of the current view as a button.
    let mut left: Vec<(&str, &str, Hit)> = Vec::new();
    let view = if composer { &View::Chat } else { &app.view };
    match view {
        View::Todo { .. } => {
            left = vec![
                ("←", "Back", key(KeyCode::Esc, none)),
                ("+", "Add", Hit::TodoBox),
                ("e", "Edit", Hit::TodoEditSel),
                ("☐", "Tick", key(KeyCode::Char(' '), none)),
                ("×", "Remove", key(KeyCode::Delete, none)),
                ("⇄", "This project / all", key(KeyCode::Tab, none)),
            ];
        }
        View::Docs { .. } if app.docs.open.is_some() => {
            left = vec![
                ("←", "Back", key(KeyCode::Esc, none)),
                ("‹", "Page", key(KeyCode::Left, none)),
                ("›", "Page", key(KeyCode::Right, none)),
            ];
        }
        View::Docs { .. } => {
            left = vec![
                ("←", "Back", key(KeyCode::Esc, none)),
                ("↵", "Read", key(KeyCode::Enter, none)),
            ];
        }
        View::File => {
            if app.side_file.as_ref().is_some_and(crate::app::SideFile::preview_is_pdf) {
                left = vec![
                    ("←", "Back", key(KeyCode::Esc, none)),
                    ("+", "Zoom in", Hit::FilePdfZoom(1)),
                    ("−", "Zoom out", Hit::FilePdfZoom(-1)),
                    ("0", "Fit", Hit::FilePdfZoom(0)),
                    ("↗", "Open", Hit::FileSideExternal),
                ];
            } else {
                left = vec![
                    ("←", "Back", key(KeyCode::Esc, none)),
                    ("✎", "Edit", Hit::FileSideEdit),
                    ("↗", "Open", Hit::FileSideExternal),
                ];
            }
        }
        View::Usage { .. } => {
            left = vec![
                ("←", "Back", key(KeyCode::Esc, none)),
                ("◂", "Earlier", key(KeyCode::Left, none)),
                ("▸", "Later", key(KeyCode::Right, none)),
                ("⇄", "This project / all", key(KeyCode::Tab, none)),
            ];
        }
        View::Diff { mode, confirm, nav, preview, .. } => {
            left = vec![
                ("←", if *preview { "Files" } else { "Back" }, key(KeyCode::Esc, none)),
                ("⟲", mode.label(), Hit::DiffCycleMode),
                ("⇥", if *nav { "Keys on" } else { "Nav keys" }, Hit::DiffNav),
            ];
            if *confirm {
                left.push(("×", "Confirm discard", Hit::DiffDiscard));
                left.push(("←", "Cancel", Hit::DiffCancel));
            }
            left.push(("✓", "Commit", Hit::Type("/commit ".into())));
            left.push(("↑", "Push", run("push")));
            left.push(("⇡", "Pull request", run("pr")));
        }
        View::Files => {
            left.push(("←", "Back", key(KeyCode::Esc, none)));
            if let Some(path) = &app.explorer.selected
                && app.explorer.rows().iter().any(|(e, _)| &e.path == path && e.kind == crate::explorer::Kind::File)
            {
                left.push(("↗", "Open file", Hit::FileSideOpenFull(path.clone())));
                left.push(("^C", "Copy file", key(KeyCode::Char('c'), ctrl)));
            }
            left.push(("^V", "Paste", key(KeyCode::Char('v'), ctrl)));
            left.push(("↻", "Refresh", Hit::FileRefresh));
        }
        View::Worktrees { sel, confirm_merge, confirm_remove, .. } => {
            let sel = *sel;
            if confirm_remove.is_some() {
                left = vec![
                    ("✓", "Confirm remove", Hit::WorktreeRemove(sel, true)),
                    ("×", "Cancel", Hit::WorktreeCancelConfirm),
                ];
            } else if confirm_merge.is_some() {
                left = vec![
                    ("✓", "Confirm merge", Hit::WorktreeMerge(sel, true)),
                    ("×", "Cancel", Hit::WorktreeCancelConfirm),
                ];
            } else {
                left = vec![
                    ("←", "Back", key(KeyCode::Esc, none)),
                    ("↵", "Focus", Hit::WorktreeFocus(sel)),
                    ("⇄", "Merge", Hit::WorktreeMerge(sel, false)),
                    ("×", "Remove", Hit::WorktreeRemove(sel, false)),
                    ("✂", "Prune orphaned", Hit::WorktreePruneOrphaned),
                    ("↻", "Refresh", Hit::WorktreeRefresh),
                ];
            }
        }
        View::GitGraph(_) => {
            left = vec![
                ("←", "Back", key(KeyCode::Esc, none)),
                ("⇥", "Pane", key(KeyCode::Tab, none)),
                ("/", "Search", Hit::GraphSearch),
                ("b", "Branches", Hit::GraphToggleBranches),
                ("↻", "Refresh", Hit::GraphRefresh),
            ];
        }
        View::Chat if app.launcher => {
            left = vec![("←", "Close", key(KeyCode::Esc, none))];
        }
        View::Chat if app.threads.is_empty() => {
            left = vec![("↧", "Import session", run("import")), ("$", "Usage", run("cost"))];
        }
        View::Chat => {}
    }
    // One row on the composer's wall colour, so composer and toolbar read as one
    // block: who you are talking to on the left, attachments and send on the right.
    let base = Style::new().bg(pal.wall).fg(pal.dim);
    buf.set_style(r, base);
    let y = r.y;
    let mut x = r.x + 2;
    let mut hover_tip: Option<String> = None;
    let focused = app.focused().filter(|_| composer);
    // Right end first, so it never gets pushed off.
    let mut tail: Vec<(String, Style, Hit)> = Vec::new();
    if let Some(t) = focused.filter(|t| t.meta.lane.is_none()) {
        let i = app.focus;
        let typed = !app.input.trim().is_empty() || !app.attach.is_empty();
        if crate::attachment::NATIVE && r.width >= 45 {
            tail.push((" paste ".into(), base, key(KeyCode::Char('v'), ctrl)));
        }
        if t.busy && !typed {
            tail.push((" ■ stop ".into(), base.fg(pal.ink).add_modifier(Modifier::BOLD), Hit::Stop(i)));
        } else {
            if t.busy && typed {
                let st = Style::new().bg(pal.wall).fg(pal.ink).add_modifier(Modifier::BOLD);
                tail.push((" steer ⌃⏎ ".into(), st, Hit::Steer(i)));
            }
            let lbl = if t.busy { " queue ⏎ " } else { " send ⏎ " };
            let st = if typed { Style::new().bg(pal.beacon).fg(pal.on_light).add_modifier(Modifier::BOLD) } else { base };
            tail.push((lbl.into(), st, Hit::Send(i)));
        }
    }
    if composer {
        tail.push((" ⋯ ".into(), base.fg(pal.ink), key(KeyCode::Char('k'), ctrl)));
    }
    if let Some(rel) = app.update_available.as_ref().filter(|_| (composer || app.threads.is_empty()) && !app.update_dismissed && r.width >= 90) {
        tail.push((
            format!(" ↑ v{} ", rel.version),
            base.fg(pal.beacon).add_modifier(Modifier::BOLD),
            Hit::Update,
        ));
    }
    let tail_w: u16 = tail.iter().map(|t| t.0.width() as u16).sum();
    let mut edge = r.right().saturating_sub(tail_w + 1);
    let mut tx = edge;
    for (lbl, st, hit) in tail {
        let w = lbl.width() as u16;
        buf.set_string(tx, y, &lbl, st);
        hits.push((Rect::new(tx, y, w, 1), hit));
        tx += w;
    }
    // Who: a living agent mark, the model, the effort, then the plan's usage rings.
    // Mark and name open the picker; the rings open usage and explain themselves on hover.
    if let Some(t) = focused.filter(|_| x + 4 < edge) {
        let hue = pal.hue(&t.meta.kind);
        let live = t.busy || t.starting;
        let mark = agent_mark(&t.meta.kind, live, app.step());
        let model = pretty_model(app, t);
        let effort = t.meta.effort.clone()
            .or_else(|| model_info(app, t).and_then(|m| m.default_effort.clone()))
            .map(|e| title_case(&e)).unwrap_or_default();
        let room = (edge.saturating_sub(x) as usize / 3).max(14);
        let model = fit(&model, room.saturating_sub(4));
        let x0 = x;
        buf.set_string(x, y, mark, base.fg(if live { pal.beacon } else { hue }).add_modifier(Modifier::BOLD));
        x += 2;
        let model = fit(&model, edge.saturating_sub(x + 2) as usize);
        buf.set_string(x, y, &model, base.fg(pal.ink).add_modifier(Modifier::BOLD));
        x += model.width() as u16;
        if !effort.is_empty() && x + effort.width() as u16 + 2 < edge {
            x += 1;
            buf.set_string(x, y, &effort, base.fg(pal.dim));
            x += effort.width() as u16;
        }
        hits.push((Rect::new(x0, y, x - x0, 1), key(KeyCode::Char('p'), ctrl)));
        let wins = app.limits.get(t.meta.kind.name()).filter(|w| !w.is_empty());
        if let Some(wins) = wins.filter(|w| x as usize + 4 + 2 * w.len() < edge as usize) {
            x += 2;
            let rx = x;
            for (n, w) in wins.iter().enumerate() {
                let c = if w.used >= 0.9 { pal.ember } else if n == 0 { pal.beacon } else { pal.dim };
                buf.set_string(x, y, ring(w.used), base.fg(c));
                x += 2;
            }
            let rr = Rect::new(rx, y, x - rx - 1, 1);
            hits.push((rr, run("cost")));
            if app.pointer.is_some_and(|(px, py)| py == y && px >= rr.x && px < rr.right()) {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                let tip: Vec<String> = wins.iter().map(|w| {
                    let left = w.resets.map(|r| (r - now).max(0)).map(|s| {
                        if s >= 86400 { format!(" · resets in {}d", (s + 43200) / 86400) }
                        else if s >= 3600 { format!(" · resets in {}h {}m", s / 3600, s % 3600 / 60) }
                        else { format!(" · resets in {}m", (s + 59) / 60) }
                    }).unwrap_or_default();
                    format!("{} {:.0}% used{left}", w.label, w.used * 100.0)
                }).collect();
                // Shown in this row, in place of the actions: nothing ever covers the message line.
                hover_tip = Some(tip.join("  ·  "));
            }
        }
        x += 2;
    }
    edge = edge.saturating_sub(1);
    if let Some(tip) = hover_tip {
        buf.set_string(x, y, fit(&tip, edge.saturating_sub(x) as usize), base.fg(pal.ink));
        return hits;
    }
    // Actions: full labels if they fit, icons alone if not.
    // Labelled buttons until the row is full; the rest live behind ⋯.
    for (icon, label, hit) in left {
        let text = format!(" {icon} {label} ");
        let w = text.width() as u16;
        if x + w > edge {
            break;
        }
        buf.set_string(x, y, &text, base.fg(pal.ink));
        buf.set_string(x + 1, y, icon, base.fg(pal.dim));
        hits.push((Rect::new(x, y, w, 1), hit));
        x += w;
    }
    hits
}

/// Dim text with a soft band of light sweeping left to right, about once a second.
fn shimmer(buf: &mut Buffer, x: u16, y: u16, text: &str, step: u64, pal: &Pal) {
    let n = text.chars().count() as i64;
    let head = (step as i64 * 2) % (n + 10) - 4;
    let mut cx = x;
    for (k, ch) in text.chars().enumerate() {
        let d = (k as i64 - head).abs() as f32;
        let t = (1.0 - d / 4.0).max(0.0);
        let c = crate::theme::mix(pal.dim, pal.ink, t);
        let mut b = [0u8; 4];
        buf.set_string(cx, y, ch.encode_utf8(&mut b), Style::new().fg(c));
        cx += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1) as u16;
    }
}

/// The agent's mark: still when idle, a slow breathing cycle while it works.
fn agent_mark(kind: &crate::provider::Kind, live: bool, step: u64) -> &'static str {
    use crate::provider::Kind;
    let frames: &[&str] = match kind {
        Kind::Claude => &["✻", "✼", "✽", "✾", "✽", "✼"],
        Kind::Codex => &["◇", "◈", "◆", "◈"],
        _ => &["◦", "○", "◎", "●", "◎", "○"],
    };
    if live { frames[(step as usize) % frames.len()] } else { frames[0] }
}

/// A quarter-step pie: how full a usage window is, readable at a glance.
fn ring(used: f64) -> &'static str {
    match used {
        u if u < 0.07 => "○",
        u if u < 0.38 => "◔",
        u if u < 0.63 => "◑",
        u if u < 0.9 => "◕",
        _ => "●",
    }
}

/// The picker entry for the room's model (or the agent's default), without copying.
fn model_info<'a>(app: &'a App, t: &'a crate::app::Thread) -> Option<&'a crate::event::ModelInfo> {
    let list = if t.models.is_empty() { app.catalog.get(t.meta.kind.name())?.as_slice() } else { t.models.as_slice() };
    let id = t.meta.model.as_deref().unwrap_or("default");
    list.iter().find(|m| m.id == id)
}

/// "claude-opus-4-1" → the picker's display name if known, else "Opus 4.1".
fn pretty_model(app: &App, t: &crate::app::Thread) -> String {
    if let Some(m) = model_info(app, t) {
        // Claude's descriptions lead with the real name ("Opus 5.5 · Best for…").
        let head = m.desc.split(" · ").next().unwrap_or("");
        if head.chars().any(|c| c.is_ascii_digit()) && head.len() <= 24 {
            return head.to_string();
        }
        if !m.label.is_empty() {
            return m.label.trim_end_matches(" (recommended)").to_string();
        }
    }
    let Some(id) = t.meta.model.as_deref() else { return t.meta.kind.name().to_string() };
    let core = id.trim_start_matches("claude-").trim_start_matches("models/");
    let mut words: Vec<String> = Vec::new();
    for part in core.split(['-', '_']) {
        if part.chars().all(|c| c.is_ascii_digit()) && part.len() >= 6 { continue; }
        match words.last_mut() {
            Some(last) if part.chars().all(|c| c.is_ascii_digit()) && last.chars().last().is_some_and(|c| c.is_ascii_digit()) => {
                last.push('.');
                last.push_str(part);
            }
            _ => words.push(if part.eq_ignore_ascii_case("gpt") { "GPT".into() } else { title_case(part) }),
        }
    }
    if words.is_empty() { id.to_string() } else { words.join(" ") }
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Click targets on the approval's last line, laid out as `approval_lines` draws it.
fn approval_hits(app: &App, i: usize, x: u16, y: u16, width: u16) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    let Some(req) = app.threads.get(i).and_then(|t| t.approvals.front()) else { return hits };
    let right = x + width;
    let mut push = |x: u16, w: usize, h: Hit| {
        if x < right {
            hits.push((Rect::new(x, y, (w as u16).min(right - x), 1), h));
        }
    };
    if app.deferred && i == app.focus {
        push(x, width as usize, Hit::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)));
        return hits;
    }
    let mut cx = x + 1;
    for c in &req.choices {
        let w = c.key.to_string().width() + 2 + c.label.width() + 1;
        push(cx, w, Hit::Answer(i, c.key));
        cx = cx.saturating_add(w as u16 + 3);
    }
    push(cx, 11, Hit::Answer(i, '\u{1b}'));
    hits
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn selection_highlights_text_without_reversing_the_sky() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 1));
        let ink = Color::Rgb(0xE9, 0xE7, 0xE3);
        let ground = Color::Rgb(0x0F, 0x10, 0x11);
        buf.set_string(0, 0, "hi", Style::new().fg(ink).bg(ground));
        let sky_fg = Color::Rgb(0xE8, 0x7A, 0x32);
        let sky_bg = Color::Rgb(0x4A, 0x1C, 0x10);
        buf.cell_mut((2, 0)).unwrap().set_char('▀').set_fg(sky_fg).set_bg(sky_bg);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), std::path::PathBuf::from("/tmp"), tx, None);
        app.sel_anchor = Some((0, 0));
        app.sel_at = Some((2, 0));
        paint_selection(&mut buf, &app);
        let text = buf.cell((0, 0)).unwrap();
        assert!(!text.modifier.contains(Modifier::REVERSED));
        assert_eq!(text.symbol(), "h");
        assert_ne!(text.bg, ground);
        let sky = buf.cell((2, 0)).unwrap();
        assert!(!sky.modifier.contains(Modifier::REVERSED));
        assert_eq!(sky.symbol(), "▀");
        assert_ne!(sky.fg, sky_bg, "sky colours must not swap");
        let Color::Rgb(r, _, b) = sky.fg else { panic!("sky fg") };
        assert!(r > b, "sky stays warm, not a white reverse: {r} {b}");
    }

    #[test]
    fn reading_column_is_centred_and_capped() {
        let r = reading(Rect::new(0, 0, 200, 10));
        assert_eq!(r.gutter + r.text, 118);
        assert_eq!(r.x, 1 + (198 - 118) / 2);
        let n = reading(Rect::new(0, 0, 50, 10));
        assert_eq!(n.gutter, 0);
        assert_eq!(n.text, 46);
    }

    #[test]
    fn chat_backdrop_is_symmetric_around_text_column() {
        let pane = Rect::new(0, 0, 180, 40);
        let rd = reading(pane);
        let text_x = rd.x + rd.gutter;
        let text_end = text_x + rd.text;
        let (x0, x1) = margin_bounds(pane, rd);
        assert_eq!(text_x - x0, 3);
        assert_eq!(x1 - text_end, 3);
        let top = 1u16;
        let y = 10u16;
        for k in 1..=20u16 {
            let left = margin_alpha(top, x0, x1, text_x - k, y, 0.0, 1.0);
            let right = margin_alpha(top, x0, x1, text_end - 1 + k, y, 0.0, 1.0);
            assert!((left - right).abs() < 1e-6, "asymmetric at k={k}: {left} vs {right}");
        }
        assert!((margin_alpha(top, x0, x1, text_x - 5, y, 0.0, 1.0) - 0.34).abs() < 1e-6);
        assert!(margin_alpha(top, x0, x1, text_x - 6, y, 0.0, 1.0) > 0.34);

        let mut buf = Buffer::empty(pane);
        let pal = Pal::night();
        let scene = crate::app::ScenePaint {
            look: crate::scene::Look::default(),
            from: None,
            mix: 1.0,
            strength: 1.0,
        };
        paint_margins(&mut buf, pane, top, x0, x1, scene, &pal, 0.0);
        assert_eq!(buf[(x0, y)].symbol(), " ");
        assert_eq!(buf[(x1 - 1, y)].symbol(), " ");
    }

    #[test]
    fn verbs_come_from_the_tool_name() {
        assert_eq!(tool_verb("mcp__kiln__todo_add"), "todo add");
        assert_eq!(tool_verb("bash"), "bash");
        assert_eq!(tool_verb("kiln.agent_start"), "agent start");
        assert_eq!(tool_verb("toolsearch"), "load tool");
        let (v, shown) = tool_face("use_tool", "kiln__read");
        assert_eq!(v, "Read");
        assert!(shown.is_empty());
        let (v, shown) = tool_face("run mcp_kiln_bash", "cargo test");
        assert_eq!(v, "Bash");
        assert_eq!(shown, "cargo test");
    }

    #[test]
    fn running_bash_block_renders_live_output_tail() {
        let pal = Pal::night();
        let b = Block::Tool {
            id: "t1".into(),
            title: "Bash".into(),
            detail: "cargo test".into(),
            state: ToolState::Running,
            output: "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\n".into(),
        };
        let lines = render_block(&b, 80, &pal, pal.beacon, true);
        let text: String = lines.iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("line 7") && text.contains("line 2"), "{text}");
        assert!(!text.contains("line 1"), "should keep only last 6 lines: {text}");
    }

    #[tokio::test]
    async fn draw_pane_scrolls_to_jumped_block() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), std::path::PathBuf::from("/tmp"), tx, None);
        let blocks: Vec<Block> = (0..30)
            .map(|k| Block::Assistant(if k == 2 { "UNIQUE_NEEDLE_TARGET".into() } else { format!("message row {k}") }))
            .collect();
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Scroll Test".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        app.threads.push(crate::app::Thread::new(meta, blocks, true));
        app.welcome = false;
        app.focus = 0;
        app.jump_to_block(0, 2);

        let area = Rect::new(0, 0, 100, 12);
        let mut buf = Buffer::empty(area);
        draw_pane(&mut buf, area, &mut app, 0, true, Tabs::Chip, &Pal::night());

        assert_eq!(app.threads[0].jump_block, None);
        assert!(app.threads[0].scroll > 0);
        let rendered: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("UNIQUE_NEEDLE_TARGET"), "rendered buffer did not show jumped block:\n{rendered}");
    }

    #[tokio::test]
    async fn workspace_tabs_replace_chat_and_keep_file_previews_and_drafts() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("read me.txt");
        let image = tmp.path().join("sample.png");
        image::RgbImage::from_pixel(48, 32, image::Rgb([22, 100, 214])).save(&image).unwrap();
        let readme = format!("EXPLORER_PREVIEW{}\nLAST_PREVIEW_LINE", " word".repeat(650));
        std::fs::write(&path, readme).unwrap();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), tmp.path().to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Test room".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: tmp.path().to_path_buf(),
            branch: None,
            session: None,
            bili: false,
            effort: None,
            spend: 0.0,
            prior: 0.0,
            tokens: 6_800_000,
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
        let mut room = Thread::new(meta, vec![Block::User("Hello".into())], true);
        room.rail_seen = true;
        room.ctx = Some((20, 100));
        app.threads.push(room);
        app.welcome = false;
        app.scenery = false;
        let mut terminal = Terminal::new(TestBackend::new(114, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let composer = |app: &App| app.hits.iter().find_map(|(r, h)|
            matches!(h, Hit::Composer { room: Some(0), .. }).then_some(*r)).unwrap();
        let original = composer(&app);
        let tab = |app: &App, want| app.hits.iter().find_map(|(r, h)|
            matches!(h, Hit::WorkspaceTab(tab) if *tab == want).then_some(*r)).unwrap();
        let no_chat = |app: &App| {
            assert!(app.panes.is_empty());
            assert!(!app.hits.iter().any(|(_, h)| matches!(h, Hit::Composer { .. } | Hit::ResizePane { .. })));
        };
        let mouse_at = |r: Rect, kind| Event::Mouse(MouseEvent {
            kind, column: r.x, row: r.y, modifiers: KeyModifiers::NONE,
        });

        let files_tab = tab(&app, WorkspaceTab::Files);
        let top_actions: Vec<_> = app.hits.iter().filter_map(|(r, h)| (r.y == files_tab.y).then_some(()).and_then(|_| match h {
            Hit::Run(cmd) if matches!(cmd.as_str(), "side" | "fork" | "todo") => Some(*r),
            Hit::Key(k) if k.code == KeyCode::Char('\\') && k.modifiers == KeyModifiers::CONTROL => Some(*r),
            Hit::Type(cmd) if matches!(cmd.as_str(), "/loop " | "/goal ") => Some(*r),
            _ => None,
        })).collect();
        let usage = |app: &App| app.hits.iter().find_map(|(r, h)|
            matches!(h, Hit::Run(cmd) if cmd == "cost").then_some(*r)).unwrap();
        let counter = usage(&app);
        let text: String = (counter.x..counter.right())
            .map(|x| terminal.backend().buffer()[(x, counter.y)].symbol()).collect();
        assert_eq!(text.trim(), "6.8M tok");
        assert_eq!(counter.y, app.panes[0].0.y);
        assert_eq!(top_actions.len(), 6);
        assert!(top_actions.iter().all(|r| r.x >= files_tab.right()));
        let meta_r = app.hits.iter().find_map(|(r, h)| match h {
            Hit::Key(k) if k.code == KeyCode::Char('p') && r.y == counter.y => Some(*r),
            _ => None,
        }).unwrap();
        let auto_r = app.hits.iter().find_map(|(r, h)| match h {
            Hit::Run(c) if c == "auto" && r.y == counter.y => Some(*r),
            _ => None,
        }).unwrap();
        assert!(meta_r.right() + 2 <= auto_r.x);
        assert!(!app.hits.iter().any(|(r, h)| r.y == counter.y && matches!(h, Hit::DockNew | Hit::DockClose)));
        let changes_tab = tab(&app, WorkspaceTab::Changes);
        let mouse = |kind| Event::Mouse(MouseEvent { kind, column: changes_tab.x + 1, row: changes_tab.y, modifiers: KeyModifiers::NONE });
        app.on_event(mouse(MouseEventKind::Moved));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let cell = &terminal.backend().buffer()[(changes_tab.x + 1, changes_tab.y)];
        assert!(cell.modifier.contains(Modifier::BOLD));

        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left)));
        assert!(matches!(app.view, View::Diff { .. }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        no_chat(&app);
        let click = |app: &mut App, r: Rect| app.on_event(mouse_at(r, MouseEventKind::Down(MouseButton::Left)));
        if let View::Diff { text, .. } = &mut app.view {
            *text = "diff --git a/file.rs b/file.rs\n--- a/file.rs\n+++ b/file.rs\n@@ -1 +1 @@\n-old\n+new".into();
        }
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let changed = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::DiffFile(0)).then_some(*r)).unwrap();
        click(&mut app, changed);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        no_chat(&app);
        assert_eq!(app.diff_list.unwrap().0.x, 0);
        let close = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::DiffClosePreview).then_some(*r)).unwrap();
        assert!(close.x > 100);
        click(&mut app, close);
        assert!(matches!(app.view, View::Diff { preview: false, .. }));

        app.diff_jump = Some("file.rs".into());
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(matches!(app.view, View::Diff { preview: true, .. }));

        let files = tab(&app, WorkspaceTab::Files);
        app.input = "unsent draft".into();
        app.cursor = app.input.len();
        click(&mut app, files);
        async fn explorer_update(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::event::Msg>) -> crate::event::Msg {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let msg = rx.recv().await.expect("explorer channel");
                    if matches!(msg, crate::event::Msg::Explorer(_)) {
                        return msg;
                    }
                }
            }).await.expect("explorer reply")
        }
        app.on_msg(explorer_update(&mut rx).await);
        assert!(matches!(app.view, View::Files));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        no_chat(&app);
        let tree = app.explorer.tree_area.unwrap();
        assert_eq!(tree.width, 114);

        let row = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileEntry(p) if p == &path).then_some(*r)).unwrap();
        app.on_event(mouse_at(row, MouseEventKind::Down(MouseButton::Right)));
        assert_eq!(app.explorer.selected.as_ref(), Some(&path));
        assert_eq!(app.file_menu.as_ref().unwrap().paste_dir.as_deref(), path.parent());
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let screen = terminal.backend().buffer().content.iter().map(|cell| cell.symbol()).collect::<String>();
        for label in ["Copy file", "Copy contents", "Copy path", "Paste into folder"] {
            assert!(screen.contains(label), "{label} missing from file menu");
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        let blank = Rect::new(tree.x, tree.bottom() - 1, 1, 1);
        app.on_event(mouse_at(blank, MouseEventKind::Down(MouseButton::Right)));
        assert!(app.explorer.selected.is_none());
        assert_eq!(app.file_menu.as_ref().unwrap().paste_dir.as_deref(), path.parent());
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        click(&mut app, row);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(app.explorer.preview_area.unwrap().width > 80);
        app.on_msg(explorer_update(&mut rx).await);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let preview = app.explorer.preview_area.unwrap();
        let line: String = (preview.x..preview.right()).map(|x| terminal.backend().buffer()[(x, preview.y)].symbol()).collect();
        assert!(line.contains("EXPLORER_PREVIEW"), "{line}");
        let options = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileOptions(p) if p == &path).then_some(*r)).unwrap();
        click(&mut app, options);
        assert_eq!(app.file_menu.as_ref().unwrap().path, path);
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.file_menu.is_none());
        let rows = app.explorer.preview_layout.as_ref().unwrap().rows.len();
        assert!(rows > usize::from(preview.height));
        for _ in 0..rows.div_ceil(3) {
            app.on_event(mouse_at(preview, MouseEventKind::ScrollDown));
        }
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(app.explorer.preview_top, rows - usize::from(preview.height));
        let bottom: String = (preview.x..preview.right()).map(|x| terminal.backend().buffer()[(x, preview.bottom() - 1)].symbol()).collect();
        assert!(bottom.contains("LAST_PREVIEW_LINE"), "{bottom}");
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)));
        app.on_event(Event::Paste("pasted text".into()));
        assert_eq!(app.input, "unsent draft");
        let chat = tab(&app, WorkspaceTab::Chat);
        click(&mut app, chat);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let input = composer(&app);
        assert_eq!((input.y, input.height), (original.y, original.height));
        assert!(app.hits.iter().any(|(r, h)| r.y == input.bottom() && matches!(h, Hit::Send(0))));
        assert_eq!(app.input, "unsent draft");
        let files = tab(&app, WorkspaceTab::Files);
        click(&mut app, files);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        no_chat(&app);
        assert_eq!(app.explorer.preview_path.as_deref(), Some(path.as_path()));
        assert_eq!(app.explorer.preview_top, rows - usize::from(preview.height));

        let image_row = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileEntry(p) if p == &image).then_some(*r)).unwrap();
        click(&mut app, image_row);
        app.on_msg(explorer_update(&mut rx).await);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(matches!(app.explorer.preview, Some(Ok(crate::explorer::Preview::Image(_)))));
        let preview = app.explorer.preview_area.unwrap();
        let frame = terminal.backend().buffer();
        let backdrop = frame[(preview.x, preview.y)].bg;
        assert!((preview.x..preview.right()).any(|x| {
            let cell = &frame[(x, preview.y)];
            cell.bg != backdrop || cell.symbol().starts_with('\u{10EEEE}')
        }), "image should draw pixels inside Files");

        let close = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileClosePreview).then_some(*r)).unwrap();
        click(&mut app, close);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(app.explorer.preview_area.is_none());
        let changes = tab(&app, WorkspaceTab::Changes);
        click(&mut app, changes);
        assert!(matches!(app.view, View::Diff { preview: true, .. }));
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert_eq!(app.input, "unsent draft");

        app.side_hidden = true;
        let mut narrow = Terminal::new(TestBackend::new(30, 12)).unwrap();
        narrow.draw(|f| draw(f, &mut app)).unwrap();
        let tabs = WorkspaceTab::ALL.map(|kind| tab(&app, kind));
        assert!(tabs.iter().all(|r| r.y == 0 && r.x >= 4 && r.right() <= 30));
        assert!(tabs.windows(2).all(|pair| pair[0].right() <= pair[1].x));
        click(&mut app, tabs[0]);
        narrow.draw(|f| draw(f, &mut app)).unwrap();
        assert!(matches!(app.view, View::Chat));
    }

    #[test]
    fn file_preview_wraps_prose_by_words_and_keeps_source_line_numbers() {
        let pal = Pal::night();
        let layout = file_preview_layout("alpha beta gamma delta\n\n終わり", "md", 18, &pal);
        let lines: Vec<_> = layout.rows.iter().map(|row| row.line.to_string()).collect();
        assert_eq!(lines, ["  1 alpha beta ", "    gamma delta", "  2 ", "  3 終わり"]);
        assert!(layout.rows.iter().all(|row| row.line.width() <= usize::from(layout.width)));

        let unicode = "界e\u{0301}界e\u{0301}";
        let rows: Vec<_> = preview_wrap(unicode, 3).into_iter().map(|range| &unicode[range]).collect();
        assert_eq!(rows, ["界e\u{0301}", "界e\u{0301}"]);
    }

    #[tokio::test]
    async fn files_tab_plays_mp4_in_high_quality_pixels_without_characters() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let _ = crate::pic::take_pending();
        if !crate::pic::kitty() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mp4 = dir.path().join("demo.mp4");
        let built = std::process::Command::new("ffmpeg")
            .args(["-y", "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=24:d=1.0", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !built {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Test room".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        app.threads.push(Thread::new(meta, vec![], true));
        app.welcome = false;
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let files_tab = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::Files)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: files_tab.x, row: files_tab.y, modifiers: KeyModifiers::NONE }));
        while let Ok(msg) = rx.try_recv() {
            app.on_msg(msg);
        }
        if !matches!(app.explorer.folders.get(&app.explorer.root), Some(Some(_))) {
            loop {
                let msg = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
                let done = matches!(msg, crate::event::Msg::Explorer(_));
                app.on_msg(msg);
                if done {
                    break;
                }
            }
        }
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let row = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileEntry(p) if p == &mp4).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: row.x, row: row.y, modifiers: KeyModifiers::NONE }));
        loop {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            let done = matches!(msg, crate::event::Msg::Explorer(_));
            app.on_msg(msg);
            if done {
                break;
            }
        }
        assert!(matches!(app.explorer.preview, Some(Ok(crate::explorer::Preview::Video(_)))));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            if app.explorer.video_mut().is_some_and(|p| p.frame.is_some()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(app.explorer.video_mut().is_some_and(|p| p.frame.is_some()), "expected decoded PNG video frame");
        assert!(app.art_moving());
        let pending = String::from_utf8_lossy(&crate::pic::take_pending()).into_owned();
        assert!(pending.contains("a=T,U=1,f=100,"), "expected direct PNG Kitty graphics command: {pending}");

        let preview = app.explorer.preview_area.unwrap();
        let buf = terminal.backend().buffer();
        let mut has_kitty_cells = false;
        let mut has_block_chars = false;
        for y in preview.y..preview.bottom() {
            for x in preview.x..preview.right() {
                let sym = buf[(x, y)].symbol();
                if sym.starts_with('\u{10EEEE}') {
                    has_kitty_cells = true;
                }
                if sym == "▀" {
                    has_block_chars = true;
                }
            }
        }
        assert!(has_kitty_cells, "expected Kitty pixel cells in Files video preview");
        assert!(!has_block_chars, "video preview must not render block characters");

        let bar_y = preview.bottom() - 1;
        let bar_line: String = (preview.x..preview.right()).map(|x| buf[(x, bar_y)].symbol()).collect();
        assert!(bar_line.contains("1280×720"), "{bar_line}");
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::FileVideoSeek { .. })));

        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)));
        assert!(app.explorer.video_mut().unwrap().paused);
        assert!(!app.art_moving());
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)));
        assert!(!app.explorer.video_mut().unwrap().paused);
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)));
        assert!(app.explorer.video_mut().unwrap().looping);
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.explorer.preview_path.is_none());
        let _ = crate::pic::take_pending();
    }

    #[tokio::test]
    async fn slash_video_opens_big_high_fps_popup_without_characters() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let _ = crate::pic::take_pending();
        if !crate::pic::kitty() {
            return;
        }
        let launch = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("media")).unwrap();
        let mp4 = repo.path().join("media/highfps.mp4");
        let built = std::process::Command::new("ffmpeg")
            .args(["-y", "-f", "lavfi", "-i", "testsrc2=s=1280x720:r=60:d=0.6", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&mp4)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !built {
            return;
        }

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), launch.path().to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Repo room".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: repo.path().to_path_buf(),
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
        app.threads.push(Thread::new(meta, vec![], true));
        app.welcome = false;
        app.input = "/video media/highfps.mp4".into();
        app.cursor = app.input.len();
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        let play = app.video.as_ref().expect("popup video open");
        assert_eq!(play.dims, Some((1280, 720)));
        assert_eq!(play.fps, 60.0);

        let mut terminal = Terminal::new(TestBackend::new(160, 46)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            if app.video.as_ref().is_some_and(|p| p.frame.is_some()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(16)).await;
        }
        assert!(app.video.as_ref().is_some_and(|p| p.frame.is_some()), "expected decoded 60fps PNG frame");
        assert!(app.art_moving());
        let pending = String::from_utf8_lossy(&crate::pic::take_pending()).into_owned();
        assert!(pending.contains("a=T,U=1,f=100,"), "{pending}");

        let area = app.video_area.expect("popup video area");
        assert!(area.width > 120, "expected large video popup, got width {}", area.width);
        assert!(area.height > 30, "expected tall video popup, got height {}", area.height);
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(area.x, area.y)].symbol(), "╭");
        let header_line: String = (area.x..area.right()).map(|x| buf[(x, area.y + 1)].symbol()).collect();
        assert!(header_line.contains("1280×720"), "{header_line}");
        assert!(header_line.contains("60fps"), "{header_line}");

        let mut has_kitty_cells = false;
        let mut has_block_chars = false;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let sym = buf[(x, y)].symbol();
                if sym.starts_with('\u{10EEEE}') {
                    has_kitty_cells = true;
                }
                if sym == "▀" {
                    has_block_chars = true;
                }
            }
        }
        assert!(has_kitty_cells, "expected Kitty pixel cells in video popup");
        assert!(!has_block_chars, "video popup must not render block characters");

        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE)));
        assert!(app.video.as_ref().unwrap().paused);
        assert!(!app.art_moving());
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE)));
        assert!(app.video.as_ref().unwrap().looping);

        let close_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::CloseVideo).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: close_btn.x, row: close_btn.y, modifiers: KeyModifiers::NONE }));
        assert!(app.video.is_none());
        let _ = crate::pic::take_pending();
    }

    #[test]
    fn file_preview_wraps_code_without_losing_indentation_or_highlighting() {
        let pal = Pal::night();
        let src = "\tlet data = \"abcdefghijklmnopqrstuvwxyz\";";
        let layout = file_preview_layout(src, "rs", 18, &pal);
        let reconstructed: String = layout.rows.iter().flat_map(|row| row.line.spans.iter().skip(1))
            .map(|span| span.content.as_ref()).collect();
        assert_eq!(reconstructed, workspace_line(src));
        assert!(layout.rows.iter().all(|row| row.line.width() <= usize::from(layout.width)));
        assert!(layout.rows.iter().skip(1).all(|row| row.line.spans[0].content == "    "));
        assert!(layout.rows.iter().filter(|row| row.line.spans.iter().any(|span| span.style.fg == Some(pal.syn.string))).count() > 1);
    }

    #[test]
    fn image_chips_wrap_and_only_the_remove_buttons_are_clickable() {
        let paths = vec!["/tmp/Clipboard image 1.png".into(), "/tmp/Clipboard image 2.png".into()];
        let area = Rect::new(10, 2, 30, 2);
        let mut buf = Buffer::empty(area);
        let chips = attachment_chips(&paths, area.width, area.height);
        let hits = draw_attach(&mut buf, area, &chips, paths.len(), &Pal::night());
        assert!(matches!(hits.as_slice(), [(first, Hit::Unattach(0)), (second, Hit::Unattach(1))]
            if first.y == 2 && second.y == 3 && first.width == 3 && second.right() <= area.right()));
    }

    #[tokio::test]
    async fn changes_list_opens_a_clean_preview_on_demand_and_collapses_back() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("."), tx, None);
        app.welcome = false;
        let diff = "\
diff --git a/foo.rs b/foo.rs
index 111..222 100644
--- a/foo.rs
+++ b/foo.rs
@@ -1,2 +1,3 @@
 a
+b
 c
diff --git a/bar.rs b/bar.rs
new file mode 100644
--- /dev/null
+++ b/bar.rs
@@ -0,0 +1 @@
+SECOND_FILE_ONLY";
        app.view = View::Diff {
            tid: 1,
            text: diff.into(),
            scroll: 0,
            cache: None,
            mode: crate::app::DiffMode::Unstaged,
            sel: 0,
            preview: false,
            confirm: false,
            nav: false,
        };
        let area = Rect::new(0, 0, 51, 16);
        let render = |app: &mut App, area| {
            app.hits.clear();
            app.diff_list = None;
            let mut buf = Buffer::empty(area);
            draw_diff(&mut buf, area, app, &pal);
            buf.content().iter().map(|c| c.symbol()).collect::<String>()
        };
        let click = |app: &mut App, r: Rect| app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left), column: r.x, row: r.y, modifiers: KeyModifiers::NONE,
        }));

        let before = render(&mut app, area);
        assert!(before.contains("foo.rs") && before.contains("bar.rs"));
        assert!(!before.contains("SECOND_FILE_ONLY") && !before.contains("Line 1"));
        assert!(!app.hits.iter().any(|(_, h)| matches!(h, Hit::DiffSel(_))));
        let file = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::DiffFile(2)).then_some(*r)).unwrap();
        let stage = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::DiffIndex { mode: crate::app::DiffMode::Unstaged, path, .. } if path == "bar.rs").then_some(*r)).unwrap();
        assert_eq!((stage.x, stage.y), (file.right(), file.y));
        click(&mut app, file);
        assert!(matches!(app.view, View::Diff { sel: 2, preview: true, .. }));

        let after = render(&mut app, area);
        assert!(after.contains("SECOND_FILE_ONLY") && after.contains("Line 1"));
        assert!(!after.contains("foo.rs") && !after.contains("/dev/null"));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::DiffSel(3))));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::DiffStage)));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::DiffDiscard)));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::DiffQuote)));

        let wide = render(&mut app, Rect::new(0, 0, 100, 16));
        assert!(wide.contains("SECOND_FILE_ONLY") && wide.contains("foo.rs"));
        let close = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::DiffClosePreview).then_some(*r)).unwrap();
        click(&mut app, close);
        assert!(matches!(app.view, View::Diff { preview: false, .. }));
        assert!(!render(&mut app, area).contains("SECOND_FILE_ONLY"));
    }

    #[tokio::test]
    async fn changes_preview_wraps_long_lines_and_keeps_hunk_hits_and_scroll() {
        use crossterm::event::{Event, KeyCode, KeyEvent};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("."), tx, None);
        app.welcome = false;
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 111..222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,2 +1,3 @@ fn very_long_hunk_context_header_name_that_should_also_wrap()
 pub fn existing() {}
+    let value = \"this long added line in the changes tab should wrap cleanly to END_OF_WRAPPED_LINE\";
 pub fn after() {}
@@ -20,1 +21,2 @@
 pub fn second_hunk_start() {}
+    let second = \"SECOND_HUNK_LINE_TAIL\";";
        app.view = View::Diff {
            tid: 1,
            text: diff.into(),
            scroll: 0,
            cache: None,
            mode: crate::app::DiffMode::Unstaged,
            sel: 1,
            preview: true,
            confirm: false,
            nav: false,
        };
        let area = Rect::new(0, 0, 54, 14);
        let render = |app: &mut App| {
            app.hits.clear();
            app.diff_list = None;
            let mut buf = Buffer::empty(area);
            draw_diff(&mut buf, area, app, &pal);
            (0..area.height).map(|y| {
                (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>()
            }).collect::<Vec<_>>()
        };

        let rows = render(&mut app);
        let body_text = rows[4..].join("\n");
        assert!(!body_text.contains('…'), "changes diff should wrap instead of truncating:\n{body_text}");
        assert!(body_text.contains("END_OF_WRAPPED_LINE"), "wrapped tail missing:\n{body_text}");
        let hunk1_hits = app.hits.iter().filter(|(_, h)| matches!(h, Hit::DiffSel(1))).count();
        assert!(hunk1_hits >= 5, "expected wrapped rows of hunk 1 to carry Hit::DiffSel(1), got {hunk1_hits}");

        app.on_event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert!(matches!(app.view, View::Diff { sel: 2, .. }));
        let scrolled = render(&mut app).join("\n");
        assert!(scrolled.contains("Line 21") && scrolled.contains("second_hunk_start"), "stepping to hunk 2 should scroll it into view:\n{scrolled}");
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::DiffSel(2))));
    }

    #[tokio::test]
    async fn draw_launcher_and_pane_show_evolve_badge_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::at(dir.path().join("ui_evolve.db")).unwrap();
        let proj = crate::todo::project_of(dir.path());
        let key = format!("agy:{proj}");
        store
            .adopt_harness(
                &key,
                0,
                &crate::store::HarnessBundle { instructions: "Use tests".into(), ..Default::default() },
                "init",
                "compare",
            )
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), dir.path().to_path_buf(), tx, Some(store));
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Evolve UI".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        app.threads.push(crate::app::Thread::new(meta, Vec::new(), true));
        app.welcome = false;
        app.focus = 0;
        app.dock_details = true;

        let area = Rect::new(0, 0, 80, 24);
        let mut buf = Buffer::empty(area);
        let hits = draw_launcher(&mut buf, area, &app, 0, &pal);
        let rendered: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Learns · harness v1"), "{rendered}");
        assert!(!hits.iter().any(|(_, h)| matches!(h, Hit::Run(c) if c.starts_with("evolve"))));
    }

    #[tokio::test]
    async fn draw_side_orders_by_updated_timestamp_and_renders_elapsed_age() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("kiln.db");
        let now = crate::app::unix_now();
        let mk = |id: u64, title: &str| crate::app::ThreadMeta {
            id,
            title: title.into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        {
            let mut s = crate::store::Store::at(db.clone()).unwrap();
            s.save_at(&mk(1, "Older room"), &[], None, now.saturating_sub(2 * 86_400 + 60)).unwrap();
            s.save_at(&mk(2, "Latest room"), &[], None, now.saturating_sub(125)).unwrap();
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, Some(crate::store::Store::at(db).unwrap()));
        let area = Rect::new(0, 0, 32, 20);
        let mut buf = Buffer::empty(area);
        draw_side(&mut buf, area, &mut app, &Pal::night());
        let rendered: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let latest_pos = rendered.find("Latest room").expect("Latest room rendered");
        let older_pos = rendered.find("Older room").expect("Older room rendered");
        assert!(latest_pos < older_pos, "Latest room should appear above Older room:\n{rendered}");
        assert!(rendered.contains("2m"), "expected 2m clock:\n{rendered}");
        assert!(rendered.contains("2d"), "expected 2d clock:\n{rendered}");

        let pal = Pal::night();
        let snapshot = |app: &mut App, height| {
            let area = Rect::new(0, 0, 32, height);
            let mut buf = Buffer::empty(area);
            app.hits.clear();
            app.rooms.clear();
            draw_side(&mut buf, area, app, &pal);
            (0..area.height)
                .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        app.folders.push(crate::store::Folder { id: 1, name: "Final project".into(), cwd: None, collapsed: false });
        app.threads[0].meta.folder = Some(1);
        app.threads[1].meta.folder = Some(1);
        let open = snapshot(&mut app, 20);
        assert!(open.find("Final project").unwrap() < open.find("Latest room").unwrap());
        assert!(open.find("Latest room").unwrap() < open.find("Older room").unwrap());
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::Folders(Folders::Agents(1)))));
        app.folders[0].collapsed = true;
        let closed = snapshot(&mut app, 20);
        assert!(closed.contains("▸ Final project"));
        assert!(!closed.contains("Latest room") && !closed.contains("Older room"));

        app.threads[0].approvals.push_back(crate::event::ApprovalReq {
            token: serde_json::Value::Null, title: "Review this".into(), detail: String::new(), choices: vec![], allow: None,
        });
        let pending = snapshot(&mut app, 20);
        assert!(pending.find("Needs you").unwrap() < pending.find("Older room").unwrap());
        assert!(pending.find("Older room").unwrap() < pending.find("Final project").unwrap());
        assert!(!pending.contains("Latest room"));

        for id in 2..=10 {
            app.folders.push(crate::store::Folder { id, name: format!("Folder {id}"), cwd: None, collapsed: false });
        }
        assert!(!snapshot(&mut app, 20).contains("Folder 10"));
        let list = app.side_list.unwrap();
        for _ in 0..6 {
            app.on_event(crossterm::event::Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::ScrollDown,
                column: list.x + 1, row: list.y + 1, modifiers: KeyModifiers::NONE,
            }));
        }
        assert!(snapshot(&mut app, 20).contains("Folder 10"));
    }

    #[test]
    fn live_tool_runs_fold_earlier_steps_and_collapse_consecutive_duplicates() {
        let pal = Pal::night();
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Tools".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        let ok = |id: &str, title: &str, detail: &str| Block::Tool {
            id: id.into(),
            title: title.into(),
            detail: detail.into(),
            state: ToolState::Ok,
            output: String::new(),
        };
        let mut blocks = vec![
            Block::User("fix it".into()),
            Block::Tool {
                id: "b0".into(),
                title: "Bash".into(),
                detail: "git status".into(),
                state: ToolState::Ok,
                output: "?? src/new.rs\n".into(),
            },
            ok("r1", "Read", "src/app.rs"),
            ok("r2", "Read", "src/app.rs"),
            ok("r3", "Read", "src/ui.rs"),
            ok("g1", "Grep", "src"),
        ];
        for k in 0..5 {
            blocks.push(ok(&format!("e{k}"), "Edit", "src/app.rs"));
        }
        let mut t = Thread::new(meta, blocks, true);
        t.busy = true;

        let plan = fold_plan(&t);
        assert!(matches!(&plan[1], Fold::Head { n: 4, open: false, .. }));
        assert!(matches!(&plan[2], Fold::Hide));
        assert!(matches!(&plan[3], Fold::Hide));
        assert!(matches!(&plan[4], Fold::Hide));
        assert!(matches!(&plan[5], Fold::Show));
        assert!(matches!(&plan[6], Fold::Repeat(5)));
        for p in &plan[7..11] {
            assert!(matches!(p, Fold::Hide));
        }

        let head_line = render_fold(&t.blocks[1], &plan[1], 80, &pal, pal.beacon, true)[0].to_string();
        assert!(head_line.contains("4 steps"), "{head_line}");
        let edit_line = render_fold(&t.blocks[6], &plan[6], 80, &pal, pal.beacon, true)[0].to_string();
        assert!(edit_line.contains("Edit") && edit_line.contains("src/app.rs") && edit_line.contains("×5"), "{edit_line}");

        t.open.insert(1);
        let opened = fold_plan(&t);
        assert!(matches!(&opened[1], Fold::Head { n: 4, open: true, repeat: 1, .. }));
        assert!(matches!(&opened[2], Fold::Repeat(2)));
        assert!(matches!(&opened[3], Fold::Hide));
        assert!(matches!(&opened[4], Fold::Show));
        let open_read = render_fold(&t.blocks[2], &opened[2], 80, &pal, pal.beacon, true)[0].to_string();
        assert!(open_read.contains("Read") && open_read.contains("src/app.rs") && open_read.contains("×2"), "{open_read}");

        t.blocks.push(Block::Tool {
            id: "b1".into(),
            title: "Bash".into(),
            detail: "cargo test".into(),
            state: ToolState::Running,
            output: String::new(),
        });
        let with_running = fold_plan(&t);
        assert!(matches!(&with_running[11], Fold::Show));

        t.busy = false;
        if let Block::Tool { state, .. } = &mut t.blocks[11] {
            *state = ToolState::Ok;
        }
        t.open.clear();
        let finished = fold_plan(&t);
        assert!(matches!(&finished[1], Fold::Head { n: 11, open: false, .. }));
        for p in &finished[2..12] {
            assert!(matches!(p, Fold::Hide));
        }
    }

    #[test]
    fn bash_with_output_and_failed_tools_do_not_merge() {
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "NoMerge".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        let blocks = vec![
            Block::Tool {
                id: "1".into(),
                title: "Bash".into(),
                detail: "ls".into(),
                state: ToolState::Ok,
                output: "a.rs\n".into(),
            },
            Block::Tool {
                id: "2".into(),
                title: "Bash".into(),
                detail: "ls".into(),
                state: ToolState::Ok,
                output: "b.rs\n".into(),
            },
            Block::Tool {
                id: "3".into(),
                title: "Edit".into(),
                detail: "src/app.rs".into(),
                state: ToolState::Failed,
                output: "err".into(),
            },
            Block::Tool {
                id: "4".into(),
                title: "Edit".into(),
                detail: "src/app.rs".into(),
                state: ToolState::Failed,
                output: "err".into(),
            },
        ];
        let mut t = Thread::new(meta, blocks, true);
        t.open_all = true;
        let plan = fold_plan(&t);
        assert!(matches!(&plan[0], Fold::Head { open: true, repeat: 1, .. }));
        assert!(matches!(&plan[1], Fold::Show));
        assert!(matches!(&plan[2], Fold::Show));
        assert!(matches!(&plan[3], Fold::Show));
    }

    fn tool_room(blocks: Vec<Block>, busy: bool) -> Thread {
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Work".into(),
            kind: crate::provider::Kind::Claude,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        let mut t = Thread::new(meta, blocks, true);
        t.busy = busy;
        t
    }

    fn tool(id: &str, title: &str, detail: &str) -> Block {
        Block::Tool {
            id: id.into(),
            title: title.into(),
            detail: detail.into(),
            state: ToolState::Ok,
            output: "ok".into(),
        }
    }

    fn painted(t: &Thread, plan: &[Fold]) -> String {
        let pal = Pal::night();
        plan.iter().enumerate().filter_map(|(i, f)| {
            let lines = render_fold(&t.blocks[i], f, 80, &pal, pal.beacon, true);
            if lines.is_empty() { None } else { Some(lines.into_iter().map(|l| l.to_string()).collect::<Vec<_>>().join("\n")) }
        }).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn permission_lines_fold_into_one_step_line() {
        let allow = |name: &str| Block::Notice(format!("auto-allowed · cursor wants to {name} · {name}"));
        let blocks = vec![
            Block::User("fix the updater".into()),
            Block::Thinking("check the brew path".into()),
            tool("1", "use_tool", "kiln__edit"),
            allow("kiln__edit"),
            tool("2", "use_tool", "kiln__edit"),
            allow("kiln__edit"),
            Block::Thinking("then the tests".into()),
            tool("3", "use_tool", "kiln__bash"),
            allow("kiln__bash"),
            Block::Assistant("it restarts the linked binary".into()),
        ];
        let t = tool_room(blocks, false);
        let plan = fold_plan(&t);
        assert!(matches!(&plan[2], Fold::Head { n: 3, open: false, .. }), "{:?}", plan.iter().map(|f| f.sig()).collect::<Vec<_>>());
        assert!(matches!(&plan[1], Fold::Hide));
        assert!(matches!(&plan[3], Fold::Hide));
        assert!(matches!(&plan[5], Fold::Hide));
        assert!(matches!(&plan[6], Fold::Hide));
        let text = painted(&t, &plan);
        assert!(text.contains("3 steps"), "{text}");
        assert!(text.contains("Edit"), "{text}");
        assert!(!text.contains("wants to"), "{text}");
        assert!(!text.contains("use_tool"), "{text}");
        assert!(text.contains("it restarts the linked binary"), "{text}");

        let mut t = t;
        t.open.insert(2);
        let opened = fold_plan(&t);
        assert!(matches!(&opened[2], Fold::Head { n: 3, open: true, .. }));
        assert!(matches!(&opened[3], Fold::Hide), "the allow line stays out of the way");
        assert!(matches!(&opened[1], Fold::Think { .. }));
        let open_text = painted(&t, &opened);
        assert!(!open_text.contains("wants to"), "{open_text}");
        assert!(open_text.contains("check the brew path"), "{open_text}");
    }

    #[test]
    fn one_tool_hides_its_allow_line_and_a_lone_allow_stays() {
        let blocks = vec![
            tool("1", "use_tool", "kiln__read"),
            Block::Notice("auto-allowed · cursor wants to kiln__read · kiln__read".into()),
            Block::Assistant("done".into()),
            Block::Notice("auto-allowed · cursor wants to write `/tmp/note`".into()),
        ];
        let t = tool_room(blocks, false);
        let plan = fold_plan(&t);
        assert!(matches!(&plan[0], Fold::Show));
        assert!(matches!(&plan[1], Fold::Hide));
        assert!(matches!(&plan[3], Fold::Show));
        let text = painted(&t, &plan);
        assert!(text.contains("Read"), "{text}");
        assert!(!text.contains("kiln__read"), "{text}");
        assert!(text.contains("wants to write"), "{text}");
    }

    #[tokio::test]
    async fn composer_text_starts_at_left_of_text_box() {
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal, std::path::PathBuf::from("/tmp"), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Composer".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        app.threads.push(Thread::new(meta, vec![Block::User("Hi".into())], true));
        app.welcome = false;
        app.scenery = false;
        app.side_hidden = true;
        app.input = "hello".into();
        app.cursor = 5;

        let mut terminal = Terminal::new(TestBackend::new(114, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let (box_r, text_x) = app.hits.iter().find_map(|(r, h)| match h {
            Hit::Composer { room: Some(0), x, .. } => Some((*r, *x)),
            _ => None,
        }).unwrap();
        assert_eq!(text_x, box_r.x + 4);
        let buf = terminal.backend().buffer();
        assert_eq!(buf[(box_r.x + 2, box_r.y)].symbol(), "›");
        assert_eq!(buf[(box_r.x + 4, box_r.y)].symbol(), "h");
        let you_row = (0..box_r.y).find(|&y| {
            let line: String = (0..114).map(|x| buf[(x, y)].symbol()).collect();
            line.contains("you") && line.contains("Hi")
        }).expect("user turn row");
        let you_x = (0..114).find(|&x| buf[(x, you_row)].symbol() == "y").unwrap();
        assert!(you_x < box_r.x, "gutter label should sit left of textbox: {you_x} vs {}", box_r.x);
        assert_eq!(buf[(box_r.x, you_row)].symbol(), " ");
        assert_eq!(buf[(box_r.x + 2, you_row)].symbol(), "H");
        assert_eq!(buf[(box_r.right() - 1, you_row - 1)].symbol(), "▄");
    }

    #[tokio::test]
    async fn foldered_chats_stay_in_folder_while_working_and_after_finishing() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("/tmp"), tx, None);
        app.folders.push(crate::store::Folder { id: 1, name: "kiln".into(), cwd: None, collapsed: false });
        let mk = |id: u64, title: &str, folder: Option<i64>, updated: u64| {
            let meta = crate::app::ThreadMeta {
                id,
                title: title.into(),
                kind: crate::provider::Kind::Agy,
                model: None,
                cwd: std::path::PathBuf::from("/tmp"),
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
                folder,
                octopus: Default::default(),
            };
            let mut t = Thread::new(meta, Vec::new(), true);
            t.updated = updated;
            t
        };
        app.threads.push(mk(1, "Folder active", Some(1), 200));
        app.threads.push(mk(2, "Folder unread", Some(1), 150));
        app.threads.push(mk(3, "Loose busy", None, 100));
        app.threads[0].busy = true;
        app.threads[1].unread = true;
        app.threads[2].busy = true;

        let snapshot = |app: &mut App| {
            let area = Rect::new(0, 0, 34, 24);
            let mut buf = Buffer::empty(area);
            app.hits.clear();
            app.rooms.clear();
            draw_side(&mut buf, area, app, &pal);
            (0..area.height)
                .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };

        let busy_view = snapshot(&mut app);
        let in_prog = busy_view.find("In progress").unwrap();
        let conv = busy_view.find("Conversations").unwrap();
        let folder = busy_view.find("▾ kiln").unwrap();
        let loose = busy_view.find("Loose busy").unwrap();
        let f_active = busy_view.find("Folder active").unwrap();
        let f_unread = busy_view.find("Folder unread").unwrap();
        assert!(in_prog < loose && loose < conv);
        assert!(conv < folder && folder < f_active && f_active < f_unread);
        assert_eq!(app.side_order, vec![2, 0, 1]);

        app.threads[0].busy = false;
        app.threads[0].updated = 210;
        let done_view = snapshot(&mut app);
        let folder_after = done_view.find("▾ kiln").unwrap();
        let f_active_after = done_view.find("Folder active").unwrap();
        assert!(folder_after < f_active_after);
        assert_eq!(app.side_order, vec![2, 0, 1]);

        app.threads[0].busy = true;
        app.folders[0].collapsed = true;
        let collapsed_view = snapshot(&mut app);
        assert!(collapsed_view.contains("▸ kiln"));
        assert!(collapsed_view.contains("● 1"));

        app.folders[0].collapsed = false;
        app.focus = 1;
        let area = Rect::new(0, 0, 34, 24);
        let mut buf = Buffer::empty(area);
        app.rooms.clear();
        draw_side(&mut buf, area, &mut app, &pal);
        let focused_rr = app.rooms.iter().find_map(|&(rr, idx)| (idx == 1).then_some(rr)).unwrap();
        let other_rr = app.rooms.iter().find_map(|&(rr, idx)| (idx == 0).then_some(rr)).unwrap();
        let expected_bg = mix(pal.wall, pal.haze, 0.55);
        assert_eq!(buf[(focused_rr.x, focused_rr.y)].symbol(), "▌");
        assert_eq!(buf[(focused_rr.x, focused_rr.y + 1)].symbol(), "▌");
        assert_eq!(buf[(focused_rr.x + 2, focused_rr.y)].bg, expected_bg);
        assert_ne!(buf[(other_rr.x, other_rr.y)].symbol(), "▌");
        assert_ne!(buf[(other_rr.x + 2, other_rr.y)].bg, expected_bg);
    }

    #[tokio::test]
    async fn drag_selection_stays_within_chat_code_and_file_preview_without_spilling() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("notes.rs");
        std::fs::write(&file, "let alpha = 1;\nlet beta = 2;\nlet gamma = 3;\n").unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), tmp.path().to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Chat room".into(),
            kind: crate::provider::Kind::Claude,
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
        };
        let mut room = Thread::new(
            meta,
            vec![Block::Assistant("Here is code:\n\n```rust\nlet first_value = 10;\nlet second_value = 20;\n```".into())],
            true,
        );
        room.rail_seen = true;
        app.threads.push(room);
        app.welcome = false;
        app.scenery = false;

        let mut terminal = Terminal::new(TestBackend::new(160, 24)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let mouse = |kind, (column, row)| Event::Mouse(MouseEvent {
            kind, column, row, modifiers: KeyModifiers::NONE,
        });
        let find_text = |screen: &[String], needle: &str| -> (u16, u16) {
            for (y, row) in screen.iter().enumerate() {
                if let Some(byte) = row.find(needle) {
                    let col = row[..byte].chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum::<usize>() as u16;
                    return (col, y as u16);
                }
            }
            panic!("missing {needle:?} in screen");
        };

        let (x1, y1) = find_text(&app.screen, "value = 10;");
        let (x2, y2) = find_text(&app.screen, "second");
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), (x1, y1)));
        assert!(app.flash.is_none());
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), (x2 + 5, y2)));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let bounds = app.sel_bounds.unwrap();
        let plate_ink = if crate::theme::truecolor() {
            Color::Rgb(0xF3, 0xE6, 0xD4)
        } else {
            Color::Indexed(crate::theme::to_256(0xF3, 0xE6, 0xD4))
        };
        assert!(!buf[(0, y1)].modifier.contains(Modifier::REVERSED));
        assert!(!(buf[(0, y1)].fg == plate_ink && buf[(0, y1)].bg == buf[(x1, y1)].bg));
        assert!(!buf[(bounds.x.saturating_sub(1), y2)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(bounds.right(), y1)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(x1, y1)].modifier.contains(Modifier::REVERSED));
        assert_eq!(buf[(x1, y1)].fg, plate_ink);
        assert!(!buf[(x2, y2)].modifier.contains(Modifier::REVERSED));
        assert_eq!(buf[(x2, y2)].fg, plate_ink);
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), (x2 + 5, y2)));
        let copied = crate::app::selection_text(&app.screen, app.sel_anchor.unwrap(), app.sel_at.unwrap(), app.sel_bounds);
        assert!(copied.starts_with("value = 10;"), "{copied:?}");
        assert!(copied.ends_with("let second"), "{copied:?}");
        assert!(!copied.contains("Chat room"));
        assert!(!copied.contains("notes.rs"));
        assert!(app.flash.as_ref().is_some_and(|(s, _)| !s.starts_with("copied code block")));

        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), (x1, y1)));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), (x1, y1)));
        assert!(app.flash.as_ref().is_some_and(|(s, _)| s == "copied code block (2 lines)"));

        let files_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::Files)).then_some(*r)).unwrap();
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), (files_btn.x, files_btn.y)));
        async fn next_explorer(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::event::Msg>) -> crate::event::Msg {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let m = rx.recv().await.unwrap();
                    if matches!(m, crate::event::Msg::Explorer(_)) {
                        break m;
                    }
                }
            }).await.unwrap()
        }
        app.on_msg(next_explorer(&mut rx).await);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let file_row = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileEntry(p) if p == &file).then_some(*r)).unwrap();
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), (file_row.x, file_row.y)));
        app.on_msg(next_explorer(&mut rx).await);
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let (fx1, fy1) = find_text(&app.screen, "alpha = 1;");
        let (fx2, fy2) = find_text(&app.screen, "beta");
        app.on_event(mouse(MouseEventKind::Down(MouseButton::Left), (fx1, fy1)));
        app.on_event(mouse(MouseEventKind::Drag(MouseButton::Left), (fx2 + 3, fy2)));
        app.on_event(mouse(MouseEventKind::Up(MouseButton::Left), (fx2 + 3, fy2)));
        let file_copied = crate::app::selection_text(&app.screen, app.sel_anchor.unwrap(), app.sel_at.unwrap(), app.sel_bounds);
        assert_eq!(file_copied, "alpha = 1;\nlet beta");
    }

    #[tokio::test]
    async fn drag_selection_with_scenery_has_uniform_colors_and_clean_spaces() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("/tmp"), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Scenery".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        let blocks = vec![
            Block::User("hi".into()),
            Block::Assistant("1. Check `pal.wall` in prose and `draw_side` here.".into()),
        ];
        app.threads.push(Thread::new(meta, blocks, true));
        app.welcome = false;
        app.scenery = true;
        app.side_hidden = true;

        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let col_of = |row: &str, needle: &str| -> u16 {
            let byte = row.find(needle).unwrap();
            row[..byte].chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum::<usize>() as u16
        };
        let row_y = app.screen.iter().position(|r| r.contains("Check")).unwrap() as u16;
        let x1 = col_of(&app.screen[row_y as usize], "1.");
        let x2 = col_of(&app.screen[row_y as usize], "here.") + 4;

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x1,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: x2,
            row: row_y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let plate_ink = if crate::theme::truecolor() {
            Color::Rgb(0xF3, 0xE6, 0xD4)
        } else {
            Color::Indexed(crate::theme::to_256(0xF3, 0xE6, 0xD4))
        };
        let buf = terminal.backend().buffer();
        for x in x1..=x2 {
            let cell = &buf[(x, row_y)];
            assert!(!cell.modifier.contains(Modifier::REVERSED));
            assert_eq!(cell.fg, plate_ink);
            assert_ne!(cell.symbol(), "▀");
        }
        let copied = crate::app::selection_text(&app.screen, app.sel_anchor.unwrap(), app.sel_at.unwrap(), app.sel_bounds);
        assert_eq!(copied, "1. Check pal.wall in prose and draw_side here.");
    }

    #[tokio::test]
    async fn busy_composer_rule_uses_quiet_edge_instead_of_orange_bar() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("/tmp"), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Quiet".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        let mut t = Thread::new(meta, vec![Block::User("go".into())], true);
        t.busy = true;
        app.threads.push(t);
        let r = Rect::new(0, 0, 40, 1);
        let mut buf = Buffer::empty(r);
        draw_rule(&mut buf, r, &app, Some(0), true, false, &pal);
        let expected = mix(pal.wall, pal.haze, 0.5);
        for x in r.left()..r.right() {
            assert_eq!(buf[(x, 0)].fg, expected);
        }
    }

    #[tokio::test]
    async fn sidebar_footer_shows_git_graph_button_and_renders_commit_graph_and_details() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(p).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "dev@kiln.local"]);
        run_git(&["config", "user.name", "Kiln Dev"]);
        std::fs::write(p.join("a.rs"), "fn alpha() {}\n").unwrap();
        run_git(&["add", "a.rs"]);
        run_git(&["commit", "-q", "-m", "initial commit"]);
        run_git(&["checkout", "-q", "-b", "feature/graph"]);
        std::fs::write(p.join("b.rs"), "pub fn graph() -> i32 { 42 }\n").unwrap();
        run_git(&["add", "b.rs"]);
        run_git(&["commit", "-q", "-m", "add graph feature\n\nfull commit body"]);

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), p.to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Graph room".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: p.to_path_buf(),
            branch: Some("feature/graph".into()),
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
            octopus: Default::default(),
            folder: None,
        };
        app.threads.push(Thread::new(meta, vec![Block::User("hi".into())], true));
        app.welcome = false;
        app.scenery = false;

        let mut terminal = Terminal::new(TestBackend::new(140, 32)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::Run(c) if c == "graph").then_some(*r)).expect("git graph footer button");
        let side_text: String = (btn.x..btn.right())
            .map(|x| terminal.backend().buffer()[(x, btn.y)].symbol())
            .collect();
        assert!(side_text.contains("git graph"), "{side_text}");
        let btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::GitGraph)).then_some(*r))
            .expect("Git Graph workspace tab");
        assert_eq!(btn.y, 0);

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: btn.x + 1,
            row: btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(app.view, View::GitGraph(_)));

        let msg_graph = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::GitGraph { .. }) {
                    return m;
                }
            }
        }).await.unwrap();
        app.on_msg(msg_graph);

        let msg_detail = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::GitGraphDetail { .. }) {
                    return m;
                }
            }
        }).await.unwrap();
        app.on_msg(msg_detail);

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..32)
            .map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Git Graph"), "{rendered}");
        assert!(app.panes.is_empty());
        assert!(app.hits.iter().find(|(_, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::GitGraph)))
            .is_some_and(|(r, _)| buf[(r.x + 1, r.y)].modifier.contains(Modifier::UNDERLINED)));
        assert!(rendered.contains("add graph feature"), "{rendered}");
        assert!(rendered.contains("initial commit"), "{rendered}");
        assert!(rendered.contains("HEAD →"), "{rendered}");
        assert!(rendered.contains("dev@kiln.local"), "{rendered}");
        assert!(rendered.contains("b.rs"), "{rendered}");
        assert!(rendered.contains("pub fn graph()"), "{rendered}");
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::GraphFile(0))));
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::GraphJumpHash(_))));
        if let View::GitGraph(st) = &app.view {
            let dr = st.diff_area.expect("diff area");
            let first_diff_row: String = (dr.x..dr.right()).map(|x| buf[(x, dr.y)].symbol()).collect();
            assert!(first_diff_row.contains("Line "), "expected hunk header on top diff row, got: {first_diff_row:?}");
        }
    }

    #[test]
    fn git_graph_diff_wraps_long_lines_without_leading_blank_space() {
        let pal = Pal::night();
        let raw = [
            "diff --git a/src/lib.rs b/src/lib.rs",
            "index 1111111..2222222 100644",
            "--- a/src/lib.rs",
            "+++ b/src/lib.rs",
            "@@ -1,1 +1,2 @@ pub fn prune_worktrees(repo: &Path, branch: &str)",
            " pub fn existing() {}",
            "+    let long_value = \"this line should wrap cleanly across multiple rows instead of truncating\";",
        ];
        let lines = diff_wrapped_file_lines(&raw, "rs", 48, &pal);
        let texts: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
        assert!(texts[0].trim_start().starts_with("Line 1"), "top row should not be blank: {:?}", texts[0]);
        let joined = texts.join("\n");
        assert!(!joined.contains('…'), "diff lines should wrap instead of truncating:\n{joined}");
        assert!(joined.contains("truncating"), "wrapped tail missing:\n{joined}");
        assert!(texts.len() > 4, "expected wrapped continuation rows, got:\n{joined}");
    }

    #[tokio::test]
    async fn git_graph_right_click_branch_menu_actions_and_branches_dropdown() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(p).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_git(&["init", "-q", "-b", "main"]);
        run_git(&["config", "user.email", "dev@kiln.local"]);
        run_git(&["config", "user.name", "Kiln Dev"]);
        std::fs::write(p.join("a.rs"), "fn alpha() {}\n").unwrap();
        run_git(&["add", "a.rs"]);
        run_git(&["commit", "-q", "-m", "initial commit"]);
        run_git(&["checkout", "-q", "-b", "feature/graph"]);
        std::fs::write(p.join("b.rs"), "pub fn graph() -> i32 { 42 }\n").unwrap();
        run_git(&["add", "b.rs"]);
        run_git(&["commit", "-q", "-m", "add graph feature"]);

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), p.to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Graph room".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: p.to_path_buf(),
            branch: Some("feature/graph".into()),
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
            octopus: Default::default(),
            folder: None,
        };
        app.threads.push(Thread::new(meta, vec![Block::User("hi".into())], true));
        app.welcome = false;
        app.scenery = false;

        let mut terminal = Terminal::new(TestBackend::new(140, 32)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let tab = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::GitGraph)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: tab.x + 1,
            row: tab.y,
            modifiers: KeyModifiers::NONE,
        }));

        async fn recv_graph(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::event::Msg>, app: &mut App) {
            let m = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let m = rx.recv().await.unwrap();
                    if matches!(m, crate::event::Msg::GitGraph { .. }) {
                        return m;
                    }
                }
            }).await.unwrap();
            app.on_msg(m);
        }
        recv_graph(&mut rx, &mut app).await;
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let ref_rect = app.hits.iter().find_map(|(r, h)| match h {
            Hit::GraphRef(gref) if gref.name == "feature/graph" => Some(*r),
            _ => None,
        }).expect("feature/graph ref pill");

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: ref_rect.x + 1,
            row: ref_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.branch_menu.is_some());
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..32).map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("\n");
        assert!(rendered.contains("Rename Branch…"), "{rendered}");
        assert!(rendered.contains("Push Branch…"), "{rendered}");
        assert!(rendered.contains("Create Archive"), "{rendered}");
        assert!(rendered.contains("Unselect in Branches Dropdown"), "{rendered}");
        assert!(rendered.contains("Copy Branch Name to Clipboard"), "{rendered}");

        let copy_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::GraphBranchAct(4)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: copy_btn.x + 1,
            row: copy_btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.branch_menu.is_none());
        assert_eq!(app.flash.as_ref().map(|(s, _)| s.as_str()), Some("copied feature/graph"));

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: ref_rect.x + 1,
            row: ref_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let unsel_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::GraphBranchAct(3)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: unsel_btn.x + 1,
            row: unsel_btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        recv_graph(&mut rx, &mut app).await;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..32).map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("\n");
        assert!(rendered.contains("1/2 branches ▾"), "{rendered}");
        assert!(!rendered.contains("add graph feature"), "{rendered}");

        let drop_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::GraphBranchesMenu).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: drop_btn.x + 1,
            row: drop_btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let toggle_feat = app.hits.iter().find_map(|(r, h)| match h {
            Hit::GraphBranchFilterToggle(n) if n == "feature/graph" => Some(*r),
            _ => None,
        }).expect("feature/graph in dropdown");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: toggle_feat.x + 1,
            row: toggle_feat.y,
            modifiers: KeyModifiers::NONE,
        }));
        recv_graph(&mut rx, &mut app).await;
        app.branches_dropdown = None;
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let ref_rect = app.hits.iter().find_map(|(r, h)| match h {
            Hit::GraphRef(gref) if gref.name == "feature/graph" => Some(*r),
            _ => None,
        }).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: ref_rect.x + 1,
            row: ref_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let rename_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::GraphBranchAct(0)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rename_btn.x + 1,
            row: rename_btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        for _ in 0.."graph".len() {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)));
        }
        for c in "renamed".chars() {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));

        let done_msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::GitBranchDone { .. }) {
                    return m;
                }
            }
        }).await.unwrap();
        app.on_msg(done_msg);
        recv_graph(&mut rx, &mut app).await;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..32).map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("\n");
        assert!(rendered.contains("feature/renamed"), "{rendered}");
    }

    #[tokio::test]
    async fn composer_tray_shows_procs_then_edited_files_without_opening_right_sidebar() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git").args(args).current_dir(p).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "t@example.com"]);
        run_git(&["config", "user.name", "T"]);
        std::fs::write(p.join("main.rs"), "fn main() {}
").unwrap();
        run_git(&["add", "main.rs"]);
        run_git(&["commit", "-q", "-m", "init"]);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), p.to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Room".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: p.to_path_buf(),
            branch: Some("main".into()),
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
        let mut thread = Thread::new(meta, vec![Block::User("edit main.rs".into())], true);
        thread.rail_seen = true;
        thread.busy = true;
        thread.procs.push(("p1".into(), "cargo test --quiet".into(), std::time::Instant::now()));
        thread.proc_tail.insert("p1".into(), (None, "running 12 tests".into()));
        thread.files = vec![("main.rs".into(), 3, 1)];
        app.threads.push(thread);
        app.welcome = false;
        app.scenery = false;

        let mut terminal = Terminal::new(TestBackend::new(150, 34)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(!sheet_has_work(&app));
        assert!(app.sheet_clock);
        let pane_w_running = app.panes[0].0.width;
        let composer_y = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::Composer { .. }).then_some(r.y)).unwrap();
        let stop_hit = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::StopProc(0, k) if k == "p1").then_some(*r)).expect("stop button above composer");
        assert!(stop_hit.y < composer_y);
        let buf = terminal.backend().buffer();
        let screen_running: String = (0..34).map(|y| (0..150).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("
");
        assert!(screen_running.contains("cargo test --quiet"), "{screen_running}");
        assert!(screen_running.contains("running 12 tests"), "{screen_running}");
        assert!(!screen_running.contains("edited"), "{screen_running}");

        app.threads[0].procs.clear();
        app.threads[0].proc_tail.clear();
        app.threads[0].busy = false;
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(!sheet_has_work(&app));
        assert!(!app.sheet_clock);
        assert_eq!(app.panes[0].0.width, pane_w_running);
        let buf = terminal.backend().buffer();
        let screen_done: String = (0..34).map(|y| (0..150).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("
");
        assert!(!screen_done.contains("cargo test --quiet"), "{screen_done}");
        assert!(screen_done.contains("edited +3 −1"), "{screen_done}");
        assert!(screen_done.contains("main.rs"), "{screen_done}");
        let file_hit = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::Run(c) if c == "file main.rs").then_some(*r)).expect("edited file row hit");
        let composer_y_done = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::Composer { .. }).then_some(r.y)).unwrap();
        assert!(file_hit.y < composer_y_done);

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: file_hit.x + 1,
            row: file_hit.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(app.view, View::Diff { .. }));
        assert_eq!(app.diff_jump.as_deref(), Some("main.rs"));

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let chat_tab = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::Chat)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chat_tab.x + 1,
            row: chat_tab.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.threads[0].meta.drive = Some(crate::drive::Drive::Goal {
            text: "keep going".into(),
            check: None,
            turns: 1,
            budget: 8,
            status: "running".into(),
            paused: false,
        });
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(sheet_has_work(&app));
        assert!(app.sheet_hidden);
        assert_eq!(app.panes[0].0.width, pane_w_running);

        let open_sheet = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::RunSheet).then_some(*r)).expect("open run sheet button");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: open_sheet.x + 1,
            row: open_sheet.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(!app.sheet_hidden);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(app.panes[0].0.width < pane_w_running);

        let close_sheet = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::RunSheet).then_some(*r)).expect("run sheet close button");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: close_sheet.x + 1,
            row: close_sheet.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.sheet_hidden);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(app.panes[0].0.width, pane_w_running);
    }

    #[tokio::test]
    async fn slash_menu_matches_composer_width_and_shows_full_descriptions() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("/tmp"), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Slash".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: std::path::PathBuf::from("/tmp"),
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
        app.threads.push(Thread::new(meta, vec![Block::User("hi".into())], true));
        app.welcome = false;
        app.scenery = false;
        app.side_hidden = true;
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE)));

        let mut terminal = Terminal::new(TestBackend::new(150, 32)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let composer = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::Composer { .. }).then_some(*r)).unwrap();
        let first_row = app.menu_rows.first().expect("slash menu rows").0;
        assert_eq!(first_row.x, composer.x + 1);
        assert_eq!(first_row.width, composer.width - 2);
        let buf = terminal.backend().buffer();
        let bottom_border_y = composer.y - 2;
        assert_eq!(buf[(composer.x, bottom_border_y)].symbol(), "╰");
        assert_eq!(buf[(composer.right() - 1, bottom_border_y)].symbol(), "╯");
        let rendered: String = (0..32).map(|y| (0..150).map(|x| buf[(x, y)].symbol()).collect::<String>()).collect::<Vec<_>>().join("
");
        assert!(rendered.contains("organize chats or open a chat in a project"), "{rendered}");
        assert!(rendered.contains("open a side chat, on this agent or another"), "{rendered}");
        assert!(rendered.contains("branch this conversation, on this agent or another"), "{rendered}");
        assert!(rendered.contains("pass this conversation to another agent"), "{rendered}");
    }

    #[tokio::test]
    async fn new_chat_keeps_left_sidebar_open_and_right_column_closed() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), std::path::PathBuf::from("/tmp"), tx, None);
        assert!(!app.side_hidden);
        assert!(app.sheet_hidden);
        for c in "/new agy".chars() {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(!app.side_hidden);
        assert!(app.sheet_hidden);
        assert!(!app.threads.is_empty());
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::NewMenu)));
    }

    #[tokio::test]
    async fn room_header_omits_pace_agent_and_model_names() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("/tmp"), tx, None);
        let mut meta = crate::app::ThreadMeta {
            id: 1,
            title: "Header".into(),
            kind: crate::provider::Kind::Agy,
            model: Some("Gemini 4 Hydrogen".into()),
            cwd: std::path::PathBuf::from("/tmp"),
            branch: Some("main".into()),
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
        meta.spend = 0.25;
        let mut thread = Thread::new(meta, vec![Block::User("hi".into())], true);
        thread.pace = Some("first word 0.8s · ~45 tok/s".into());
        thread.ctx = Some((20, 100));
        thread.busy = true;
        app.threads.push(thread);

        let area = Rect::new(0, 0, 140, 12);
        let mut buf = Buffer::empty(area);
        draw_pane(&mut buf, area, &mut app, 0, true, Tabs::Chip, &pal);
        let header: String = (0..140).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(header.contains("Header"), "{header}");
        assert!(header.contains("⑂ main"), "{header}");
        assert!(header.contains("$0.25"), "{header}");
        assert!(header.contains("ctx"), "{header}");
        assert!(!header.contains("■ stop"), "{header}");
        assert!(!header.contains("agy"), "{header}");
        assert!(!header.contains("Gemini 4 Hydrogen"), "{header}");
        assert!(!header.contains("first word"), "{header}");
        assert!(!header.contains("tok/s"), "{header}");
    }

    #[tokio::test]
    async fn clicking_attached_or_sent_image_opens_preview_popup_and_closes_on_cross_outside_or_esc() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let dir = tempfile::tempdir().unwrap();
        let img_path = dir.path().join("shot.png");
        let img = image::RgbaImage::from_pixel(40, 20, image::Rgba([220, 120, 40, 255]));
        image::DynamicImage::ImageRgba8(img).save(&img_path).unwrap();
        let path_str = img_path.to_string_lossy().into_owned();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), dir.path().to_path_buf(), tx, None);
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Images".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        app.threads.push(Thread::new(meta, vec![Block::User("look".into()), Block::Image(path_str.clone())], true));
        app.welcome = false;
        app.scenery = false;
        app.attach = vec![path_str.clone()];

        let mut terminal = Terminal::new(TestBackend::new(140, 32)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let chip_hit = app.hits.iter().filter_map(|(r, h)| matches!(h, Hit::PreviewImage(p) if p == &path_str).then_some(*r))
            .max_by_key(|r| r.y)
            .expect("attached image chip preview hit");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chip_hit.x + 1,
            row: chip_hit.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.image_popup.is_some());
        assert_eq!(app.attach.len(), 1);

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let pop_area = app.image_popup.as_ref().unwrap().area.unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (pop_area.y..pop_area.bottom())
            .map(|y| (pop_area.x..pop_area.right()).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("
");
        assert!(rendered.contains("shot.png"), "{rendered}");
        assert!(rendered.contains("40×20"), "{rendered}");

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: pop_area.x + 2,
            row: pop_area.y + 2,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.image_popup.is_some());

        let close_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::CloseImagePopup).then_some(*r)).expect("popup close button");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: close_btn.x + 1,
            row: close_btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.image_popup.is_none());

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let sent_hit = app.hits.iter().filter_map(|(r, h)| matches!(h, Hit::PreviewImage(p) if p == &path_str).then_some(*r))
            .min_by_key(|r| r.y)
            .expect("sent image block hit");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sent_hit.x + 1,
            row: sent_hit.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.image_popup.is_some());

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let pop_area = app.image_popup.as_ref().unwrap().area.unwrap();
        let out_x = if pop_area.x > 0 { pop_area.x - 1 } else { pop_area.right() + 1 };
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: out_x,
            row: pop_area.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.image_popup.is_none());

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: sent_hit.x + 1,
            row: sent_hit.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.image_popup.is_some());
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.image_popup.is_none());

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let unattach_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::Unattach(0)).then_some(*r)).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: unattach_btn.x + 1,
            row: unattach_btn.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.attach.is_empty());
        assert!(app.image_popup.is_none());
    }

    #[tokio::test]
    async fn git_graph_commit_details_shows_full_wrapped_description() {
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let pal = Pal::night();
        let mut app = App::new(pal.clone(), std::path::PathBuf::from("/tmp"), tx, None);
        app.welcome = false;
        app.scenery = false;
        let mut st = crate::app::GitGraphState::new(Some(std::path::PathBuf::from("/tmp")));
        st.busy = false;
        st.commits = vec![crate::git::GraphCommit {
            hash: "75d0e60a9557128e7d69cd9bb7028a75026a35be".into(),
            short: "75d0e60".into(),
            parents: vec!["0170003".into()],
            refs: Vec::new(),
            author: "Kushal".into(),
            email: "kushalp5454@gmail.com".into(),
            time: 1_700_000_000,
            subject: "Add workspace tabs, Git Graph view, /account agy, and quiet auto-allow".into(),
            uncommitted: 0,
        }];
        st.detail = Some(crate::git::CommitDetail {
            hash: "75d0e60a9557128e7d69cd9bb7028a75026a35be".into(),
            parents: vec!["0170003".into()],
            refs: Vec::new(),
            author: "Kushal".into(),
            email: "kushalp5454@gmail.com".into(),
            time: 1_700_000_000,
            subject: "Add workspace tabs, Git Graph view, /account agy, and quiet auto-allow".into(),
            body: "- Replace chat-area file/diff switching with a top WorkspaceTab bar that preserves drafts and open dock panels.\n- Add interactive Git Graph with commit lane rendering, ref pills, filtering, and wrapped diff views.\n- Add /account agy [reload] and quiet auto-allow notices.".into(),
            files: vec![crate::git::CommitFile {
                status: 'M',
                path: "src/app.rs".into(),
                old_path: None,
                adds: 834,
                dels: 85,
                diff_line: 0,
            }],
            diff: "diff --git a/src/app.rs b/src/app.rs
@@ -70,1 +70,2 @@ pub enum Hit {
+    PreviewImage(String),".into(),
        });
        app.view = View::GitGraph(Box::new(st));

        let mut terminal = Terminal::new(TestBackend::new(140, 38)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..38)
            .map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("preserves drafts and open dock"), "{rendered}");
        assert!(rendered.contains("    panels."), "{rendered}");
        assert!(rendered.contains("filtering, and wrapped diff views."), "{rendered}");
        assert!(rendered.contains("quiet auto-allow notices."), "{rendered}");
        assert!(rendered.contains("┬"), "{rendered}");
        assert!(rendered.contains("Line 70"), "{rendered}");
    }

    #[tokio::test]
    async fn folder_ellipsis_menu_opens_next_to_button_and_keeps_anchor_on_subpages() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), std::path::PathBuf::from("."), tx, None);
        app.welcome = false;
        app.side_hidden = false;
        app.folders.push(crate::store::Folder {
            id: 7,
            name: "Bing-transit".into(),
            cwd: Some(std::path::PathBuf::from("/tmp/Bing-transit")),
            collapsed: false,
        });
        let mut terminal = Terminal::new(TestBackend::new(140, 36)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let ellipsis = app.hits.iter()
            .find_map(|(r, h)| matches!(h, Hit::Folders(Folders::Open(7))).then_some(*r))
            .expect("folder ellipsis button");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: ellipsis.x + 1,
            row: ellipsis.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let first_row = app.menu_rows.first().expect("folder menu rows").0;
        assert!(first_row.x >= ellipsis.right(), "menu should open next to button, got x={} vs button right={}", first_row.x, ellipsis.right());
        assert!(first_row.y <= ellipsis.y + 5 && first_row.y >= ellipsis.y, "menu should open near button y={}, got {}", ellipsis.y, first_row.y);

        let rename_row = app.menu_rows.iter().nth(1).expect("rename row").0;
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rename_row.x + 1,
            row: rename_row.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let sub_row = app.menu_rows.first().expect("rename submenu rows").0;
        assert!(sub_row.x >= ellipsis.right(), "submenu should stay anchored next to button, got x={}", sub_row.x);
        assert!(sub_row.y <= ellipsis.y + 5 && sub_row.y >= ellipsis.y, "submenu should stay near button y={}, got {}", ellipsis.y, sub_row.y);
    }

    #[tokio::test]
    async fn clicking_chat_file_link_opens_side_panel_formats_csv_and_edits_cleanly() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("dinings.csv");
        std::fs::write(
            &csv_path,
            "Name,Location,Phone\n205 Dry,\"205 State St, Binghamton\",607-760-2103\nAiello,Main St,607-692-4114\n",
        )
        .unwrap();
        let md_path = dir.path().join("notes.md");
        std::fs::write(&md_path, "first line\nsecond line\n").unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, None);
        app.welcome = false;
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Dinings".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        let blocks = vec![
            Block::User("make csv".into()),
            Block::Assistant("Created [dinings.csv](dinings.csv) from `https://example.com` and saved `notes.md`.".into()),
        ];
        app.threads.push(Thread::new(meta, blocks, true));

        let mut terminal = Terminal::new(TestBackend::new(150, 36)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let link_rect = app.hits.iter().rev()
            .find_map(|(r, h)| matches!(h, Hit::ChatLink { .. }).then_some(*r))
            .expect("chat markdown file link hit");
        let click = |app: &mut App, r: Rect| {
            app.on_event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }));
            app.on_event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            }));
        };

        click(&mut app, link_rect);
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::SideFile(..)) {
                    return m;
                }
            }
        }).await.expect("side file load");
        app.on_msg(msg);
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        assert!(matches!(app.view, View::File));
        assert_eq!(app.panes.len(), 1);
        let chat_pane = app.panes[0].0;
        let sf_area = app.side_file.as_ref().and_then(|sf| sf.area).expect("right panel area");
        assert!(sf_area.x > chat_pane.right(), "file should open on right side: sf={sf_area:?}, chat={chat_pane:?}");

        let buf = terminal.backend().buffer();
        let rendered: String = (sf_area.y..sf_area.bottom())
            .map(|y| (sf_area.x..sf_area.right()).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Name") && rendered.contains("Location") && rendered.contains("Phone"), "{rendered}");
        assert!(rendered.contains("205 State St") && rendered.contains("Binghamton"), "{rendered}");
        assert!(!rendered.contains("\"205 State St"), "CSV quotes should be parsed cleanly:\n{rendered}");

        let copy = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileCopyContents(p) if p == &csv_path).then_some(*r)).unwrap();
        click(&mut app, copy);
        let copied = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let crate::event::Msg::FileContents(result) = rx.recv().await.unwrap() {
                    break result.unwrap();
                }
            }
        }).await.unwrap();
        assert_eq!(copied, std::fs::read_to_string(&csv_path).unwrap());

        let wrap_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideToggleWrap).then_some(*r)).expect("wrap toggle hit");
        click(&mut app, wrap_btn);
        assert!(!app.side_file.as_ref().unwrap().csv_wrap);
        click(&mut app, wrap_btn);
        assert!(app.side_file.as_ref().unwrap().csv_wrap);

        let file_tab = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::WorkspaceTab(WorkspaceTab::File)).then_some(*r)).expect("workspace file tab hit");
        click(&mut app, file_tab);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(app.workspace_tab(), Some(WorkspaceTab::File));
        assert!(app.panes.is_empty());
        let full_w = app.side_file.as_ref().unwrap().area.unwrap().width;
        assert!(full_w > sf_area.width && full_w >= 120, "full_w={full_w}, sf_w={}", sf_area.width);

        let split_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideToggleFull).then_some(*r)).expect("split toggle hit");
        click(&mut app, split_btn);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(app.workspace_tab(), None);
        assert_eq!(app.panes.len(), 1);
        assert!(!app.side_file.as_ref().unwrap().full);

        let cell_rect = app.hits.iter()
            .find_map(|(r, h)| matches!(h, Hit::FileSideCsvCell { row: 1, col: 0 }).then_some(*r))
            .expect("csv cell (1,0) hit");
        click(&mut app, cell_rect);
        assert!(app.side_file.as_ref().is_some_and(crate::app::SideFile::is_editing));
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        assert!(app.side_file.as_ref().and_then(|sf| sf.caret).is_some());

        for c in " Bar".chars() {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        let saved = std::fs::read_to_string(&csv_path).unwrap();
        assert!(saved.contains("205 Dry Bar,\"205 State St, Binghamton\",607-760-2103"), "{saved}");
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let add_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideAddRow).then_some(*r)).unwrap();
        click(&mut app, add_btn);
        for c in "New Spot".chars() {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        let saved = std::fs::read_to_string(&csv_path).unwrap();
        assert!(saved.contains("New Spot,,"), "{saved}");

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let del_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideDelRow).then_some(*r)).unwrap();
        click(&mut app, del_btn);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let del_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideDelRow).then_some(*r)).unwrap();
        click(&mut app, del_btn);
        let saved = std::fs::read_to_string(&csv_path).unwrap();
        assert!(!saved.contains("New Spot"), "{saved}");

        let md_rect = app.hits.iter().rev()
            .find_map(|(r, h)| matches!(h, Hit::ChatFile { text, .. } if text == "notes.md").then_some(*r))
            .expect("inline code file hit");
        click(&mut app, md_rect);
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::SideFile(..)) {
                    return m;
                }
            }
        }).await.expect("md side file load");
        app.on_msg(msg);
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let edit_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideEdit).then_some(*r)).unwrap();
        click(&mut app, edit_btn);
        for c in "edited ".chars() {
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
        }
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)));
        let md_saved = std::fs::read_to_string(&md_path).unwrap();
        assert!(md_saved.starts_with("edited first line\n"), "{md_saved}");

        let composer = app.hits.iter()
            .find_map(|(r, h)| matches!(h, Hit::Composer { room: Some(0), .. }).then_some(*r))
            .unwrap();
        click(&mut app, composer);
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE)));
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE)));
        assert_eq!(app.input, "hi");

        let close_btn = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideClose).then_some(*r)).expect("file tab close hit");
        click(&mut app, close_btn);
        assert!(app.side_file.is_none());
        assert!(matches!(app.view, View::Chat));
    }

    #[tokio::test]
    async fn side_file_cmd_c_copies_csv_cell_and_drag_selected_text() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("data.csv");
        std::fs::write(&csv_path, "Name,City\nAlice,\"New York, NY\"\n").unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, None);
        app.welcome = false;
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();

        app.open_file_side(csv_path, None);
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::SideFile(..)) {
                    return m;
                }
            }
        }).await.expect("csv load");
        app.on_msg(msg);
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let cell = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FileSideCsvCell { row: 1, col: 1 }).then_some(*r)).expect("csv cell hit");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: cell.x,
            row: cell.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: cell.x,
            row: cell.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER)));
        assert_eq!(app.flash.as_ref().map(|(s, _)| s.as_str()), Some("copied 12 chars"));

        let txt_path = dir.path().join("note.txt");
        std::fs::write(&txt_path, "Hello sidebar world\n").unwrap();
        app.open_file_side(txt_path, None);
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::SideFile(..)) {
                    return m;
                }
            }
        }).await.expect("txt load");
        app.on_msg(msg);
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let area = app.side_file.as_ref().and_then(|sf| sf.area).expect("side area");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: area.x + 5,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: area.x + 15,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: area.x + 15,
            row: area.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.sel_anchor.is_some() && app.sel_at.is_some());
        app.flash = None;
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::SUPER)));
        assert!(app.flash.as_ref().is_some_and(|(s, _)| s.starts_with("copied ")), "{:?}", app.flash);
    }

    #[tokio::test]
    async fn clicking_pdf_file_opens_in_side_panel_and_pages() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        use std::fmt::Write;

        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("notes.pdf");
        let stream = "0.2 0.4 0.8 rg 0 0 200 100 re f\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 5 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
        ];
        let mut pdf = "%PDF-1.4\n".to_string();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{obj}\nendobj", i + 1).unwrap();
        }
        let xref = pdf.len();
        writeln!(pdf, "xref\n0 {}\n0000000000 65535 f ", offsets.len() + 1).unwrap();
        for byte in offsets {
            writeln!(pdf, "{byte:010} 00000 n ").unwrap();
        }
        writeln!(pdf, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", objects.len() + 1).unwrap();
        std::fs::write(&pdf_path, pdf).unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, None);
        app.welcome = false;
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "PDF Chat".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        app.threads.push(Thread::new(meta, vec![Block::Assistant("Open `notes.pdf` here.".into())], true));
        let mut terminal = Terminal::new(TestBackend::new(150, 36)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let file_rect = app.hits.iter().rev()
            .find_map(|(r, h)| matches!(h, Hit::ChatFile { text, .. } if text == "notes.pdf").then_some(*r))
            .expect("pdf chat file hit");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: file_rect.x,
            row: file_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: file_rect.x,
            row: file_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(matches!(app.view, View::File));
        let msg = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::SideFile(..)) {
                    return m;
                }
            }
        }).await.expect("side pdf load");
        app.on_msg(msg);
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let rendered: String = {
            let area = app.side_file.as_ref().and_then(|sf| sf.area).expect("pdf page area");
            let buf = terminal.backend().buffer();
            (area.y.saturating_sub(1)..area.bottom())
                .map(|y| (area.x..area.right()).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        if matches!(app.side_file.as_ref().and_then(|sf| sf.preview.as_ref()), Some(Ok(crate::explorer::Preview::PdfDoc(_)))) {
            assert!(rendered.contains("Page 1/2"), "{rendered}");
            assert!(rendered.contains("100%"), "{rendered}");

            let msg2 = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let m = rx.recv().await.unwrap();
                    if matches!(m, crate::event::Msg::SideFilePdfPage { page: 1, .. }) {
                        return m;
                    }
                }
            }).await.expect("side pdf prefetch page 2");
            app.on_msg(msg2);
            if let Some(Ok(crate::explorer::Preview::PdfDoc(book))) = app.side_file.as_ref().and_then(|sf| sf.preview.as_ref()) {
                assert!(book.pictures[1].is_some(), "page 2 should be pre-rendered in cache");
            }

            let zoom_in = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FilePdfZoom(1)).then_some(*r)).expect("pdf zoom in hit");
            app.on_event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: zoom_in.x,
                row: zoom_in.y,
                modifiers: KeyModifiers::NONE,
            }));
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE)));
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            let sf = app.side_file.as_ref().unwrap();
            assert!((sf.pdf_zoom - 1.5).abs() < 0.01, "zoom={}", sf.pdf_zoom);
            assert!(sf.pdf_max_pan.0 > 0 || sf.pdf_max_pan.1 > 0, "{:?}", sf.pdf_max_pan);

            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE)));
            app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE)));
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            assert!((app.side_file.as_ref().unwrap().pdf_zoom - 0.75).abs() < 0.01);

            let zoom_reset = app.hits.iter().find_map(|(r, h)| matches!(h, Hit::FilePdfZoom(0)).then_some(*r)).expect("pdf zoom reset hit");
            app.on_event(Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: zoom_reset.x,
                row: zoom_reset.y,
                modifiers: KeyModifiers::NONE,
            }));
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            assert!((app.side_file.as_ref().unwrap().pdf_zoom - 1.0).abs() < 0.01);

            let area = app.side_file.as_ref().and_then(|sf| sf.area).unwrap();
            for _ in 0..20 {
                app.on_event(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: area.x + 2,
                    row: area.y + 2,
                    modifiers: KeyModifiers::NONE,
                }));
            }
            for _ in 0..80 {
                app.on_tick();
            }
            terminal.draw(|f| draw(f, &mut app)).unwrap();
            if let Some(Ok(crate::explorer::Preview::PdfDoc(book))) = app.side_file.as_ref().and_then(|sf| sf.preview.as_ref()) {
                assert_eq!(book.current_page, 1);
            }
        } else {
            assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::FilePdfInstall)));
        }
    }

    #[test]
    fn file_header_keeps_edit_controls_visible_in_narrow_panes() {
        let path = std::path::Path::new("notes/日本語.txt");
        for width in [18, 32, 96] {
            let panel = Rect::new(4, 2, width, 12);
            let mut buf = Buffer::empty(panel);
            let mut hits = Vec::new();
            let body = file_header(&mut buf, panel, path, path.to_str().unwrap(), "Editing", false,
                vec![("Save", "Save", Hit::FileSideSave), ("Cancel", "Cancel", Hit::FileSideCancelEdit),
                     ("Copy contents", "Copy", Hit::FileCopyContents(path.into()))], &mut hits, &Pal::night());
            let title: String = (panel.x..panel.right()).map(|x| buf[(x, panel.y)].symbol()).collect();
            assert!(title.contains(".txt"));
            for predicate in [
                (|h: &Hit| matches!(h, Hit::FileSideSave)) as fn(&Hit) -> bool,
                |h| matches!(h, Hit::FileSideCancelEdit),
                |h| matches!(h, Hit::FileCopyContents(_)),
                |h| matches!(h, Hit::FileOptions(_)),
            ] {
                let (r, _) = hits.iter().find(|(_, h)| predicate(h)).expect("visible control");
                assert!(r.x >= panel.x && r.right() <= panel.right() && r.bottom() <= body.y);
            }
            assert!(body.height >= 9);
            let copy = hits.iter().find(|(_, h)| matches!(h, Hit::FileCopyContents(_))).unwrap().0;
            let label: String = (copy.x..copy.right()).map(|x| buf[(x, copy.y)].symbol()).collect();
            assert_eq!(label.trim(), if width == 18 { "Copy" } else { "Copy contents" });
        }
    }

    #[tokio::test]
    async fn right_clicking_file_opens_context_menu_with_reveal_in_finder() {
        use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("dinings.csv");
        std::fs::write(&csv_path, "Name,City\n205 Dry,Binghamton\n").unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Pal::night(), dir.path().to_path_buf(), tx, None);
        app.welcome = false;
        let meta = crate::app::ThreadMeta {
            id: 1,
            title: "Files Menu Test".into(),
            kind: crate::provider::Kind::Agy,
            model: None,
            cwd: dir.path().to_path_buf(),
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
        app.threads.push(Thread::new(meta, vec![Block::Assistant("Check `dinings.csv` here.".into())], true));
        let mut terminal = Terminal::new(TestBackend::new(140, 36)).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let file_rect = app.hits.iter().rev()
            .find_map(|(r, h)| matches!(h, Hit::ChatFile { text, .. } if text == "dinings.csv").then_some(*r))
            .expect("chat file hit");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: file_rect.x,
            row: file_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.room_menu.is_none());
        let menu = app.file_menu.as_ref().expect("file context menu");
        assert_eq!(menu.path.canonicalize().unwrap(), csv_path.canonicalize().unwrap());

        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let screen: String = (0..36)
            .map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        let expected_reveal = crate::app::file_menu_actions(false, false)[0].0;
        assert!(screen.contains(expected_reveal), "{screen}");
        assert!(app.hits.iter().any(|(_, h)| matches!(h, Hit::FileAct(0))));

        let side_row = app.hits.iter()
            .find_map(|(r, h)| matches!(h, Hit::FileAct(1)).then_some(*r))
            .expect("open in side panel menu item");
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: side_row.x + 1,
            row: side_row.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.file_menu.is_none());
        assert!(matches!(app.view, View::File));
        let msg = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let m = rx.recv().await.unwrap();
                if matches!(m, crate::event::Msg::SideFile(..)) {
                    return m;
                }
            }
        }).await.expect("side load");
        app.on_msg(msg);
        terminal.draw(|f| draw(f, &mut app)).unwrap();

        let sf_area = app.side_file.as_ref().and_then(|sf| sf.area).unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: sf_area.x + 1,
            row: sf_area.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.file_menu.is_some());

        app.on_event(Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE)));
        assert!(app.file_menu.is_none());
        assert!(app.flash.as_ref().is_some_and(|(s, _)| s.contains("copied path")));
    }
}

fn human_bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.0} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}
