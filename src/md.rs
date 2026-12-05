//! Markdown → wrapped, styled terminal lines. Output is owned ('static) so it
//! can be cached per block and reused across frames until the block changes.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Pal;

/// Word-wrap styled spans into lines of at most `width` columns.
/// `first` / `rest` are prefixes for the first and following lines.
pub fn wrap(spans: &[Span<'static>], width: usize, first: Span<'static>, rest: Span<'static>) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut cur: Vec<Span<'static>> = vec![first.clone()];
    let mut col = first.content.width();
    let rest_w = rest.content.width();
    let width = width.max(rest_w + 4).max(first.content.width() + 4);
    let mut line_has_text = false;

    let flush = |cur: &mut Vec<Span<'static>>, col: &mut usize, out: &mut Vec<Line<'static>>| {
        out.push(Line::from(std::mem::take(cur)));
        cur.push(rest.clone());
        *col = rest_w;
    };

    for span in spans {
        let style = span.style;
        // Split into words keeping their trailing whitespace.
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
        for piece in pieces {
            let trimmed = piece.trim_end_matches(' ');
            let w = trimmed.width();
            if col + w > width && line_has_text {
                flush(&mut cur, &mut col, &mut out);
                line_has_text = false;
                if trimmed.is_empty() {
                    continue;
                }
            }
            if col + w > width {
                // A single word longer than the line: hard-break it.
                let mut chunk = String::new();
                for ch in trimmed.chars() {
                    let cw = ch.width().unwrap_or(0);
                    if col + cw > width {
                        cur.push(Span::styled(std::mem::take(&mut chunk), style));
                        flush(&mut cur, &mut col, &mut out);
                    }
                    chunk.push(ch);
                    col += cw;
                }
                let tail = &piece[trimmed.len()..];
                chunk.push_str(tail);
                col += tail.len();
                cur.push(Span::styled(chunk, style));
                line_has_text = true;
                continue;
            }
            let pw = piece.width();
            col += pw;
            cur.push(Span::styled(piece, style));
            line_has_text = true;
        }
    }
    out.push(Line::from(cur));
    out
}

struct Ctx<'a> {
    pal: &'a Pal,
    width: usize,
    out: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    styles: Vec<Style>,
    lists: Vec<Option<u64>>,
    quote: usize,
    item_start: bool,
    in_code: bool,
    code_lang: String,
    code_buf: String,
    heading: Option<HeadingLevel>,
    link: Option<String>,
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
        let lines = wrap(&spans, self.width, first, rest);
        self.out.extend(lines);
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
        link: None,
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
                    c.link = Some(dest_url.to_string());
                    c.push_style(|s| s.add_modifier(Modifier::UNDERLINED));
                }
                Tag::TableCell => {
                    if !c.spans.is_empty() {
                        c.spans.push(Span::styled(" │ ", Style::default().fg(pal.haze)));
                    }
                }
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
                    if let Some(url) = c.link.take() {
                        if url.starts_with("http") {
                            c.spans.push(Span::styled(format!(" ‹{url}›"), Style::default().fg(pal.dim)));
                        }
                    }
                }
                TagEnd::TableRow | TagEnd::TableHead => c.flush_para(),
                TagEnd::Table => c.out.push(Line::default()),
                _ => {}
            },
            Event::Text(t) => {
                if c.in_code {
                    c.code_buf.push_str(&t);
                } else {
                    let s = c.style();
                    c.spans.push(Span::styled(t.to_string(), s));
                }
            }
            Event::Code(t) => {
                c.spans.push(Span::styled(t.to_string(), Style::default().fg(pal.code_fg).bg(pal.code_bg)));
            }
            Event::SoftBreak => {
                let s = c.style();
                c.spans.push(Span::styled(" ", s));
            }
            Event::HardBreak => c.flush_para(),
            Event::Rule => {
                c.flush_para();
                c.out.push(Line::styled("─".repeat(width.min(48)), Style::default().fg(pal.haze)));
            }
            Event::TaskListMarker(done) => {
                c.spans.push(Span::styled(if done { "☑ " } else { "☐ " }, Style::default().fg(pal.dim)));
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
    c.out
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
