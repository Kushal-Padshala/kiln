//! PDF pages as Markdown: text becomes paragraphs, headings, lists, tables and
//! code; images and drawings become figure markers.
//!
//! The layout analysis here is taken from leaf (https://github.com/DeepanshuMishraa/leaf,
//! src/pdf.rs), MIT License, Copyright (c) 2026 Deepanshu Mishra. leaf reads pages with
//! MuPDF; kiln reads them with PDFium (see `read_page`), keeps the text side, and shows
//! figures as markers instead of pixels.
//!
//! leaf's license, for the parts taken from it:
//!
//! > MIT License
//! >
//! > Copyright (c) 2026 Deepanshu Mishra
//! >
//! > Permission is hereby granted, free of charge, to any person obtaining a copy
//! > of this software and associated documentation files (the "Software"), to deal
//! > in the Software without restriction, including without limitation the rights
//! > to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! > copies of the Software, and to permit persons to whom the Software is
//! > furnished to do so, subject to the following conditions:
//! >
//! > The above copyright notice and this permission notice shall be included in all
//! > copies or substantial portions of the Software.
//! >
//! > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! > IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! > FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! > AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! > LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! > OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! > SOFTWARE.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use pdfium_render::prelude::*;
use regex::Regex;

/// comes as separate lines with the same `top`.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub top: f32,
    pub left: f32,
    pub right: f32,
    pub mono: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(Vec<Line>),
    Image(String),
    /// A message from the reader itself, e.g. a page that failed to parse.
    Note(String),
}

/// A block once the page is laid out: tables found among the text.
#[derive(Debug, Clone)]
enum Laid {
    Text(Vec<Line>),
    Image(String),
    Note(String),
    Table(Vec<Vec<String>>),
}

/// Document-wide typography, learned from a sample of pages.
#[derive(Debug, Clone)]
pub struct Layout {
    /// Font size of body text.
    pub body: f32,
    /// Sizes larger than body, biggest first; index 0 is `#`.
    pub heading_sizes: Vec<f32>,
    /// Usual top-to-top distance between lines inside a paragraph.
    pub pitch: f32,
    /// Normalized text of running headers and footers to drop.
    pub running: HashSet<String>,
    /// Usual width of a full line of body text, as a share of the page width.
    pub measure: f32,
}

/// Images smaller than this (in PDF points) are bullets, dots or rules, not content.
/// (kiln: leaf used 40, which dropped the small logos on title pages and letterheads.)
const MIN_IMAGE_SIZE: f32 = 14.0;
/// Pages read to learn the layout, spread evenly through the document.
const SAMPLE_PAGES: usize = 24;
/// Shapes in a vector drawing; thinner paths are rules, underlines and borders.
const MIN_SHAPE_SIZE: f32 = 4.0;
/// A cluster of at least this many shapes is a drawing (one box is a shaded panel).
const MIN_FIGURE_SHAPES: usize = 3;
/// Shapes this close (in points) belong to the same drawing.
const FIGURE_GAP: f32 = 8.0;
/// Diagram labels are short; a line this long touching shapes means a boxed panel of prose.
const MAX_LABEL_LENGTH: usize = 60;
/// Labels this close (in points) to a drawing's shapes are part of it; a caption sits further off.
const LABEL_REACH: f32 = 4.0;
/// A line whose middle is this close to the page's middle (as a share of the width) is centered.
const CENTER_SLACK: f32 = 0.03;
/// Lines narrower than this share of a full line can show they are centered; full lines are centered trivially.
const CENTER_MAX_WIDTH: f32 = 0.85;
/// Cells whose left edges are this close (as a share of the page width) share a column.
const COLUMN_SLACK: f32 = 0.02;
/// A line counts as code when at least this share of its characters are monospace.
const MONO_SHARE: f32 = 0.8;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern is valid")
}

