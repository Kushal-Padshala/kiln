use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sheet {
    pub delim: char,
    pub crlf: bool,
    pub rows: Vec<Vec<String>>,
}

pub fn delim_of(path: &Path) -> Option<char> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("csv") {
        Some(',')
    } else if ext.eq_ignore_ascii_case("tsv") {
        Some('\t')
    } else {
        None
    }
}

impl Sheet {
    pub fn parse(raw: &str, delim: char) -> Self {
        let crlf = raw.contains("\r\n");
        let input = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut row: Vec<String> = Vec::new();
        let mut cell = String::new();
        let mut in_quotes = false;
        let mut at_start = true;
        let mut chars = input.chars().peekable();
        while let Some(ch) = chars.next() {
            if in_quotes {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        cell.push('"');
                    } else {
                        in_quotes = false;
                    }
                } else if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                    cell.push('\n');
                } else {
                    cell.push(ch);
                }
                continue;
            }
            if at_start && ch == '"' {
                in_quotes = true;
                at_start = false;
                continue;
            }
            if ch == delim {
                row.push(std::mem::take(&mut cell));
                at_start = true;
            } else if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_start = true;
            } else if ch == '\n' {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                at_start = true;
            } else {
                cell.push(ch);
                at_start = false;
            }
        }
        if !at_start || !cell.is_empty() || !row.is_empty() {
            row.push(cell);
            rows.push(row);
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        for r in &mut rows {
            r.resize(cols, String::new());
        }
        Self { delim, crlf, rows }
    }

    pub fn serialize(&self) -> String {
        let sep = if self.crlf { "\r\n" } else { "\n" };
        let mut out = String::new();
        for (idx, row) in self.rows.iter().enumerate() {
            if idx > 0 {
                out.push_str(sep);
            }
            for (c, val) in row.iter().enumerate() {
                if c > 0 {
                    out.push(self.delim);
                }
                let needs_quote = val.contains(self.delim)
                    || val.contains('"')
                    || val.contains('\n')
                    || val.contains('\r');
                if needs_quote {
                    out.push('"');
                    for ch in val.chars() {
                        if ch == '"' {
                            out.push_str("\"\"");
                        } else {
                            out.push(ch);
                        }
                    }
                    out.push('"');
                } else {
                    out.push_str(val);
                }
            }
        }
        if !self.rows.is_empty() {
            out.push_str(sep);
        }
        out
    }

    pub fn col_count(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }
}

pub fn display_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('↵');
            }
            '\n' => out.push('↵'),
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn col_widths(rows: &[Vec<String>]) -> Vec<usize> {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![4usize; cols];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            let w = display_cell(cell).width();
            if w > widths[i] {
                widths[i] = w;
            }
        }
    }
    widths
}

pub fn fit_widths(natural: &[usize], budget: usize) -> Vec<usize> {
    if natural.is_empty() {
        return Vec::new();
    }
    let total: usize = natural.iter().sum();
    if total <= budget {
        return natural.to_vec();
    }
    let min_for = |cap: usize| {
        move |w: usize| w.min(cap).max(3)
    };
    let min_14: usize = natural.iter().map(|&w| min_for(14)(w)).sum();
    let cap = if min_14 <= budget { 14 } else { 8 };
    let min_sum: usize = natural.iter().map(|&w| min_for(cap)(w)).sum();
    if budget <= min_sum {
        return natural.iter().map(|&w| min_for(cap)(w)).collect();
    }
    let mut widths: Vec<usize> = natural.iter().map(|&w| min_for(cap)(w)).collect();
    let extra = budget - min_sum;
    let weights: Vec<usize> = natural
        .iter()
        .enumerate()
        .map(|(i, &w)| {
            let rem = w.saturating_sub(widths[i]);
            if rem == 0 { 0 } else { rem.isqrt().max(1) }
        })
        .collect();
    let weight_sum: usize = weights.iter().sum();
    if weight_sum == 0 {
        return widths;
    }
    let mut used = 0usize;
    for i in 0..widths.len() {
        let add = (extra * weights[i]) / weight_sum;
        let room = natural[i].saturating_sub(widths[i]);
        let give = add.min(room);
        widths[i] += give;
        used += give;
    }
    let mut rem = extra.saturating_sub(used);
    while rem > 0 {
        let Some(best) = (0..widths.len())
            .filter(|&i| widths[i] < natural[i])
            .max_by_key(|&i| natural[i] - widths[i])
        else {
            break;
        };
        widths[best] += 1;
        rem -= 1;
    }
    widths
}

