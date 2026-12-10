//! Markdown → wrapped, styled terminal lines. Output is owned ('static) so it
//! can be cached per block and reused across frames until the block changes.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Pal;

pub fn wrap(spans: &[Span<'static>], width: usize, first: Span<'static>, rest: Span<'static>) -> Vec<Line<'static>> {
    let tagged: Vec<(Span<'static>, Option<usize>)> = spans.iter().cloned().map(|s| (s, None)).collect();
    wrap_tagged(&tagged, width, first, rest).into_iter().map(|(l, _)| l).collect()
}

fn wrap_tagged(
    spans: &[(Span<'static>, Option<usize>)],
    width: usize,
    first: Span<'static>,
    rest: Span<'static>,
) -> Vec<(Line<'static>, Vec<(u16, u16, usize)>)> {
    let mut out = Vec::new();
    let mut cur: Vec<Span<'static>> = vec![first.clone()];
    let mut cur_links: Vec<(u16, u16, usize)> = Vec::new();
    let mut col = first.content.width();
    let rest_w = rest.content.width();
    let width = width.max(rest_w + 4).max(first.content.width() + 4);
    let mut line_has_text = false;

    let flush = |cur: &mut Vec<Span<'static>>,
                 cur_links: &mut Vec<(u16, u16, usize)>,
                 col: &mut usize,
                 out: &mut Vec<(Line<'static>, Vec<(u16, u16, usize)>)>| {
        out.push((Line::from(std::mem::take(cur)), std::mem::take(cur_links)));
        cur.push(rest.clone());
        *col = rest_w;
    };

    for (span, link) in spans {
        let style = span.style;
        let mut word = String::new();
        let mut pieces: Vec<String> = Vec::new();
        for ch in span.content.chars() {
            word.push(ch);
            if ch == ' ' {
                pieces.push(std::mem::take(&mut word));
            }
        }
        if !word.is_empty() {
            pieces.push(word);
        }
        for mut piece in pieces {
            let trimmed = piece.trim_end_matches(' ');
            let w = trimmed.width();
            if col + w > width && line_has_text {
                flush(&mut cur, &mut cur_links, &mut col, &mut out);
                line_has_text = false;
                if trimmed.is_empty() {
                    continue;
                }
            }
            if col + w > width {
                let mut chunk = String::new();
                let mut start_col = col;
                for ch in trimmed.chars() {
                    let cw = ch.width().unwrap_or(0);
                    if col + cw > width {
                        if let Some(id) = *link
                            && col > start_col
                        {
                            cur_links.push((start_col as u16, col as u16, id));
                        }
                        cur.push(Span::styled(std::mem::take(&mut chunk), style));
                        flush(&mut cur, &mut cur_links, &mut col, &mut out);
                        start_col = col;
                    }
                    chunk.push(ch);
                    col += cw;
                }
                if let Some(id) = *link
                    && col > start_col
                {
                    cur_links.push((start_col as u16, col as u16, id));
                }
                let tail = (piece.len() - trimmed.len()).min(width - col);
                chunk.push_str(&piece[trimmed.len()..trimmed.len() + tail]);
                col += tail;
                cur.push(Span::styled(chunk, style));
                line_has_text = true;
                continue;
            }
            let start_col = col;
            let tail = (piece.len() - trimmed.len()).min(width - col - w);
            col += w + tail;
            if let Some(id) = *link
                && w > 0
            {
                cur_links.push((start_col as u16, (start_col + w) as u16, id));
            }
            piece.truncate(trimmed.len() + tail);
            cur.push(Span::styled(piece, style));
            line_has_text = true;
        }
    }
    out.push((Line::from(cur), cur_links));
    out
}

type Cell = Vec<(Span<'static>, Option<usize>)>;

struct Table {
    align: Vec<Alignment>,
    rows: Vec<Vec<Cell>>,
    row: Vec<Cell>,
    urls: Vec<String>,
}

impl Table {
    fn new(align: Vec<Alignment>) -> Self {
        Self { align, rows: Vec::new(), row: Vec::new(), urls: Vec::new() }
    }

    fn link(&mut self, url: String) -> usize {
        if let Some(i) = self.urls.iter().position(|s| *s == url) {
            i + 1
        } else {
            self.urls.push(url);
            self.urls.len()
        }
    }

    fn widths(&self, budget: usize) -> Vec<usize> {
        let n = self.align.len();
        let ideal: Vec<usize> = (0..n).map(|i| {
            self.rows.iter().filter_map(|row| row.get(i))
                .map(|cell| cell.iter().map(|(span, _)| span.content.width()).sum())
                .max().unwrap_or(0).max(4)
        }).collect();
        let weights: Vec<usize> = ideal.iter().map(|w| w.isqrt()).collect();
        let mut widths = vec![4; n];
        // Grow toward the content width, giving prose more room without starving short labels.
        for _ in n * 4..budget {
            let next = (0..n).filter(|&i| widths[i] < ideal[i]).max_by(|&i, &j| {
                (weights[i] * widths[j]).cmp(&(weights[j] * widths[i]))
            });
            let Some(i) = next else { break };
            widths[i] += 1;
        }
        widths
    }

    fn render(self, width: usize, indent: &str, pal: &Pal, out: &mut Vec<Line<'static>>, out_links: &mut Vec<(usize, u16, u16, usize)>) {
        if self.align.is_empty() || self.rows.is_empty() {
            return;
        }
        let indent = if indent.width() + 4 <= width { indent } else { "" };
        let prefix = Span::styled(indent.to_owned(), Style::new().fg(pal.haze));
        let available = width.saturating_sub(indent.width());
        let border = Style::new().fg(pal.dim);
        let n = self.align.len();
        if available < n * 8 + 1 {
            self.render_stacked(width, &prefix, pal, out, out_links);
        } else {
            let widths = self.widths(available - 3 * n - 1);
            let rule = |left: &str, middle: &str, right: &str| {
                let bars = widths.iter().map(|w| "─".repeat(w + 2)).collect::<Vec<_>>().join(middle);
                Line::from(vec![prefix.clone(), Span::styled(format!("{left}{bars}{right}"), border)])
            };
            out.push(rule("┌", "┬", "┐"));
            for (i, row) in self.rows.iter().enumerate() {
                if i != 0 {
                    out.push(rule("├", "┼", "┤"));
                }
                let cells: Vec<_> = widths.iter().enumerate().map(|(j, &w)| {
                    let cell = row.get(j).map_or(&[][..], Vec::as_slice);
                    let mut lines = wrap_tagged(cell, w, Span::raw(""), Span::raw(""));
                    for (line, _) in &mut lines {
                        while let Some(span) = line.spans.last_mut() {
                            let end = span.content.trim_end_matches(' ').len();
                            if end == 0 {
                                line.spans.pop();
                            } else {
                                if end != span.content.len() {
                                    span.content.to_mut().truncate(end);
                                }
                                break;
                            }
                        }
                    }
                    lines
                }).collect();
                let height = cells.iter().map(Vec::len).max().unwrap_or(0);
                for y in 0..height {
                    let line_idx = out.len();
                    let mut col_x = prefix.content.width() + 1;
                    let mut spans = vec![prefix.clone(), Span::styled("│", border)];
                    for (j, col) in cells.iter().enumerate() {
                        let cell_line = col.get(y);
                        let line = cell_line.map(|(l, _)| l);
                        let pad = widths[j].saturating_sub(line.map_or(0, Line::width));
                        let left = match self.align[j] {
                            Alignment::Right => pad,
                            Alignment::Center => pad / 2,
                            _ => 0,
                        };
                        let text_x = col_x + left + 1;
                        spans.push(Span::raw(" ".repeat(left + 1)));
                        if let Some((line, cell_links)) = cell_line {
                            spans.extend(line.spans.iter().cloned());
                            for &(s, e, id) in cell_links {
                                out_links.push((line_idx, text_x as u16 + s, text_x as u16 + e, id));
                            }
                        }
                        spans.push(Span::raw(" ".repeat(pad - left + 1)));
                        spans.push(Span::styled("│", border));
                        col_x += widths[j] + 3;
                    }
                    out.push(Line::from(spans));
                }
            }
            out.push(rule("└", "┴", "┘"));
        }
        if !self.urls.is_empty() {
            out.push(Line::default());
            let dim = Style::new().fg(pal.dim);
            for (i, url) in self.urls.into_iter().enumerate() {
                let label = format!("[{}] ", i + 1);
                let (first, rest) = if label.width() + prefix.content.width() + 4 <= width {
                    (Span::styled(format!("{}{label}", prefix.content), dim), Span::raw(format!("{}{}", prefix.content, " ".repeat(label.len()))))
                } else {
                    for (l, _) in wrap_tagged(&[(Span::styled(label, dim), None)], width, prefix.clone(), prefix.clone()) {
                        out.push(l);
                    }
                    (prefix.clone(), prefix.clone())
                };
                for (l, _) in wrap_tagged(&[(Span::styled(url, dim), None)], width, first, rest) {
                    out.push(l);
                }
            }
        }
    }

    fn render_stacked(&self, width: usize, prefix: &Span<'static>, pal: &Pal, out: &mut Vec<Line<'static>>, out_links: &mut Vec<(usize, u16, u16, usize)>) {
        let (header, rows) = self.rows.split_first().unwrap();
        if rows.is_empty() {
            for label in header {
                for (l, links) in wrap_tagged(label, width, prefix.clone(), prefix.clone()) {
                    let idx = out.len();
                    for (s, e, id) in links {
                        out_links.push((idx, s, e, id));
                    }
                    out.push(l);
                }
            }
        }
        for (i, row) in rows.iter().enumerate() {
            if i != 0 {
                out.push(Line::default());
            }
            for (j, cell) in row.iter().enumerate() {
                let mut spans = header.get(j).cloned().unwrap_or_default();
                if spans.iter().any(|(s, _)| !s.content.is_empty()) {
                    spans.push((Span::styled(": ", Style::new().fg(pal.dim)), None));
                }
                spans.extend(cell.iter().cloned());
                for (l, links) in wrap_tagged(&spans, width, prefix.clone(), prefix.clone()) {
                    let idx = out.len();
                    for (s, e, id) in links {
                        out_links.push((idx, s, e, id));
                    }
                    out.push(l);
                }
            }
        }
    }
}

struct Ctx<'a> {
    pal: &'a Pal,
    width: usize,
    out: Vec<Line<'static>>,
    spans: Vec<(Span<'static>, Option<usize>)>,
    styles: Vec<Style>,
    lists: Vec<Option<u64>>,
    quote: usize,
    item_start: bool,
    in_code: bool,
    code_lang: String,
    code_buf: String,
    heading: Option<HeadingLevel>,
    cur_link: Option<usize>,
    links: Vec<String>,
    out_links: Vec<(usize, u16, u16, usize)>,
    table: Option<Table>,
}

impl Ctx<'_> {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_else(|| Style::default().fg(self.pal.ink))
    }
    fn push_style(&mut self, f: impl FnOnce(Style) -> Style) {
        let s = f(self.style());
        self.styles.push(s);
    }
    fn indent(&self) -> String {
        let mut s = String::new();
        for _ in 0..self.quote {
            s.push_str("│ ");
        }
        s.push_str(&"  ".repeat(self.lists.len().saturating_sub(1)));
        s
    }
    fn flush_para(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let spans = std::mem::take(&mut self.spans);
        let ind = self.indent();
        let (first, rest) = if self.item_start {
            self.item_start = false;
            let bullet = match self.lists.last_mut() {
                Some(Some(n)) => {
                    let b = format!("{n}. ");
                    *n += 1;
                    b
                }
                _ => "– ".to_string(),
            };
            let pad = " ".repeat(bullet.width());
            (
                Span::styled(format!("{ind}{bullet}"), Style::default().fg(self.pal.dim)),
                Span::raw(format!("{ind}{pad}")),
            )
        } else {
            let extra = if self.lists.is_empty() { "" } else { "  " };
            let q = Style::default().fg(self.pal.haze);
            (Span::styled(format!("{ind}{extra}"), q), Span::styled(format!("{ind}{extra}"), q))
        };
        for (l, links) in wrap_tagged(&spans, self.width, first, rest) {
            let idx = self.out.len();
            for (s, e, id) in links {
                self.out_links.push((idx, s, e, id));
            }
            self.out.push(l);
        }
    }
    fn gap(&mut self) {
        if self.out.last().is_some_and(|l| !l.spans.iter().all(|s| s.content.trim().is_empty())) {
            self.out.push(Line::default());
        }
    }
}

/// The text of each fenced or indented code block, in order.
pub fn code_blocks(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for ev in Parser::new_ext(src, Options::all()) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => cur = Some(String::new()),
            Event::Text(t) if cur.is_some() => cur.as_mut().unwrap().push_str(&t),
            Event::End(TagEnd::CodeBlock) => out.extend(cur.take()),
            _ => {}
        }
    }
    out.extend(cur); // unclosed while streaming
    out
}

/// Whether a rendered line belongs to a code block (its ground or its tab).
pub fn is_code(l: &Line, pal: &Pal) -> bool {
    l.spans.iter().any(|s| s.style.bg == Some(pal.code_bg) || (s.style.fg == Some(pal.code_bg) && s.style.bg == Some(pal.dim)))
}

pub fn render(src: &str, width: usize, pal: &Pal) -> Vec<Line<'static>> {
    render_inner(src, width, pal).0
}

pub fn link_at(src: &str, width: usize, pal: &Pal, line: usize, col: u16) -> Option<String> {
    let (_, links, hits) = render_inner(src, width, pal);
    hits.into_iter()
        .find(|&(l, s, e, _)| l == line && col >= s && col < e)
        .and_then(|(_, _, _, id)| links.get(id).cloned())
}

fn render_inner(src: &str, width: usize, pal: &Pal) -> (Vec<Line<'static>>, Vec<String>, Vec<(usize, u16, u16, usize)>) {
    let mut c = Ctx {
        pal,
        width,
        out: Vec::new(),
        spans: Vec::new(),
        styles: Vec::new(),
        lists: Vec::new(),
        quote: 0,
        item_start: false,
        in_code: false,
        code_lang: String::new(),
        code_buf: String::new(),
        heading: None,
        cur_link: None,
        links: Vec::new(),
        out_links: Vec::new(),
        table: None,
    };
    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    for ev in Parser::new_ext(src, opts) {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    c.flush_para();
                    c.gap();
                    c.heading = Some(level);
                    // Weight and brightness carry hierarchy; underlines read as links.
                    c.push_style(|s| s.add_modifier(Modifier::BOLD).fg(pal.ink));
                }
                Tag::BlockQuote(_) => {
                    c.flush_para();
                    c.quote += 1;
                    c.push_style(|s| s.fg(pal.dim));
                }
                Tag::CodeBlock(kind) => {
                    c.flush_para();
                    c.in_code = true;
                    c.code_buf.clear();
                    c.code_lang = match kind {
                        CodeBlockKind::Fenced(l) => l.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                }
                Tag::List(start) => {
                    c.flush_para();
                    if c.lists.is_empty() {
                        c.gap();
                    }
                    c.lists.push(start);
                }
                Tag::Item => {
                    c.flush_para();
                    c.item_start = true;
                }
                Tag::Emphasis => c.push_style(|s| s.add_modifier(Modifier::ITALIC)),
                Tag::Strong => c.push_style(|s| s.add_modifier(Modifier::BOLD)),
                Tag::Strikethrough => c.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
                Tag::Link { dest_url, .. } => {
                    let id = c.links.len();
                    c.links.push(dest_url.to_string());
                    c.cur_link = Some(id);
                    c.push_style(|s| s.add_modifier(Modifier::UNDERLINED));
                }
                Tag::Table(align) => {
                    c.flush_para();
                    c.gap();
                    c.table = Some(Table::new(align));
                }
                Tag::TableHead => c.push_style(|s| s.add_modifier(Modifier::BOLD)),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    c.flush_para();
                    if c.lists.is_empty() {
                        c.out.push(Line::default());
                    }
                }
                TagEnd::Heading(level) => {
                    c.flush_para();
                    c.styles.pop();
                    if level == HeadingLevel::H1 || level == HeadingLevel::H2 {
                        c.out.push(Line::default());
                    }
                    c.heading = None;
                }
                TagEnd::BlockQuote(_) => {
                    c.flush_para();
                    c.quote = c.quote.saturating_sub(1);
                    c.styles.pop();
                }
                TagEnd::CodeBlock => {
                    c.in_code = false;
                    let code = std::mem::take(&mut c.code_buf);
                    let ind = c.indent();
                    let lang = std::mem::take(&mut c.code_lang);
                    c.out.extend(code_lines(&code, &lang, &ind, width, pal, true));
                    c.out.push(Line::default());
                }
                TagEnd::List(_) => {
                    c.flush_para();
                    c.lists.pop();
                    if c.lists.is_empty() {
                        c.out.push(Line::default());
                    }
                }
                TagEnd::Item => c.flush_para(),
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    c.styles.pop();
                }
                TagEnd::Link => {
                    c.styles.pop();
                    if let Some(id) = c.cur_link.take() {
                        let url = &c.links[id];
                        if url.starts_with("http") {
                            let url_owned = url.clone();
                            let label = match &mut c.table {
                                Some(table) => format!(" [{}]", table.link(url_owned)),
                                None => format!(" ‹{url_owned}›"),
                            };
                            c.spans.push((Span::styled(label, Style::default().fg(pal.dim)), None));
                        }
                    }
                }
                TagEnd::TableCell => {
                    if let Some(table) = &mut c.table {
                        table.row.push(std::mem::take(&mut c.spans));
                    }
                }
                TagEnd::TableRow | TagEnd::TableHead => {
                    if let Some(table) = &mut c.table {
                        table.rows.push(std::mem::take(&mut table.row));
                    }
                    if tag == TagEnd::TableHead {
                        c.styles.pop();
                    }
                }
                TagEnd::Table => {
                    if let Some(table) = c.table.take() {
                        table.render(width, &c.indent(), pal, &mut c.out, &mut c.out_links);
                        c.gap();
                    }
                }
                _ => {}
            },
            Event::Text(t) => {
                if c.in_code {
                    c.code_buf.push_str(&t);
                } else {
                    let s = c.style();
                    c.spans.push((Span::styled(t.to_string(), s), c.cur_link));
                }
            }
            Event::Code(t) => {
                let mut style = Style::default().fg(pal.code_fg);
                if c.cur_link.is_some() {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                if c.table.is_none() {
                    style = style.bg(pal.code_bg);
                }
                c.spans.push((Span::styled(t.to_string(), style), c.cur_link));
            }
            Event::SoftBreak => {
                let s = c.style();
                c.spans.push((Span::styled(" ", s), c.cur_link));
            }
            Event::HardBreak => c.flush_para(),
            Event::Rule => {
                c.flush_para();
                c.out.push(Line::styled("─".repeat(width.min(48)), Style::default().fg(pal.haze)));
            }
            Event::TaskListMarker(done) => {
                c.spans.push((Span::styled(if done { "☑ " } else { "☐ " }, Style::default().fg(pal.dim)), None));
            }
            _ => {}
        }
    }
    if c.in_code {
        // Unclosed fence while streaming: show what we have.
        let code = std::mem::take(&mut c.code_buf);
        let ind = c.indent();
        let lang = std::mem::take(&mut c.code_lang);
        c.out.extend(code_lines(&code, &lang, &ind, width, pal, true));
    }
    c.flush_para();
    while c.out.last().is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty())) {
        c.out.pop();
    }
    (c.out, c.links, c.out_links)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn wraps_within_width() {
        let pal = Pal::day();
        let out = render("the quick brown fox jumps over the lazy dog again and again", 20, &pal);
        for l in text(&out) {
            assert!(l.width() <= 20, "{l:?} too wide");
        }
        assert!(out.len() >= 3);
    }

    #[test]
    fn table_wraps_long_cells_and_keeps_links_out_of_the_grid() {
        let pal = Pal::day();
        let source = "https://example.com/documentation/a-long-page-name";
        let md = format!("Intro\n\n| Option | Signed in? | Trade-off |\n|:---|:---:|---:|\n| **Chrome** | Yes | Uses your everyday browser. [Setup]({source}) |\n| Safari | No | Needs a separate session and extra setup. [Guide]({source}) |\n\nAfter");
        let lines = render(&md, 48, &pal);
        let out = text(&lines);
        let grid: Vec<_> = out.iter().filter(|l| l.starts_with('│')).collect();
        assert!(grid.len() >= 5, "{out:?}");
        let separators = |l: &str| l.chars().enumerate().filter_map(|(i, c)| (c == '│').then_some(i)).collect::<Vec<_>>();
        assert_eq!(separators(grid[0]).len(), 4);
        assert!(grid.iter().all(|l| separators(l) == separators(grid[0])));
        assert!(grid.iter().any(|l| l.contains("Setup [1]")));
        assert!(grid.iter().any(|l| l.contains("Guide [1]")));
        assert!(!grid.iter().any(|l| l.contains("https://")));
        assert_eq!(out.iter().filter(|l| l.contains("https://")).count(), 1);
        assert_eq!(out.last().unwrap(), "After");
        assert!(lines.iter().flat_map(|l| &l.spans).any(|s| s.content == "Chrome" && s.style.add_modifier.contains(Modifier::BOLD)));
        assert!(out.iter().all(|l| l.width() <= 48), "{out:?}");
    }

    #[test]
    fn table_alignment_and_empty_cells_keep_their_column() {
        let pal = Pal::day();
        let md = "| Name | Flag | Count |\n|:---|:---:|---:|\n| 短い | | 7 |\n| Long | Yes | 12345 |";
        let out = text(&render(md, 36, &pal));
        assert!(out.iter().any(|l| l == "│ 短い │      │     7 │"), "{out:?}");
        assert!(out.iter().any(|l| l == "│ Long │ Yes  │ 12345 │"), "{out:?}");
    }

    #[test]
    fn wide_table_stacks_in_a_narrow_pane() {
        let pal = Pal::day();
        let md = "| Option | Existing tab | Trade-off |\n|---|---|---|\n| A | Yes | Very long choice |\n| B | No | Short |";
        let out = text(&render(md, 20, &pal));
        assert!(out.iter().any(|l| l == "Option: A"), "{out:?}");
        assert!(out.iter().any(|l| l == "Existing tab: Yes"), "{out:?}");
        assert!(out.iter().any(|l| l == "Option: B"), "{out:?}");
        assert!(!out.iter().any(|l| l.contains('│')));
        assert!(out.iter().all(|l| l.width() <= 20));
    }

    #[test]
    fn wrap_does_not_spill_trailing_spaces_at_full_width() {
        let spans = vec![Span::raw("1234  abcdefgh z")];
        let out = text(&wrap(&spans, 4, Span::raw(""), Span::raw("")));
        assert_eq!(out, ["1234", "abcd", "efgh", "z"]);
    }

    #[test]
    fn lists_and_code() {
        let pal = Pal::day();
        let out = text(&render("- one\n- two\n\n```rs\nfn main() {}\n```", 40, &pal));
        assert!(out.iter().any(|l| l.contains("– one")));
        assert!(out.iter().any(|l| l.contains("fn main() {}")));
    }

    #[test]
    fn long_word_hard_breaks() {
        let spans = vec![Span::raw("a".repeat(50))];
        let out = wrap(&spans, 10, Span::raw(""), Span::raw(""));
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn link_at_resolves_local_wrapped_and_table_links() {
        let pal = Pal::night();
        let src = "Created [stir_local_dinings.csv](stir_local_dinings.csv) and [`main.rs`](src/main.rs#L10).\n\n| File |\n|---|\n| [notes.md](docs/notes.md) |";
        let lines = render(src, 34, &pal);
        let find_word = |needle: &str| {
            lines.iter().enumerate().find_map(|(li, l)| {
                let mut col = 0u16;
                for s in &l.spans {
                    if s.style.add_modifier.contains(Modifier::UNDERLINED) && s.content.contains(needle) {
                        return Some((li, col));
                    }
                    col += s.content.width() as u16;
                }
                None
            })
        };
        let (l0, c0) = find_word("stir_local").unwrap();
        assert_eq!(link_at(src, 34, &pal, l0, c0).as_deref(), Some("stir_local_dinings.csv"));
        let (l1, c1) = find_word("main.rs").unwrap();
        assert_eq!(link_at(src, 34, &pal, l1, c1).as_deref(), Some("src/main.rs#L10"));
        let (l2, c2) = find_word("notes.md").unwrap();
        assert_eq!(link_at(src, 34, &pal, l2, c2).as_deref(), Some("docs/notes.md"));
        assert_eq!(link_at(src, 34, &pal, 0, 0), None);
    }
}