static BULLET: LazyLock<Regex> = LazyLock::new(|| re(r"^[•◦▪▸►‣⁃●○■□–»›✓✔➢➤◆◇-]\s*"));
/// A numbered list item: "1. ", "12) ". Longer numbers are years or figures, not items.
static ORDERED: LazyLock<Regex> = LazyLock::new(|| re(r"^(\d{1,3})[.)]\s+"));
/// A run that is only a list marker, set apart from its item text.
static MARKER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:[•◦▪▸►‣⁃●○■□–»›✓✔➢➤◆◇-]|\d{1,3}[.)]|\(?[a-z\d]{1,3}\))$"));
/// Figure and table captions.
static CAPTION: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(?:Figure|Fig\.|Table|Listing|Algorithm|Chart|Exhibit)\s*[\dA-Z]+(?:[.-]\d+)*[.:]\s")
});
/// A URL broken at the end of a line, after a character a URL breaks at.
static URL_BREAK: LazyLock<Regex> = LazyLock::new(|| re(r"https?://(?:\S*[/.\-_?=&#~])?$"));
static BOLD_FONT_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)bold|black|heavy|semibold"));
static ITALIC_FONT_NAME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)italic|oblique"));
/// Monospace font names; code in PDFs is set in one of these.
static MONO_FONT_NAME: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)mono|courier|consol|menlo|monaco|inconsolata|typewriter|code|cmtt|txtt|lmtt")
});
/// A page label like "xiv | Preface", "Chapter 3 | 57" or a bare "57".
static PAGE_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    let number = r"(?:\d+|m{0,3}(?:cm|cd|d?c{0,3})(?:xc|xl|l?x{0,3})(?:ix|iv|v?i{0,3}))";
    re(&format!(
        r"(?i)^(?:{number}\s*\|.{{0,60}}|.{{0,60}}\|\s*{number}|{number})$"
    ))
});
/// Line-end hyphens: ASCII, Unicode hyphens, and the "!" some fonts map their hyphen glyph to.
static LINE_END_HYPHEN: LazyLock<Regex> = LazyLock::new(|| re(r"[a-z][-‐!]$"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| re(r"\d+"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
static LEADERS: LazyLock<Regex> = LazyLock::new(|| re(r"\s*(?:\.\s*){4,}"));
static GAPPED_ENTRY: LazyLock<Regex> = LazyLock::new(|| re(r"\s{3,}(\d+|[ivxlc]+)(?:\s+|$)"));
static TOC_ENTRY: LazyLock<Regex> = LazyLock::new(|| re(r"(?i) · (?:\d+|[ivxlc]+)$"));
static LEADING_SYNTAX: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[#>+]|\d+[.)]\s)"));

fn round_half(n: f32) -> f32 {
    (n * 2.0).round() / 2.0
}

/// Weights by value, keeping first-seen order so ties go to the earliest value.
struct Tally<K>(Vec<(K, usize)>);

impl<K: PartialEq + Copy> Tally<K> {
    fn new() -> Self {
        Tally(Vec::new())
    }
    fn add(&mut self, key: K, weight: usize) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some((_, w)) => *w += weight,
            None => self.0.push((key, weight)),
        }
    }
    fn most_common(&self) -> Option<K> {
        let mut best: Option<(K, usize)> = None;
        for &(k, w) in &self.0 {
            if best.is_none_or(|(_, bw)| w > bw) {
                best = Some((k, w));
            }
        }
        best.map(|(k, _)| k)
    }
}

/// Sizes are multiples of half a point, so they compare exactly in half points.
fn half_points(size: f32) -> i32 {
    (size * 2.0).round() as i32
}

fn block_size(lines: &[Line]) -> f32 {
    let mut tally = Tally::new();
    for line in lines {
        tally.add(half_points(line.size), line.text.chars().count());
    }
    tally.most_common().map_or(0.0, |k| k as f32 / 2.0)
}

fn block_text(lines: &[Line]) -> String {
    let joined = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    SPACES.replace_all(&joined, " ").trim().to_owned()
}

/// Normalizes page numbers so "Page 3" and "Page 4" count as the same running header.
fn running_key(text: &str) -> String {
    DIGITS.replace_all(text, "#").trim().to_owned()
}

fn starts_with(text: &str, test: impl Fn(char) -> bool) -> bool {
    text.chars().next().is_some_and(test)
}

/// Joins wrapped lines into a paragraph, undoing end-of-line hyphenation and mending URLs.
fn join_lines<S: AsRef<str>>(lines: &[S]) -> String {
    let mut acc = String::new();
    for line in lines {
        let line = line.as_ref();
        let mends_url = URL_BREAK.is_match(&acc)
            && starts_with(line, |c| c.is_ascii_lowercase() || c.is_ascii_digit());
        if acc.is_empty() || mends_url {
            acc.push_str(line);
        } else if LINE_END_HYPHEN.is_match(&acc) && starts_with(line, |c| c.is_ascii_lowercase()) {
            acc.pop();
            acc.push_str(line);
        } else {
            acc.push(' ');
            acc.push_str(line);
        }
    }
    acc
}

/// Keeps a paragraph that starts like markdown syntax ("10. Title", "# 1")
/// from parsing as a list, heading or quote, with an invisible word joiner.
fn escape_leading(text: &str) -> String {
    if LEADING_SYNTAX.is_match(text) {
        format!("\u{2060}{text}")
    } else {
        text.to_owned()
    }
}

/// Table-of-contents entries: dot leaders ("Title. . . . . 57") collapse to
/// "Title · 57", and entries set apart by wide gaps ("A      4 B      9") get
/// a line each.
fn collapse_leaders(text: &str) -> String {
    let text = LEADERS.replace_all(text, " · ");
    GAPPED_ENTRY
        .replace_all(&text, " · $1\n")
        .trim_end()
        .to_owned()
}

fn tidy(text: &str) -> String {
    escape_leading(&collapse_leaders(text))
}

/// A table-of-contents entry ends in its page number; "3. Methods · 41" is not a list item.
fn is_toc_entry(text: &str) -> bool {
    TOC_ENTRY.is_match(&collapse_leaders(text))
}

#[derive(Clone, Copy, PartialEq)]
enum Marker {
    Bullet,
    Ordered,
}

impl Marker {
    fn pattern(self) -> &'static Regex {
        match self {
            Marker::Bullet => &BULLET,
            Marker::Ordered => &ORDERED,
        }
    }
}

/// A paragraph, or a list when it opens with a bullet or a number. Each line
/// that opens with the same kind of marker starts a new item. The flag tells
/// the caller to keep it tight against neighbouring list items.
fn paragraph_markdown(lines: &[Line]) -> (String, bool) {
    let texts: Vec<&str> = lines
        .iter()
        .map(|l| l.text.trim())
        .filter(|t| !t.is_empty())
        .collect();
    let first = texts.first().copied().unwrap_or("");
    let marker = if BULLET.is_match(first) {
        Some(Marker::Bullet)
    } else if ORDERED.is_match(first) && !is_toc_entry(&join_lines(&texts)) {
        Some(Marker::Ordered)
    } else {
        None
    };
    let Some(marker) = marker else {
        return (tidy(&join_lines(&texts)), false);
    };
    let mut items: Vec<Vec<&str>> = Vec::new();
    for text in texts {
        match items.last_mut() {
            Some(item) if !marker.pattern().is_match(text) => item.push(text),
            _ => items.push(vec![text]),
        }
    }
    let md = items
        .iter()
        .map(|item| {
            let text = join_lines(item);
            let rest = tidy(&marker.pattern().replace(&text, ""));
            match marker {
                Marker::Ordered => {
                    let number = ORDERED
                        .captures(&text)
                        .and_then(|c| c.get(1))
                        .map_or("1", |m| m.as_str());
                    format!("{number}. {rest}")
                }
                Marker::Bullet => format!("- {rest}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    (md, true)
}

/// Code lines as set: line breaks kept, trailing spaces dropped, the shared indent removed.
fn code_text(lines: &[Line]) -> String {
    let texts: Vec<&str> = lines.iter().map(|l| l.text.trim_end()).collect();
    let indent = texts
        .iter()
        .map(|t| t.chars().count() - t.trim_start().chars().count())
        .min()
        .unwrap_or(0);
    texts
        .iter()
        .map(|t| t.chars().skip(indent).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A code fence longer than any backtick run inside, so the code can't close it early.
fn fenced(code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(longest + 1));
    format!("{fence}\n{code}\n{fence}")
}

/// What line spacing is judged against.
#[derive(Clone, Copy)]
struct Spacing {
    body: f32,
    pitch: f32,
}

/// The most common top-to-top distance between consecutive same-size lines.
/// Lines inside paragraphs outnumber paragraph breaks, so this is the line pitch.
fn line_pitch(pages: &[Vec<Block>]) -> f32 {
    let mut deltas = Tally::new();
    for page in pages {
        let lines: Vec<&Line> = page
            .iter()
            .flat_map(|b| match b {
                Block::Text(lines) => lines.iter().collect(),
                _ => Vec::new(),
            })
            .collect();
        for pair in lines.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if !same_size(a.size, b.size) {
                continue;
            }
            let delta = (b.top - a.top).round() as i32;
            if delta > 0 {
                deltas.add(delta, 1);
            }
        }
    }
    deltas.most_common().unwrap_or(0) as f32
}

/// Sizes this close are one size set with a little jitter.
fn same_size(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.5
}

/// Top-to-top distance of wrapped lines at `size`: the body pitch, scaled up for larger type.
fn pitch_at(spacing: Spacing, size: f32) -> f32 {
    spacing.pitch
        * if spacing.body > 0.0 {
            (size / spacing.body).max(1.0)
        } else {
            1.0
        }
}

/// Whether `next` sits one line below `prev`, as the next line of the same
/// paragraph. A line starting lowercase continues the sentence, so it may sit
/// a little further away.
fn wraps(prev: &Line, next: &Line, spacing: Spacing) -> bool {
    let continues = starts_with(next.text.trim(), |c| c.is_ascii_lowercase());
    let delta = next.top - prev.top;
    delta > 0.0 && delta <= pitch_at(spacing, next.size) * if continues { 1.6 } else { 1.15 }
}

/// A block can hold a heading and its body; split where the font size changes.
fn split_by_size(lines: Vec<Line>) -> Vec<Vec<Line>> {
    let mut groups: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        match groups.last_mut() {
            Some(group) if same_size(group[0].size, line.size) => group.push(line),
            _ => groups.push(vec![line]),
        }
    }
    groups
}

/// A block can hold two paragraphs; split where the gap between lines is wider than a line.
fn split_by_gap(lines: Vec<Line>, spacing: Spacing) -> Vec<Vec<Line>> {
    let mut groups: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        match groups.last_mut() {
            Some(group)
                if group
                    .last()
                    .is_some_and(|prev| line.top <= prev.top || wraps(prev, &line, spacing)) =>
            {
                group.push(line)
            }
            _ => groups.push(vec![line]),
        }
    }
    groups
}

/// Some PDFs put every line in its own text block. Rejoins consecutive blocks
/// with the same size and boldness that sit one line pitch apart, so wrapped
/// paragraphs, list items and two-line headings come back together.
fn merge_wrapped(blocks: Vec<Laid>, spacing: Spacing) -> Vec<Laid> {
    let mut merged: Vec<Laid> = Vec::new();
    for block in blocks {
        if let (Some(Laid::Text(prev)), Laid::Text(lines)) = (merged.last_mut(), &block)
            && let (Some(last), Some(first)) = (prev.last(), lines.first())
        {
            let same_style = same_size(last.size, first.size)
                && last.bold == first.bold
                && !last.mono
                && !first.mono;
            if same_style && wraps(last, first, spacing) {
                prev.extend(lines.iter().cloned());
                continue;
            }
        }
        merged.push(block);
    }
    merged
}

/// Lines on one row, left to right. Lines come in reading order, so a row's lines are adjacent.
fn rows_of(lines: &[Line]) -> Vec<Vec<Line>> {
    let mut rows: Vec<Vec<Line>> = Vec::new();
    for line in lines {
        match rows.last_mut() {
            Some(row) if (line.top - row[0].top).abs() < line.size.min(row[0].size) * 0.5 => {
                row.push(line.clone())
            }
            _ => rows.push(vec![line.clone()]),
        }
    }
    for row in &mut rows {
        row.sort_by(|a, b| a.left.total_cmp(&b.left));
        // Fake bold prints a run twice, a hair apart; the copy inside the other goes.
        let copies: Vec<usize> = (0..row.len())
            .filter(|&i| {
                let line = &row[i];
                row.iter().enumerate().any(|(j, other)| {
                    j != i
                        && line.left < other.right
                        && other.left < line.right
                        && other.text.trim().len() > line.text.trim().len()
                        && other.text.contains(line.text.trim())
                })
            })
            .collect();
        for i in copies.into_iter().rev() {
            row.remove(i);
        }
    }
    rows
}

/// One row as one line: the runs joined by spaces.
fn join_row(row: &[Line]) -> Line {
    let mut line = row[0].clone();
    if row.len() > 1 {
        line.text = row
            .iter()
            .map(|l| l.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        line.right = row.iter().map(|l| l.right).fold(f32::MIN, f32::max);
        line.bold = row.iter().all(|l| l.bold);
        line.italic = row.iter().all(|l| l.italic);
        line.mono = row.iter().all(|l| l.mono);
    }
    line
}

fn join_rows(lines: &[Line]) -> Vec<Line> {
    rows_of(lines).iter().map(|row| join_row(row)).collect()
}

/// A row of cells: two or more runs, the first not a list marker set apart from its item.
fn is_table_row(row: &[Line]) -> bool {
    row.len() >= 2 && !MARKER.is_match(row[0].text.trim())
}

/// Left edges of the columns the cells line up in, left to right.
fn columns_of<'a>(rows: impl IntoIterator<Item = &'a Vec<Line>>) -> Vec<f32> {
    let mut lefts: Vec<f32> = rows
        .into_iter()
        .flat_map(|row| row.iter().map(|l| l.left))
        .collect();
    lefts.sort_by(f32::total_cmp);
    let mut columns: Vec<f32> = Vec::new();
    for left in lefts {
        if columns.last().is_none_or(|last| left - last > COLUMN_SLACK) {
            columns.push(left);
        }
    }
    columns
}

fn cell_text(lines: &[Line]) -> String {
    let texts: Vec<&str> = lines.iter().map(|l| l.text.trim()).collect();
    let text = join_lines(&texts).replace('|', "\\|");
    if !text.is_empty() && lines.iter().all(|l| l.bold) {
        format!("**{text}**")
    } else {
        text
    }
}

/// Turns rows of cells into a table. A row with nothing in the first column
/// carries on the cells of the row above, wrapped onto a second line.
fn table_of(rows: &[Vec<Line>]) -> Laid {
    let columns = columns_of(rows.iter().filter(|r| is_table_row(r)));
    let column = |line: &Line| {
        columns
            .iter()
            .rposition(|&left| left <= line.left + COLUMN_SLACK / 2.0)
            .unwrap_or(0)
    };
    let mut cells: Vec<Vec<Vec<Line>>> = Vec::new();
    for row in rows {
        let mut placed: Vec<Vec<Line>> = vec![Vec::new(); columns.len()];
        for line in row {
            placed[column(line)].push(line.clone());
        }
        match cells.last_mut() {
            Some(last) if placed[0].is_empty() => {
                for (into, lines) in last.iter_mut().zip(placed) {
                    into.extend(lines);
                }
            }
            _ => cells.push(placed),
        }
    }
    Laid::Table(
        cells
            .iter()
            .map(|row| row.iter().map(|lines| cell_text(lines)).collect())
            .collect(),
    )
}

/// Finds tables: runs of adjacent blocks whose rows hold cells lining up in
/// two or more columns. Rows in every other block join into single lines.
fn tabulate(blocks: Vec<Block>) -> Vec<Laid> {
    let mut out: Vec<Laid> = Vec::new();
    let mut run: Vec<Vec<Line>> = Vec::new();
    let flush = |run: &mut Vec<Vec<Line>>, out: &mut Vec<Laid>| {
        let table_rows = run.iter().filter(|r| is_table_row(r)).count();
        // kiln: prose with a few split runs (a section number set apart, inline math) is
        // not a table. Most rows must hold cells, or carry a cell on from the row above
        // (a lone run indented past the first column).
        let first = run.iter().flatten().map(|l| l.left).fold(f32::MAX, f32::min);
        let carried = run.iter().filter(|r| r.len() == 1 && r[0].left > first + COLUMN_SLACK).count();
        let mostly_cells = (table_rows + carried) * 3 >= run.len() * 2;
        if table_rows >= 2 && mostly_cells && columns_of(run.iter().filter(|r| is_table_row(r))).len() >= 2 {
            out.push(table_of(run));
        } else if !run.is_empty() {
            out.push(Laid::Text(run.iter().map(|row| join_row(row)).collect()));
        }
        run.clear();
    };
    for block in blocks {
        let lines = match block {
            Block::Text(lines) => lines,
            Block::Image(id) => {
                flush(&mut run, &mut out);
                out.push(Laid::Image(id));
                continue;
            }
            Block::Note(text) => {
                flush(&mut run, &mut out);
                out.push(Laid::Note(text));
                continue;
            }
        };
        let rows = rows_of(&lines);
        if rows.iter().any(|r| is_table_row(r)) {
            // A table's rows sit close together; a block far below starts afresh.
            let adjacent = match (run.last(), rows.first()) {
                (Some(prev), Some(first)) => first[0].top - prev[0].top < prev[0].size * 4.0,
                _ => false,
            };
            if !adjacent {
                flush(&mut run, &mut out);
            }
            run.extend(rows);
            continue;
        }
        flush(&mut run, &mut out);
        out.push(Laid::Text(rows.iter().map(|row| join_row(row)).collect()));
    }
    flush(&mut run, &mut out);
    out
}

/// Text and images in reading order, with paragraphs split and rejoined.
fn arrange(blocks: Vec<Laid>, spacing: Spacing) -> Vec<Laid> {
    let split = blocks
        .into_iter()
        .flat_map(|block| match block {
            Laid::Text(lines) => split_by_size(lines)
                .into_iter()
                .flat_map(|group| split_by_gap(group, spacing))
                .map(Laid::Text)
                .collect(),
            other => vec![other],
        })
        .collect();
    merge_wrapped(split, spacing)
}

/// A rendered block of markdown, with the lines it came from (none for images, code and tables).
struct Piece {
    md: String,
    list: bool,
    lines: Vec<Line>,
}

impl Piece {
    fn bare(md: String) -> Self {
        Piece {
            md,
            list: false,
            lines: Vec::new(),
        }
    }
}

fn table_markdown(rows: &[Vec<String>]) -> String {
    let row = |cells: &[String]| format!("| {} |", cells.join(" | "));
    let Some((head, body)) = rows.split_first() else {
        return String::new();
    };
    let rule: Vec<String> = head.iter().map(|_| "---".to_owned()).collect();
    std::iter::once(row(head))
        .chain(std::iter::once(row(&rule)))
        .chain(body.iter().map(|r| row(r)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Centered text: every span's middle is the page's middle, and some span is
/// short enough for that to mean something. Spans are (left, right).
fn is_centered(spans: &[(f32, f32)], measure: f32) -> bool {
    !spans.is_empty()
        && spans
            .iter()
            .all(|(l, r)| ((l + r) / 2.0 - 0.5).abs() <= CENTER_SLACK)
        && spans
            .iter()
            .any(|(l, r)| r - l < measure * CENTER_MAX_WIDTH)
}

/// Joins pieces into the page's markdown. List items in a row form one list.
/// Centered text goes in a `<div align="center">` block, which the viewer
/// draws centered; a centered list is judged as a whole, since its items are
/// aligned with each other inside the centered column.
fn join_pieces(pieces: &[Piece], measure: f32) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let mut end = i + 1;
        if pieces[i].list {
            while end < pieces.len() && pieces[end].list {
                end += 1;
            }
        }
        let run = &pieces[i..end];
        i = end;
        let md = run
            .iter()
            .map(|p| p.md.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let lines: Vec<&Line> = run.iter().flat_map(|p| &p.lines).collect();
        let spans: Vec<(f32, f32)> = if run[0].list {
            let left = lines.iter().map(|l| l.left).fold(f32::MAX, f32::min);
            let right = lines.iter().map(|l| l.right).fold(f32::MIN, f32::max);
            vec![(left, right)]
        } else {
            lines.iter().map(|l| (l.left, l.right)).collect()
        };
        if !lines.is_empty() && is_centered(&spans, measure) {
            out.push(format!("<div align=\"center\">\n{md}\n</div>"));
        } else {
            out.push(md);
        }
    }
    out.join("\n\n")
}

/// A rectangle on the page, in PDF points.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Region {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Region {
    fn near(self, other: Region) -> bool {
        self.x0 - FIGURE_GAP <= other.x1
            && other.x0 - FIGURE_GAP <= self.x1
            && self.y0 - FIGURE_GAP <= other.y1
            && other.y0 - FIGURE_GAP <= self.y1
    }

    fn overlaps(self, other: Region) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }

    fn union(self, other: Region) -> Region {
        Region {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn width(self) -> f32 {
        self.x1 - self.x0
    }

    fn height(self) -> f32 {
        self.y1 - self.y0
    }

    /// Where a line sits on a page `width` points wide.
    fn of_line(line: &Line, width: f32) -> Region {
        Region {
            x0: line.left * width,
            y0: line.top,
            x1: line.right * width,
            y1: line.top + line.size,
        }
    }

    fn holds_middle_of(self, line: Region) -> bool {
        let (x, y) = ((line.x0 + line.x1) / 2.0, (line.y0 + line.y1) / 2.0);
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

/// Vector drawings (diagrams, charts) on a page, to show as images. Shapes
/// that touch or nearly touch group into one drawing. A lone box is a shaded
/// panel and a page-sized one a backdrop, not drawings; a group touching long
/// lines of text is a boxed panel of prose, or icons beside paragraphs.
fn figure_regions(paths: &[Region], lines: &[Line], width: f32, height: f32) -> Vec<Region> {
    let mut groups: Vec<(Region, usize)> = Vec::new();
    for &path in paths {
        let (w, h) = (path.width(), path.height());
        if w < MIN_SHAPE_SIZE || h < MIN_SHAPE_SIZE || w * h > width * height * 0.5 {
            continue;
        }
        let mut group = (path, 1);
        groups.retain(|&(region, shapes)| {
            if region.near(group.0) {
                group = (region.union(group.0), shapes + group.1);
                false
            } else {
                true
            }
        });
        groups.push(group);
    }
    // Arrows and connectors are too thin to be shapes, but one touching two
    // groups joins them into one drawing.
    for &path in paths {
        let thin = path.width() < MIN_SHAPE_SIZE || path.height() < MIN_SHAPE_SIZE;
        if !thin || path.width().max(path.height()) > width * 0.5 {
            continue;
        }
        let touched: Vec<usize> = (0..groups.len())
            .filter(|&g| groups[g].0.near(path))
            .collect();
        if let [first, rest @ ..] = touched.as_slice()
            && !rest.is_empty()
        {
            for &g in rest.iter().rev() {
                let (region, shapes) = groups.remove(g);
                groups[*first] = (groups[*first].0.union(region), groups[*first].1 + shapes);
            }
        }
    }
    // Growing a group can bring it near one passed over earlier.
    'merge: loop {
        for i in 0..groups.len() {
            for j in i + 1..groups.len() {
                if groups[i].0.near(groups[j].0) {
                    let (region, shapes) = groups.remove(j);
                    groups[i] = (groups[i].0.union(region), groups[i].1 + shapes);
                    continue 'merge;
                }
            }
        }
        break;
    }
    let placed: Vec<(Region, usize)> = lines
        .iter()
        .map(|l| (Region::of_line(l, width), l.text.trim().chars().count()))
        .collect();
    groups
        .into_iter()
        .filter(|&(_, shapes)| shapes >= MIN_FIGURE_SHAPES)
        .map(|(r, _)| Region {
            x0: r.x0 - 2.0,
            y0: r.y0 - 2.0,
            x1: r.x1 + 2.0,
            y1: r.y1 + 2.0,
        })
        // Labels that poke out of the shapes, or sit just outside them, still belong to the drawing.
        .map(|region| {
            let reach = Region {
                x0: region.x0 - LABEL_REACH,
                y0: region.y0 - LABEL_REACH,
                x1: region.x1 + LABEL_REACH,
                y1: region.y1 + LABEL_REACH,
            };
            placed
                .iter()
                .filter(|&&(line, len)| len <= MAX_LABEL_LENGTH && line.overlaps(reach))
                .fold(region, |grown, &(line, _)| grown.union(line))
        })
        .filter(|region| region.width() >= MIN_IMAGE_SIZE && region.height() >= MIN_IMAGE_SIZE)
        .filter(|region| {
            !placed
                .iter()
                .any(|&(line, len)| len > MAX_LABEL_LENGTH && line.overlaps(*region))
        })
        .collect()
}

/// Learns body size, heading sizes, line pitch, measure and running headers
/// from a sample of pages. Body text is the most common size; larger sizes
/// become headings ranked by size. Text no bigger than body on at least half
/// the sampled pages is a running header or footer.
pub fn analyze(pages: &[Vec<Block>]) -> Layout {
    let text_lines = || {
        pages.iter().flatten().flat_map(|b| match b {
            Block::Text(lines) => lines.as_slice(),
            _ => &[],
        })
    };
    let mut sizes = Tally::new();
    for line in text_lines() {
        sizes.add(half_points(line.size), line.text.chars().count());
    }
    let body = sizes.most_common().map_or(0.0, |k| k as f32 / 2.0);
    let spacing = Spacing {
        body,
        pitch: line_pitch(pages),
    };

    let mut repeats: HashMap<String, usize> = HashMap::new();
    for page in pages {
        let laid = page
            .iter()
            .map(|b| match b {
                Block::Text(lines) => Laid::Text(join_rows(lines)),
                Block::Image(id) => Laid::Image(id.clone()),
                Block::Note(text) => Laid::Note(text.clone()),
            })
            .collect();
        let seen: HashSet<String> = arrange(laid, spacing)
            .iter()
            .filter_map(|b| match b {
                // A title repeated on a cover is not a running header.
                Laid::Text(lines) if block_size(lines) <= body + 0.5 => {
                    Some(running_key(&block_text(lines)))
                }
                _ => None,
            })
            .collect();
        for key in seen {
            *repeats.entry(key).or_default() += 1;
        }
    }
    let running = if pages.len() >= 3 {
        repeats
            .into_iter()
            .filter(|(key, count)| {
                key.chars().count() < 80 && *count as f32 >= pages.len() as f32 * 0.5
            })
            .map(|(key, _)| key)
            .collect()
    } else {
        HashSet::new()
    };

    // Jitter makes one heading size read as two; the larger stands for both.
    let mut candidates: Vec<f32> = sizes
        .0
        .iter()
        .map(|&(k, _)| k as f32 / 2.0)
        .filter(|&s| s >= body * 1.15)
        .collect();
    candidates.sort_by(|a, b| b.total_cmp(a));
    let mut heading_sizes: Vec<f32> = Vec::new();
    for size in candidates {
        if !heading_sizes.iter().any(|&s| same_size(s, size)) {
            heading_sizes.push(size);
        }
    }

    let mut widths = Tally::new();
    for line in text_lines() {
        if same_size(line.size, body) {
            widths.add(((line.right - line.left) * 100.0).round() as i32, 1);
        }
    }
    let measure = widths.most_common().map_or(1.0, |w| w as f32 / 100.0);
    Layout {
        body,
        heading_sizes,
        pitch: spacing.pitch,
        running,
        measure,
    }
}

/// Turns pages into markdown using a layout learned by `analyze`.
pub fn render(pages: &[Vec<Block>], layout: &Layout) -> String {
    let spacing = Spacing {
        body: layout.body,
        pitch: layout.pitch,
    };
    let furniture = |text: &str| {
        text.is_empty() || layout.running.contains(&running_key(text)) || PAGE_LABEL.is_match(text)
    };
    let mut pieces: Vec<Piece> = Vec::new();
    // Back-to-back code blocks gather here and print as one fence.
    let mut code: Vec<String> = Vec::new();
    let flush_code = |code: &mut Vec<String>, pieces: &mut Vec<Piece>| {
        if !code.is_empty() {
            pieces.push(Piece::bare(fenced(&code.join("\n\n"))));
        }
        code.clear();
    };
    for page in pages {
        // Headers and footers go before tables are found, so they don't join one as a row.
        let kept: Vec<Block> = page
            .iter()
            .filter(|b| match b {
                Block::Text(lines) => !furniture(&collapse_leaders(&block_text(&join_rows(lines)))),
                _ => true,
            })
            .cloned()
            .collect();
        for block in arrange(tabulate(kept), spacing) {
            let lines = match block {
                // Code is set no bigger than body text; a large monospace line is a title.
                Laid::Text(lines)
                    if lines.iter().all(|l| l.mono) && block_size(&lines) <= layout.body =>
                {
                    code.push(code_text(&lines));
                    continue;
                }
                Laid::Text(lines) => lines,
                Laid::Image(id) => {
                    flush_code(&mut code, &mut pieces);
                    pieces.push(Piece::bare(format!("*[figure {id}]*")));
                    continue;
                }
                Laid::Note(text) => {
                    flush_code(&mut code, &mut pieces);
                    pieces.push(Piece::bare(format!("> *{text}*")));
                    continue;
                }
                Laid::Table(rows) => {
                    flush_code(&mut code, &mut pieces);
                    pieces.push(Piece::bare(table_markdown(&rows)));
                    continue;
                }
            };
            flush_code(&mut code, &mut pieces);
            let text = collapse_leaders(&block_text(&lines));
            if furniture(&text) {
                continue;
            }
            let size = block_size(&lines);
            let level = layout
                .heading_sizes
                .iter()
                .position(|&s| same_size(s, size));
            let length = text.chars().count();
            let piece = if CAPTION.is_match(&text) {
                Piece {
                    md: format!("*{}*", text.replace('*', "\\*")),
                    list: false,
                    lines,
                }
            } else if let Some(level) = level.filter(|_| length < 200 && !BULLET.is_match(&text)) {
                Piece {
                    md: format!("{} {text}", "#".repeat((level + 1).min(3))),
                    list: false,
                    lines,
                }
            } else if lines.iter().all(|l| l.bold)
                && length < 100
                && !BULLET.is_match(&text)
                && !ORDERED.is_match(&text)
            {
                Piece {
                    md: format!("#### {text}"),
                    list: false,
                    lines,
                }
            } else {
                let (md, list) = paragraph_markdown(&lines);
                // A paragraph set wholly in italics (a stated question, a pull quote) keeps them.
                let italic = !list && lines.iter().all(|l| l.italic) && !md.contains('*');
                Piece {
                    md: if italic { format!("*{md}*") } else { md },
                    list,
                    lines,
                }
            };
            pieces.push(piece);
        }
    }
    flush_code(&mut code, &mut pieces);
    join_pieces(&pieces, layout.measure)
}

/// Analyze and render in one step, for documents already fully read.
pub fn to_markdown(pages: &[Vec<Block>]) -> String {
    render(pages, &analyze(pages))
}

/// Indexes of `count` pages spread evenly across a document of `total` pages.
fn sample_pages(total: usize, count: usize) -> Vec<usize> {
    if total <= count {
        return (0..total).collect();
    }
    (0..count).map(|i| i * total / count).collect()
}

/// A run of characters on one line in one style, as PDFium hands them over.
struct Run {
    text: String,
    size: f32,
    font: String,
    bold: bool,
    italic: bool,
    mono: usize,
    all: usize,
    top: f32,
    left: f32,
    right: f32,
    baseline: f32,
    bottom: f32,
}

impl Run {
    fn line(self, width: f32) -> Line {
        Line {
            size: round_half(self.size),
            bold: self.bold || BOLD_FONT_NAME.is_match(&self.font),
            italic: self.italic || ITALIC_FONT_NAME.is_match(&self.font),
            top: self.top,
            left: self.left / width,
            right: self.right / width,
            mono: self.all > 0 && self.mono as f32 >= self.all as f32 * MONO_SHARE,
            text: self.text,
        }
    }
}

/// Image and vector-path boxes on a page (top-down points), looking inside forms.
fn shapes(objects: PdfPageObjectsIterator, height: f32, images: &mut Vec<Region>, paths: &mut Vec<Region>, depth: usize) {
    for object in objects {
        let kind = object.object_type();
        if kind == PdfPageObjectType::XObjectForm {
            if let Some(form) = object.as_x_object_form_object() {
                if depth < 4 {
                    shapes(form.iter(), height, images, paths, depth + 1);
                }
            }
            continue;
        }
        if kind != PdfPageObjectType::Image && kind != PdfPageObjectType::Path {
            continue;
        }
        let Ok(q) = object.bounds() else { continue };
        let r = q.to_rect();
        let region = Region { x0: r.left().value, y0: height - r.top().value, x1: r.right().value, y1: height - r.bottom().value };
        if kind == PdfPageObjectType::Image { images.push(region) } else { paths.push(region) }
    }
}

/// Reads one page into blocks, the way leaf's MuPDF reader does: each visual line is a
/// block, its runs split where a wide gap sets cells apart; images and drawings become
/// figure markers. Characters come in content order, so columns stay whole.
fn read_page(document: &PdfDocument, i: usize) -> Result<Vec<Block>, PdfiumError> {
    read_page_figures(document, i).map(|(blocks, _)| blocks)
}

/// A figure on a page: its marker id and where it sits (top-down points).
type Figure = (String, Region);

fn read_page_figures(document: &PdfDocument, i: usize) -> Result<(Vec<Block>, Vec<Figure>), PdfiumError> {
    let page = document.pages().get(i as PdfPageIndex)?;
    let (width, height) = (page.width().value.max(1.0), page.height().value.max(1.0));
    let text = page.text()?;
    let mut rows: Vec<(f32, Vec<Run>)> = Vec::new();
    let mut row: Vec<Run> = Vec::new();
    let mut pending_space = false;
    let flush_row = |row: &mut Vec<Run>, rows: &mut Vec<(f32, Vec<Run>)>| {
        row.retain(|r| !r.text.trim().is_empty());
        if let Some(first) = row.first() {
            rows.push((first.top, std::mem::take(row)));
        }
        row.clear();
    };
    for ch in text.chars().iter() {
        let Some(c) = ch.unicode_char() else { continue };
        // PDFium's own line breaks split inline maths from its line; where a line
        // really ends is decided below, from where the next character sits.
        if c == '\n' || c == '\r' {
            pending_space = true;
            continue;
        }
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        // PDFium marks a hyphen that breaks a word at the line end with U+0002.
        let c = if c == '\u{2}' { '-' } else { c };
        // Rotated text (an arXiv stamp down the margin, axis labels) isn't body text.
        if ch.angle_radians().is_ok_and(|a| a.abs() > 0.1 && (a - std::f32::consts::TAU).abs() > 0.1) {
            continue;
        }
        let Ok(b) = ch.loose_bounds() else { continue };
        let size = ch.scaled_font_size().value.max(1.0);
        let (left, right, top, bottom) = (b.left().value, b.right().value, height - b.top().value, height - b.bottom().value);
        let baseline = ch.origin_y().map(|y| height - y.value).unwrap_or(height - b.bottom().value);
        let font = ch.font_name();
        let bold = ch.font_weight().is_some_and(|w| matches!(w, PdfFontWeight::Weight600 | PdfFontWeight::Weight700Bold | PdfFontWeight::Weight800 | PdfFontWeight::Weight900)) || ch.font_is_bold_reenforced();
        let italic = ch.font_is_italic();
        let mono = ch.font_is_fixed_pitch() || MONO_FONT_NAME.is_match(&font);
        // A new line: the baseline moved by more than a superscript does, or the text ran back left.
        if let Some(last) = row.last() {
            // Inline maths (a root, a fraction, sub- and superscripts) sits off the
            // baseline but overlaps the line's height; the next line doesn't.
            let overlap = bottom.min(last.bottom) - top.max(last.top);
            let moved = (baseline - last.baseline).abs() > last.size.max(size) * 0.6 && overlap < (bottom - top).min(last.bottom - last.top) * 0.3;
            let back = left < last.right - last.size.max(size) * 2.0;
            if moved || back {
                flush_row(&mut row, &mut rows);
                pending_space = false;
            }
        }
        // Cells and columns are set apart by a wide gap; otherwise the line goes on.
        let gap = row.last().map(|r| left - r.right).unwrap_or(f32::MAX);
        match row.last_mut() {
            Some(r) if gap <= r.size.max(size) * 1.2 => {
                if pending_space || gap > size * 0.15 {
                    r.text.push(' ');
                }
                r.text.push(c);
                r.right = r.right.max(right);
                r.top = r.top.min(top);
                r.bottom = r.bottom.max(bottom);
                r.all += 1;
                r.mono += mono as usize;
            }
            _ => row.push(Run { text: c.to_string(), size, font, bold, italic, mono: mono as usize, all: 1, top, left, right, baseline, bottom }),
        }
        pending_space = false;
    }
    flush_row(&mut row, &mut rows);

    let (mut images, mut paths) = (Vec::new(), Vec::new());
    shapes(page.objects().iter(), height, &mut images, &mut paths, 0);
    let all_lines: Vec<Line> = rows.iter().flat_map(|(_, runs)| runs.iter().map(|r| Line { text: r.text.clone(), size: r.size, bold: false, italic: false, top: r.top, left: r.left / width, right: r.right / width, mono: false })).collect();
    let regions = figure_regions(&paths, &all_lines, width, height);
    let in_figure = |line: &Line| regions.iter().any(|r| r.holds_middle_of(Region::of_line(line, width)));
    let mut placed: Vec<(f32, Block)> = Vec::new();
    for (top, runs) in rows {
        let lines: Vec<Line> = runs.into_iter().map(|r| r.line(width)).filter(|l| !in_figure(l)).collect();
        if !lines.is_empty() {
            placed.push((top, Block::Text(lines)));
        }
    }
    let mut figures: Vec<Figure> = Vec::new();
    for (n, r) in images.iter().enumerate() {
        if r.width() >= MIN_IMAGE_SIZE && r.height() >= MIN_IMAGE_SIZE && !regions.iter().any(|g| g.overlaps(*r)) {
            figures.push((format!("p{}-{}", i + 1, n + 1), *r));
        }
    }
    for (n, region) in regions.iter().enumerate() {
        figures.push((format!("p{}-drawing-{}", i + 1, n + 1), *region));
    }
    for (id, region) in &figures {
        let at = placed.iter().position(|(t, _)| *t >= region.y0).unwrap_or(placed.len());
        placed.insert(at, (region.y0, Block::Image(id.clone())));
    }
    Ok((placed.into_iter().map(|(_, b)| b).collect(), figures))
}

/// One malformed page must not lose the whole document: note it and keep going.
fn safe_read_page(document: &PdfDocument, i: usize) -> Vec<Block> {
    read_page(document, i).unwrap_or_else(|e| vec![Block::Note(format!("Page {} could not be read ({e}).", i + 1))])
}

/// Render one original PDF page for the Files preview without reflowing its text.
pub fn preview_page(path: &Path, index: usize) -> Result<(usize, usize, crate::pic::Pic), String> {
    let engine = crate::pdfium::engine()?;
    let document = engine.load_pdf_from_file(path, None)
        .map_err(|e| format!("Can't open PDF ({e}); it may be encrypted or damaged"))?;
    let pages = document.pages().len().max(0) as usize;
    if pages == 0 {
        return Err("This PDF has no pages".into());
    }
    let index = index.min(pages - 1);
    let page = document.pages().get(index as PdfPageIndex).map_err(|e| e.to_string())?;
    let side = page.width().value.max(page.height().value);
    let max_side = crate::pic::max_pdf_side();
    let scale = (max_side as f32 / side.max(1.0)).min(6.0);
    let config = PdfRenderConfig::new().scale_page_by_factor(scale)
        .render_form_data(true).set_clear_color(PdfColor::WHITE);
    let bitmap = page.render_with_config(&config).map_err(|e| format!("Can't render page {} ({e})", index + 1))?;
    let pic = crate::pic::Pic::from_rgba_at(bitmap.width() as u32, bitmap.height() as u32, &bitmap.as_rgba_bytes(), [255; 3], max_side)
        .ok_or_else(|| format!("Page {} returned an empty image", index + 1))?;
    Ok((index, pages, pic.for_terminal()))
}

fn run_tool(candidates: &[&str], args: &[&str]) -> Option<std::process::Output> {
    for bin in candidates {
        match std::process::Command::new(bin).args(args).output() {
            Ok(out) => return Some(out),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
    }
    None
}

pub fn copyable_text(path: &Path) -> Result<String, String> {
    if let Ok(engine) = crate::pdfium::engine() {
        let doc = engine.load_pdf_from_file(path, None).map_err(|e| e.to_string())?;
        let mut pages = Vec::new();
        for i in 0..doc.pages().len() {
            let page = doc.pages().get(i).map_err(|e| e.to_string())?;
            pages.push(page.text().map_err(|e| e.to_string())?.all());
        }
        return Ok(pages.join("\n\n"));
    }
    let path = path.to_str().ok_or("PDF path isn't UTF-8")?;
    let out = run_tool(&["pdftotext", "/opt/homebrew/bin/pdftotext", "/usr/local/bin/pdftotext"],
        &["-enc", "UTF-8", "-nopgbrk", path, "-"]);
    #[cfg(target_os = "macos")]
    let out = out.or_else(|| run_tool(&["/usr/bin/swift"], &["-e", r#"
import Foundation
import PDFKit
guard let pdf = PDFDocument(url: URL(fileURLWithPath: CommandLine.arguments[1])), !pdf.isLocked else { exit(1) }
print(pdf.string ?? "", terminator: "")
"#, path]));
    let out = out.ok_or("no PDF text reader available")?;
    if !out.status.success() {
        return Err("couldn't extract text from this PDF".into());
    }
    String::from_utf8(out.stdout).map_err(|_| "PDF reader returned invalid text".into())
}

fn poppler_preview_page(path: &Path, index: usize) -> Option<Result<(usize, usize, crate::pic::Pic), String>> {
    let path_str = path.to_str()?;
    let info = run_tool(&["pdfinfo", "/opt/homebrew/bin/pdfinfo", "/usr/local/bin/pdfinfo"], &[path_str])?;
    if !info.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&info.stdout);
    let pages: usize = text
        .lines()
        .find_map(|l| l.strip_prefix("Pages:")?.trim().parse().ok())?;
    if pages == 0 {
        return Some(Err("This PDF has no pages".into()));
    }
    let page = index.min(pages - 1);
    let page_arg = (page + 1).to_string();
    let dpi = if crate::pic::kitty() { "180" } else { "96" };
    let ppm = run_tool(
        &["pdftoppm", "/opt/homebrew/bin/pdftoppm", "/usr/local/bin/pdftoppm"],
        &["-png", "-r", dpi, "-f", &page_arg, "-l", &page_arg, path_str],
    )?;
    if !ppm.status.success() || ppm.stdout.is_empty() {
        let err = String::from_utf8_lossy(&ppm.stderr).trim().to_string();
        return Some(Err(if err.is_empty() {
            format!("Can't render page {}", page + 1)
        } else {
            format!("Can't render PDF ({err})")
        }));
    }
    Some(
        crate::pic::Pic::decode_at(&ppm.stdout, [255; 3], crate::pic::max_pdf_side())
            .map(|p| (page, pages, p.for_terminal()))
            .ok_or_else(|| format!("Page {} returned an empty image", page + 1)),
    )
}

#[cfg(target_os = "macos")]
fn pdfkit_preview_page(path: &Path, index: usize) -> Option<Result<(usize, usize, crate::pic::Pic), String>> {
    const SCRIPT: &str = r#"
import Foundation
import PDFKit
import AppKit
let args = CommandLine.arguments
guard args.count >= 4,
      let doc = PDFDocument(url: URL(fileURLWithPath: args[1])) else {
    FileHandle.standardError.write("Can't open PDF\n".data(using: .utf8)!)
    exit(2)
}
let total = doc.pageCount
guard total > 0 else {
    FileHandle.standardError.write("This PDF has no pages\n".data(using: .utf8)!)
    exit(3)
}
let req = Int(args[2]) ?? 0
let maxSide = Double(args[3]) ?? 720.0
let idx = min(max(req, 0), total - 1)
guard let page = doc.page(at: idx) else {
    exit(4)
}
let box = page.bounds(for: .cropBox)
let rot = ((page.rotation % 360) + 360) % 360
let bw = (rot == 90 || rot == 270) ? Double(box.height) : Double(box.width)
let bh = (rot == 90 || rot == 270) ? Double(box.width) : Double(box.height)
let scale = min(maxSide / max(bw, bh, 1.0), 4.0)
let w = max(Int((bw * scale).rounded()), 1)
let h = max(Int((bh * scale).rounded()), 1)
let thumb = page.thumbnail(of: NSSize(width: w, height: h), for: .cropBox)
guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h,
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
), let ctx = NSGraphicsContext(bitmapImageRep: rep) else {
    exit(5)
}
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = ctx
NSColor.white.setFill()
NSRect(x: 0, y: 0, width: w, height: h).fill()
thumb.draw(in: NSRect(x: 0, y: 0, width: w, height: h))
NSGraphicsContext.restoreGraphicsState()
guard let png = rep.representation(using: .png, properties: [:]) else {
    exit(6)
}
FileHandle.standardOutput.write("\(total)\n".data(using: .utf8)!)
FileHandle.standardOutput.write(png)
"#;
    let path_str = path.to_str()?;
    let idx_str = index.to_string();
    let side = crate::pic::max_pdf_side();
    let max_side = side.to_string();
    let out = run_tool(&["/usr/bin/swift"], &["-e", SCRIPT, path_str, &idx_str, &max_side])?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return (!msg.is_empty()).then_some(Err(msg));
    }
    let nl = out.stdout.iter().position(|&b| b == b'\n')?;
    let pages: usize = std::str::from_utf8(&out.stdout[..nl]).ok()?.trim().parse().ok()?;
    if pages == 0 {
        return Some(Err("This PDF has no pages".into()));
    }
    let page = index.min(pages - 1);
    let png = &out.stdout[nl + 1..];
    Some(
        crate::pic::Pic::decode_at(png, [255; 3], side)
            .map(|p| (page, pages, p.for_terminal()))
            .ok_or_else(|| format!("Page {} returned an empty image", page + 1)),
    )
}

#[cfg(not(target_os = "macos"))]
fn pdfkit_preview_page(_path: &Path, _index: usize) -> Option<Result<(usize, usize, crate::pic::Pic), String>> {
    None
}

pub fn local_preview_page(path: &Path, index: usize) -> Option<Result<(usize, usize, crate::pic::Pic), String>> {
    poppler_preview_page(path, index).or_else(|| pdfkit_preview_page(path, index))
}

pub struct PdfOpen {
    pub dims: Vec<(u32, u32)>,
    pub page0: crate::pic::Pic,
}

fn pdfium_render_doc_page(document: &PdfDocument, index: usize) -> Result<crate::pic::Pic, String> {
    let page = document.pages().get(index as PdfPageIndex).map_err(|e| e.to_string())?;
    let side = page.width().value.max(page.height().value);
    let max_side = crate::pic::max_pdf_side();
    let scale = (max_side as f32 / side.max(1.0)).min(6.0);
    let config = PdfRenderConfig::new()
        .scale_page_by_factor(scale)
        .render_form_data(true)
        .set_clear_color(PdfColor::WHITE);
    let bitmap = page.render_with_config(&config).map_err(|e| format!("Can't render page {} ({e})", index + 1))?;
    crate::pic::Pic::from_rgba_at(bitmap.width() as u32, bitmap.height() as u32, &bitmap.as_rgba_bytes(), [255; 3], max_side)
        .map(|p| p.for_terminal())
        .ok_or_else(|| format!("Page {} returned an empty image", index + 1))
}

fn parse_pdfinfo_dims(text: &str) -> Option<(usize, Vec<(u32, u32)>)> {
    let pages: usize = text.lines().find_map(|l| l.strip_prefix("Pages:")?.trim().parse().ok())?;
    if pages == 0 {
        return Some((0, Vec::new()));
    }
    let mut default_size = (612u32, 792u32);
    if let Some(line) = text.lines().find(|l| l.starts_with("Page size:")) {
        if let Some((w, h)) = parse_dims_pair(line.trim_start_matches("Page size:")) {
            default_size = (w, h);
        }
    }
    let mut dims = vec![default_size; pages];
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("Page") else { continue };
        let Some((num_part, size_part)) = rest.split_once("size:") else { continue };
        let Ok(n) = num_part.trim().parse::<usize>() else { continue };
        if let Some(p) = n.checked_sub(1).filter(|&p| p < pages) {
            if let Some(sz) = parse_dims_pair(size_part) {
                dims[p] = sz;
            }
        }
    }
    Some((pages, dims))
}

fn parse_dims_pair(raw: &str) -> Option<(u32, u32)> {
    let (left, right) = raw.split_once('x')?;
    let w: f32 = left.split_whitespace().next()?.parse().ok()?;
    let h: f32 = right.split_whitespace().next()?.parse().ok()?;
    Some((w.round().max(1.0) as u32, h.round().max(1.0) as u32))
}

fn poppler_render_single(path_str: &str, page: usize) -> Option<Result<crate::pic::Pic, String>> {
    let page_arg = (page + 1).to_string();
    let dpi = if crate::pic::kitty() { "180" } else { "96" };
    let ppm = run_tool(
        &["pdftoppm", "/opt/homebrew/bin/pdftoppm", "/usr/local/bin/pdftoppm"],
        &["-png", "-r", dpi, "-f", &page_arg, "-l", &page_arg, path_str],
    )?;
    if !ppm.status.success() || ppm.stdout.is_empty() {
        let err = String::from_utf8_lossy(&ppm.stderr).trim().to_string();
        return Some(Err(if err.is_empty() {
            format!("Can't render page {}", page + 1)
        } else {
            format!("Can't render PDF ({err})")
        }));
    }
    Some(
        crate::pic::Pic::decode_at(&ppm.stdout, [255; 3], crate::pic::max_pdf_side())
            .map(|p| p.for_terminal())
            .ok_or_else(|| format!("Page {} returned an empty image", page + 1)),
    )
}

fn poppler_open_book(path: &Path) -> Option<Result<PdfOpen, String>> {
    let path_str = path.to_str()?;
    let info = run_tool(&["pdfinfo", "/opt/homebrew/bin/pdfinfo", "/usr/local/bin/pdfinfo"], &["-f", "1", "-l", "200", path_str])?;
    if !info.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&info.stdout);
    let (pages, dims) = parse_pdfinfo_dims(&text)?;
    if pages == 0 {
        return Some(Err("This PDF has no pages".into()));
    }
    let page0 = match poppler_render_single(path_str, 0)? {
        Ok(p) => p,
        Err(e) => return Some(Err(e)),
    };
    Some(Ok(PdfOpen { dims, page0 }))
}

#[cfg(target_os = "macos")]
fn pdfkit_open_book(path: &Path) -> Option<Result<PdfOpen, String>> {
    const SCRIPT: &str = r#"
import Foundation
import PDFKit
import AppKit
let args = CommandLine.arguments
guard args.count >= 3,
      let doc = PDFDocument(url: URL(fileURLWithPath: args[1])) else {
    FileHandle.standardError.write("Can't open PDF\n".data(using: .utf8)!)
    exit(2)
}
let total = doc.pageCount
guard total > 0 else {
    FileHandle.standardError.write("This PDF has no pages\n".data(using: .utf8)!)
    exit(3)
}
let maxSide = Double(args[2]) ?? 720.0
var sizes: [String] = []
sizes.reserveCapacity(total)
for i in 0..<total {
    if let p = doc.page(at: i) {
        let box = p.bounds(for: .cropBox)
        let rot = ((p.rotation % 360) + 360) % 360
        let bw = (rot == 90 || rot == 270) ? Double(box.height) : Double(box.width)
        let bh = (rot == 90 || rot == 270) ? Double(box.width) : Double(box.height)
        sizes.append("\(max(Int(bw.rounded()), 1))x\(max(Int(bh.rounded()), 1))")
    } else {
        sizes.append("612x792")
    }
}
guard let page = doc.page(at: 0) else { exit(4) }
let box = page.bounds(for: .cropBox)
let rot = ((page.rotation % 360) + 360) % 360
let bw = (rot == 90 || rot == 270) ? Double(box.height) : Double(box.width)
let bh = (rot == 90 || rot == 270) ? Double(box.width) : Double(box.height)
let scale = min(maxSide / max(bw, bh, 1.0), 4.0)
let w = max(Int((bw * scale).rounded()), 1)
let h = max(Int((bh * scale).rounded()), 1)
let thumb = page.thumbnail(of: NSSize(width: w, height: h), for: .cropBox)
guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h,
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
), let ctx = NSGraphicsContext(bitmapImageRep: rep) else { exit(5) }
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = ctx
NSColor.white.setFill()
NSRect(x: 0, y: 0, width: w, height: h).fill()
thumb.draw(in: NSRect(x: 0, y: 0, width: w, height: h))
NSGraphicsContext.restoreGraphicsState()
guard let png = rep.representation(using: .png, properties: [:]) else { exit(6) }
FileHandle.standardOutput.write("\(sizes.joined(separator: ","))\n".data(using: .utf8)!)
FileHandle.standardOutput.write(png)
"#;
    let path_str = path.to_str()?;
    let side = crate::pic::max_pdf_side();
    let max_side = side.to_string();
    let out = run_tool(&["/usr/bin/swift"], &["-e", SCRIPT, path_str, &max_side])?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return (!msg.is_empty()).then_some(Err(msg));
    }
    let nl = out.stdout.iter().position(|&b| b == b'\n')?;
    let header = std::str::from_utf8(&out.stdout[..nl]).ok()?;
    let dims: Vec<(u32, u32)> = header
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let (w, h) = part.split_once('x').unwrap_or(("612", "792"));
            (w.parse().unwrap_or(612), h.parse().unwrap_or(792))
        })
        .collect();
    if dims.is_empty() {
        return Some(Err("This PDF has no pages".into()));
    }
    let png = &out.stdout[nl + 1..];
    let page0 = match crate::pic::Pic::decode_at(png, [255; 3], side)
        .map(|p| p.for_terminal())
        .ok_or_else(|| "Page 1 returned an empty image".to_string())
    {
        Ok(p) => p,
        Err(e) => return Some(Err(e)),
    };
    Some(Ok(PdfOpen { dims, page0 }))
}

#[cfg(not(target_os = "macos"))]
fn pdfkit_open_book(_path: &Path) -> Option<Result<PdfOpen, String>> {
    None
}

#[cfg(target_os = "macos")]
fn pdfkit_render_batch(path: &Path, pages: &[usize], emit: &mut impl FnMut(usize, Result<crate::pic::Pic, String>)) -> bool {
    use std::io::{BufRead, BufReader, Read};
    const SCRIPT: &str = r#"
import Foundation
import PDFKit
import AppKit
let args = CommandLine.arguments
guard args.count >= 4,
      let doc = PDFDocument(url: URL(fileURLWithPath: args[1])) else { exit(2) }
let maxSide = Double(args[2]) ?? 720.0
let indices = args[3].split(separator: ",").compactMap { Int($0) }
for idx in indices {
    guard let page = doc.page(at: idx) else { continue }
    let box = page.bounds(for: .cropBox)
    let rot = ((page.rotation % 360) + 360) % 360
    let bw = (rot == 90 || rot == 270) ? Double(box.height) : Double(box.width)
    let bh = (rot == 90 || rot == 270) ? Double(box.width) : Double(box.height)
    let scale = min(maxSide / max(bw, bh, 1.0), 4.0)
    let w = max(Int((bw * scale).rounded()), 1)
    let h = max(Int((bh * scale).rounded()), 1)
    let thumb = page.thumbnail(of: NSSize(width: w, height: h), for: .cropBox)
    guard let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    ), let ctx = NSGraphicsContext(bitmapImageRep: rep) else { continue }
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = ctx
    NSColor.white.setFill()
    NSRect(x: 0, y: 0, width: w, height: h).fill()
    thumb.draw(in: NSRect(x: 0, y: 0, width: w, height: h))
    NSGraphicsContext.restoreGraphicsState()
    guard let png = rep.representation(using: .png, properties: [:]) else { continue }
    FileHandle.standardOutput.write("\(idx) \(png.count)\n".data(using: .utf8)!)
    FileHandle.standardOutput.write(png)
}
"#;
    let Some(path_str) = path.to_str() else { return false };
    let side = crate::pic::max_pdf_side();
    let max_side = side.to_string();
    let idx_list = pages.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
    let Ok(mut child) = std::process::Command::new("/usr/bin/swift")
        .args(["-e", SCRIPT, path_str, &max_side, &idx_list])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.wait();
        return false;
    };
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let trimmed = line.trim();
        if let Some((idx_s, len_s)) = trimmed.split_once(' ')
            && let (Ok(idx), Ok(len)) = (idx_s.parse::<usize>(), len_s.parse::<usize>())
        {
            let mut buf = vec![0u8; len];
            if reader.read_exact(&mut buf).is_ok() {
                let res = crate::pic::Pic::decode_at(&buf, [255; 3], side)
                    .map(|p| p.for_terminal())
                    .ok_or_else(|| format!("Page {} returned an empty image", idx + 1));
                emit(idx, res);
            }
        }
        line.clear();
    }
    let _ = child.wait();
    true
}