pub fn wrap_cell(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let clean: String = s.replace("\r\n", "\n").replace('\r', "\n").replace('\t', " ");
    let mut out = Vec::new();
    for part in clean.split('\n') {
        let filtered: String = part.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut line_w = 0usize;
        let mut word = String::new();
        let mut pieces: Vec<String> = Vec::new();
        for ch in filtered.chars() {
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
            let tw = trimmed.width();
            if line_w + tw > width && !line.is_empty() {
                out.push(std::mem::take(&mut line));
                line_w = 0;
                if trimmed.is_empty() {
                    continue;
                }
            }
            if tw > width {
                for ch in trimmed.chars() {
                    let cw = ch.width().unwrap_or(0);
                    if line_w + cw > width && !line.is_empty() {
                        out.push(std::mem::take(&mut line));
                        line_w = 0;
                    }
                    line.push(ch);
                    line_w += cw;
                }
                let sp = piece.len() - trimmed.len();
                if sp > 0 && line_w < width {
                    let add = sp.min(width - line_w);
                    line.push_str(&" ".repeat(add));
                    line_w += add;
                }
            } else {
                let sp = (piece.len() - trimmed.len()).min(width.saturating_sub(line_w + tw));
                line.push_str(trimmed);
                if sp > 0 {
                    line.push_str(&" ".repeat(sp));
                }
                line_w += tw + sp;
            }
        }
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

pub fn pad_line(s: &str, width: usize) -> String {
    let w = s.width();
    if w >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - w))
    }
}

pub fn format_cell(s: &str, width: usize) -> String {
    let clean = display_cell(s);
    let w = clean.width();
    if w <= width {
        format!("{clean}{}", " ".repeat(width - w))
    } else if width <= 1 {
        "…".chars().take(width).collect()
    } else {
        let mut out = String::new();
        let mut used = 0usize;
        for ch in clean.chars() {
            let cw = ch.width().unwrap_or(0);
            if used + cw + 1 > width {
                break;
            }
            out.push(ch);
            used += cw;
        }
        out.push('…');
        used += 1;
        if used < width {
            out.push_str(&" ".repeat(width - used));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_commas_escaped_quotes_and_trailing_empty_fields() {
        let raw = "\u{FEFF}Name,Location,Phone Number,Website Link\n205 Dry,\"205 State St. Binghamton, NY 13901\",(607) 760-2103,https://205dry.com/home/\n\"Joe \"\"Best\"\" Cafe\",Main St,607-724-9927,\n";
        let sheet = Sheet::parse(raw, ',');
        assert!(!sheet.crlf);
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.rows[1], ["205 Dry", "205 State St. Binghamton, NY 13901", "(607) 760-2103", "https://205dry.com/home/"]);
        assert_eq!(sheet.rows[2], ["Joe \"Best\" Cafe", "Main St", "607-724-9927", ""]);
        let out = sheet.serialize();
        assert_eq!(Sheet::parse(&out, ','), sheet);
    }

    #[test]
    fn preserves_crlf_and_embedded_newlines_on_round_trip() {
        let raw = "A,B\r\n\"one\r\ntwo\",three\r\n";
        let sheet = Sheet::parse(raw, ',');
        assert!(sheet.crlf);
        assert_eq!(sheet.rows[1][0], "one\ntwo");
        let serialized = sheet.serialize();
        assert!(serialized.ends_with("\r\n"));
        assert_eq!(Sheet::parse(&serialized, ',').rows, sheet.rows);
    }

    #[test]
    fn fit_widths_keeps_columns_balanced_and_truncates_with_ellipsis() {
        let natural = [12, 32, 14, 90];
        let fitted = fit_widths(&natural, 64);
        assert_eq!(fitted.iter().sum::<usize>(), 64);
        assert!(fitted[0] >= 12 && fitted[1] >= 14 && fitted[2] >= 14);
        let cell = format_cell("Aiello’s Long Name", 10);
        assert_eq!(cell.width(), 10);
        assert!(cell.ends_with('…'));
    }

    #[test]
    fn wrap_cell_wraps_words_and_breaks_long_urls() {
        let addr = wrap_cell("205 State St. Binghamton, NY 13901", 16);
        assert_eq!(addr, ["205 State St. ", "Binghamton, NY ", "13901"]);
        assert!(addr.iter().all(|l| l.width() <= 16));
        let url = wrap_cell("https://example.com/very/long/path", 12);
        assert_eq!(url, ["https://exam", "ple.com/very", "/long/path"]);
        assert!(url.iter().all(|l| l.width() <= 12));
    }
}