/// A fenced code block: language tab, highlighted lines on a code ground,
/// long lines hard-wrapped (code is never reflowed).
pub fn code_lines(code: &str, lang: &str, ind: &str, width: usize, pal: &Pal, label: bool) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let bg = Style::default().bg(pal.code_bg).fg(pal.ink);
    // Two cells of inner padding each side; half-cell caps round the card's top and bottom.
    let inner = width.saturating_sub(ind.width() + 4).max(8);
    let full = inner + 4;
    let cap = |ch: &str| Line::from(vec![Span::raw(ind.to_string()), Span::styled(ch.repeat(full), Style::default().fg(pal.code_bg))]);
    out.push(cap("▄"));
    if label && !lang.is_empty() {
        let tag = fit_str(lang, inner);
        out.push(Line::from(vec![
            Span::raw(ind.to_string()),
            Span::styled("  ", bg),
            Span::styled(tag.clone(), bg.fg(pal.dim)),
            Span::styled(" ".repeat(full - 2 - tag.width()), bg),
        ]));
    }
    for raw in code.trim_end_matches('\n').split('\n') {
        let raw = raw.replace('\t', "    ");
        let mut rest: &str = &raw;
        loop {
            let mut cut = rest.len();
            let mut w = 0;
            for (i, ch) in rest.char_indices() {
                let cw = ch.width().unwrap_or(0);
                if w + cw > inner {
                    cut = i;
                    break;
                }
                w += cw;
            }
            let (head, tail) = rest.split_at(cut);
            let pad = inner.saturating_sub(head.width());
            let mut spans = vec![Span::raw(ind.to_string()), Span::styled("  ", bg)];
            spans.extend(crate::hl::line(head, lang, &pal.syn, bg));
            spans.push(Span::styled(" ".repeat(pad + 2), bg));
            out.push(Line::from(spans));
            if tail.is_empty() {
                break;
            }
            rest = tail;
        }
    }
    out.push(cap("▀"));
    out
}

fn fit_str(s: &str, w: usize) -> String {
    if s.width() <= w { s.to_string() } else { s.chars().take(w.saturating_sub(1)).collect::<String>() + "…" }
}