#[cfg(not(target_os = "macos"))]
fn pdfkit_render_batch(_path: &Path, _pages: &[usize], _emit: &mut impl FnMut(usize, Result<crate::pic::Pic, String>)) -> bool {
    false
}

pub fn preview_book(path: &Path) -> Result<PdfOpen, String> {
    if crate::pdfium::installed() {
        let engine = crate::pdfium::engine()?;
        let document = engine
            .load_pdf_from_file(path, None)
            .map_err(|e| format!("Can't open PDF ({e}); it may be encrypted or damaged"))?;
        let pages = document.pages().len().max(0) as usize;
        if pages == 0 {
            return Err("This PDF has no pages".into());
        }
        let dims: Vec<(u32, u32)> = (0..pages)
            .map(|i| {
                document
                    .pages()
                    .get(i as PdfPageIndex)
                    .map(|p| (p.width().value.round().max(1.0) as u32, p.height().value.round().max(1.0) as u32))
                    .unwrap_or((612, 792))
            })
            .collect();
        let page0 = pdfium_render_doc_page(&document, 0)?;
        return Ok(PdfOpen { dims, page0 });
    }
    if let Some(res) = poppler_open_book(path).or_else(|| pdfkit_open_book(path)) {
        return res;
    }
    Err(crate::pdfium::MISSING.into())
}

pub fn render_pages_batch(path: &Path, pages: &[usize], mut emit: impl FnMut(usize, Result<crate::pic::Pic, String>)) {
    if pages.is_empty() {
        return;
    }
    if crate::pdfium::installed()
        && let Ok(engine) = crate::pdfium::engine()
        && let Ok(document) = engine.load_pdf_from_file(path, None)
    {
        for &idx in pages {
            emit(idx, pdfium_render_doc_page(&document, idx));
        }
        return;
    }
    if let Some(path_str) = path.to_str()
        && let Some(first_res) = poppler_render_single(path_str, pages[0])
    {
        emit(pages[0], first_res);
        for &idx in &pages[1..] {
            if let Some(res) = poppler_render_single(path_str, idx) {
                emit(idx, res);
            }
        }
        return;
    }
    let _ = pdfkit_render_batch(path, pages, &mut emit);
}

/// An open PDF: its typography is learned up front, pages are read on demand.
pub struct Pdf {
    document: PdfDocument<'static>,
    layout: Layout,
    pub title: Option<String>,
    pub pages: usize,
}

impl Pdf {
    pub fn open(path: &Path) -> Result<Pdf, String> {
        std::fs::File::open(path).map_err(|e| format!("can't read {} ({e})", path.display()))?;
        let engine = crate::pdfium::engine()?;
        let document = engine.load_pdf_from_file(path, None).map_err(|e| format!("can't open {} ({e}); it may be encrypted or damaged", path.display()))?;
        let pages = document.pages().len().max(0) as usize;
        let sample: Vec<Vec<Block>> = sample_pages(pages, SAMPLE_PAGES).into_iter().map(|i| safe_read_page(&document, i)).collect();
        let layout = analyze(&sample);
        let title = document.metadata().get(PdfDocumentMetadataTagType::Title).map(|t| t.value().trim().to_owned()).filter(|t| !t.is_empty());
        let mut pdf = Pdf { document, layout, title, pages };
        // kiln: no title in the metadata (most papers): the biggest heading on the first page.
        if pdf.title.is_none() && pages > 0 {
            pdf.title = first_heading(&pdf.page(0));
        }
        Ok(pdf)
    }

    /// Page `i` (0-based) as Markdown.
    pub fn page(&self, i: usize) -> String {
        uncenter(&render(&[safe_read_page(&self.document, i)], &self.layout))
    }

    /// kiln: page `i` as Markdown with its figures rendered, for the reader. Each
    /// `*[figure id]*` marker comes with the pixels of that part of the page.
    pub fn page_with_figures(&self, i: usize) -> (String, Vec<(String, crate::pic::Pic)>) {
        let (blocks, figures) = match read_page_figures(&self.document, i) {
            Ok(v) => v,
            Err(_) => return (self.page(i), Vec::new()),
        };
        let md = uncenter(&render(&[blocks], &self.layout));
        let pics = self.render_figures(i, &figures).unwrap_or_default();
        (md, pics)
    }

    fn render_figures(&self, i: usize, figures: &[Figure]) -> Result<Vec<(String, crate::pic::Pic)>, PdfiumError> {
        if figures.is_empty() {
            return Ok(Vec::new());
        }
        let page = self.document.pages().get(i as PdfPageIndex)?;
        let (pw, ph) = (page.width().value.max(1.0), page.height().value.max(1.0));
        // One render of the page, big enough that the largest figure gets ~2 pixels a
        // point (sharp at any reading width), and capped so a poster stays cheap.
        let widest = figures.iter().map(|(_, r)| r.width()).fold(1.0f32, f32::max);
        let side = crate::pic::max_side() as f32;
        let scale = (side / widest).clamp(0.5, side / 240.0).min(6000.0 / pw.max(ph));
        let config = PdfRenderConfig::new().scale_page_by_factor(scale).render_form_data(true).set_clear_color(PdfColor::WHITE);
        let bitmap = page.render_with_config(&config)?;
        let (bw, bh) = (bitmap.width() as u32, bitmap.height() as u32);
        let rgba = bitmap.as_rgba_bytes();
        let mut out = Vec::new();
        for (id, r) in figures {
            // A little margin so strokes on the edge aren't cut.
            let x0 = ((r.x0 - 2.0).max(0.0) * scale) as u32;
            let y0 = ((r.y0 - 2.0).max(0.0) * scale) as u32;
            let x1 = (((r.x1 + 2.0).min(pw)) * scale).ceil() as u32;
            let y1 = (((r.y1 + 2.0).min(ph)) * scale).ceil() as u32;
            let (x1, y1) = (x1.min(bw), y1.min(bh));
            if x1 <= x0 + 1 || y1 <= y0 + 1 {
                continue;
            }
            let (w, h) = (x1 - x0, y1 - y0);
            let mut crop = Vec::with_capacity((w * h * 4) as usize);
            for y in y0..y1 {
                let a = ((y * bw + x0) * 4) as usize;
                crop.extend_from_slice(&rgba[a..a + (w * 4) as usize]);
            }
            if let Some(mut pic) = crate::pic::Pic::from_rgba(w, h, &crop, [255, 255, 255]) {
                // Its width on the page against a full line of body text.
                pic.share = Some(((r.x1 - r.x0 + 4.0) / pw / self.layout.measure.clamp(0.3, 1.0)).min(1.0));
                out.push((id.clone(), pic));
            }
        }
        Ok(out)
    }
}

/// leaf wraps centered text in `<div align="center">` for its own viewer; kiln's
/// Markdown (and an agent) reads it plain.
fn uncenter(md: &str) -> String {
    md.replace("<div align=\"center\">\n", "").replace("\n</div>", "")
}

/// The top-level heading of a page's Markdown: fewest #s, first on ties.
fn first_heading(md: &str) -> Option<String> {
    md.lines()
        .filter_map(|l| {
            let hashes = l.chars().take_while(|&c| c == '#').count();
            let text = l[hashes..].trim();
            // The arXiv stamp down the margin is set larger than the title; it isn't one.
            let lower = text.to_lowercase();
            let stamp = lower.starts_with("arxiv") || lower.starts_with("doi") || lower.contains("preprint") || text.chars().filter(|c| c.is_ascii_digit()).count() * 3 > text.chars().count();
            (hashes > 0 && hashes <= 3 && !stamp && l[hashes..].starts_with(' ') && (3..=120).contains(&text.chars().count())).then(|| (hashes, text.to_string()))
        })
        .min_by_key(|(h, _)| *h)
        .map(|(_, t)| t)
}

#[cfg(test)]
mod tests {
    use super::{first_heading, local_preview_page};

    #[test]
    fn title_is_the_top_heading_not_the_arxiv_stamp() {
        let md = "### Provided proper attribution is provided, Google grants permission\n\n## Attention Is All You Need\n\ntext\n\n# arXiv:1706.03762v7 [cs.CL] 2 Aug 2023";
        assert_eq!(first_heading(md).as_deref(), Some("Attention Is All You Need"));
        assert_eq!(first_heading("plain text only"), None);
    }

    #[test]
    fn local_preview_page_renders_pages_without_pdfium() {
        use std::fmt::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.pdf");
        let stream = "0.2 0.4 0.8 rg 0 0 200 100 re f\nBT /F1 12 Tf 12 20 Td (Copy this text) Tj ET\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> /Contents 5 0 R >>".to_string(),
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
        std::fs::write(&path, pdf).unwrap();

        if let Some(res) = local_preview_page(&path, 1) {
            let (index, pages, pic) = res.expect("local pdf render should succeed");
            assert_eq!((index, pages), (1, 2));
            assert!(pic.w > 0 && pic.h > 0);
            #[cfg(target_os = "macos")]
            assert!(super::copyable_text(&path).unwrap().contains("Copy this text"));
        }
    }
}
