//! Pictures in documents (figures, logos, photos) drawn as half-block pixel art:
//! each cell carries two square pixels, the top in its foreground and the bottom in
//! its background. Works in every terminal, tmux and ssh included.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// Largest side kept in memory. The reader is at most a few hundred columns wide,
/// and a picture is never drawn wider than that, so more pixels would only cost RAM.
const MAX_SIDE: u32 = 480;
/// Tallest a picture is drawn, in rows, so a tall scan doesn't fill pages of scroll.
const MAX_ROWS: usize = 36;

/// An RGB picture, straight alpha already flattened.
#[derive(Clone, Debug, PartialEq)]
pub struct Pic {
    pub w: u32,
    pub h: u32,
    pub rgb: Vec<u8>,
    /// Width it wants on screen, as a share of the reading column (PDF figures keep
    /// their size on the page; other pictures go by their pixel width).
    pub share: Option<f32>,
}

impl Pic {
    /// From RGBA bytes, composited over `under` and shrunk to at most `MAX_SIDE`.
    pub fn from_rgba(w: u32, h: u32, rgba: &[u8], under: [u8; 3]) -> Option<Pic> {
        if w == 0 || h == 0 || rgba.len() < (w * h * 4) as usize {
            return None;
        }
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for p in rgba.chunks_exact(4).take((w * h) as usize) {
            let a = p[3] as u32;
            for c in 0..3 {
                rgb.push(((p[c] as u32 * a + under[c] as u32 * (255 - a)) / 255) as u8);
            }
        }
        Some(Pic { w, h, rgb, share: None }.shrink(MAX_SIDE))
    }

    /// A PNG, JPEG, GIF, WebP or BMP file's bytes. Transparent parts show `under`.
    pub fn decode(bytes: &[u8], under: [u8; 3]) -> Option<Pic> {
        let img = image::load_from_memory(bytes).ok()?;
        // Shrink before converting, so a 6000-pixel photo never becomes a 100 MB buffer.
        let img = if img.width().max(img.height()) > MAX_SIDE { img.thumbnail(MAX_SIDE, MAX_SIDE) } else { img };
        let rgba = img.to_rgba8();
        Pic::from_rgba(rgba.width(), rgba.height(), rgba.as_raw(), under)
    }

    /// Box-filtered down so the longer side is at most `side`.
    fn shrink(self, side: u32) -> Pic {
        let big = self.w.max(self.h);
        if big <= side {
            return self;
        }
        let k = side as f32 / big as f32;
        let (w, h) = (((self.w as f32 * k).round() as u32).max(1), ((self.h as f32 * k).round() as u32).max(1));
        Pic { w, h, rgb: self.resample(w, h), share: self.share }
    }

    /// Area-averaged resample to `w`×`h`: every source pixel counts, so thin lines
    /// in a chart fade rather than vanish.
    fn resample(&self, w: u32, h: u32) -> Vec<u8> {
        let (sx, sy) = (self.w as f32 / w as f32, self.h as f32 / h as f32);
        let mut out = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            let (y0, y1) = (y as f32 * sy, (y as f32 + 1.0) * sy);
            for x in 0..w {
                let (x0, x1) = (x as f32 * sx, (x as f32 + 1.0) * sx);
                let mut acc = [0f32; 3];
                let mut wsum = 0f32;
                let mut yy = y0.floor() as u32;
                while (yy as f32) < y1 && yy < self.h {
                    let wy = (y1.min(yy as f32 + 1.0) - y0.max(yy as f32)).max(0.0);
                    let mut xx = x0.floor() as u32;
                    while (xx as f32) < x1 && xx < self.w {
                        let wx = (x1.min(xx as f32 + 1.0) - x0.max(xx as f32)).max(0.0);
                        let i = ((yy * self.w + xx) * 3) as usize;
                        let wt = wx * wy;
                        for c in 0..3 {
                            acc[c] += self.rgb[i + c] as f32 * wt;
                        }
                        wsum += wt;
                        xx += 1;
                    }
                    yy += 1;
                }
                for a in acc {
                    out.push((a / wsum.max(1e-6)).round().clamp(0.0, 255.0) as u8);
                }
            }
        }
        out
    }

    /// Columns it takes in a reading column `width` wide.
    pub fn cols(&self, width: usize) -> usize {
        let want = match self.share {
            Some(s) => (s * width as f32).round() as usize,
            // Roughly how big it looks in a browser: ~8 pixels to a column.
            None => (self.w as usize).div_ceil(8),
        };
        // Small logos still get enough cells to read as a shape.
        let mut cols = want.clamp(16.min(width), width.max(1));
        // Keep tall pictures within MAX_ROWS (two pixels a row, square pixels).
        let rows = |c: usize| (c as f32 * self.h as f32 / self.w as f32 / 2.0).ceil() as usize;
        while cols > 4 && rows(cols) > MAX_ROWS {
            cols -= 1;
        }
        cols
    }

    /// The picture as lines of half-blocks, centred in `width` columns.
    pub fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let cols = self.cols(width);
        let rows = ((cols as f32 * self.h as f32 / self.w as f32 / 2.0).round() as usize).max(1);
        let px = self.resample(cols as u32, rows as u32 * 2);
        let pad = " ".repeat(width.saturating_sub(cols) / 2);
        let at = |x: usize, y: usize| {
            let i = (y * cols + x) * 3;
            Color::Rgb(px[i], px[i + 1], px[i + 2])
        };
        (0..rows)
            .map(|r| {
                let mut spans = Vec::with_capacity(cols + 1);
                if !pad.is_empty() {
                    spans.push(Span::raw(pad.clone()));
                }
                for x in 0..cols {
                    let (top, low) = (at(x, r * 2), at(x, r * 2 + 1));
                    spans.push(if top == low { Span::styled(" ", Style::new().bg(top)) } else { Span::styled("▀", Style::new().fg(top).bg(low)) });
                }
                Line::from(spans)
            })
            .collect()
    }
}

/// Where a Markdown line is just a picture, the key it is looked up by: leaf's
/// `*[figure p3-2]*` markers for PDFs, or `![alt](src)` for everything else.
pub fn key_of(line: &str) -> Option<&str> {
    let t = line.trim();
    if let Some(id) = t.strip_prefix("*[figure ").and_then(|r| r.strip_suffix("]*")) {
        return Some(id);
    }
    let rest = t.strip_prefix("![")?;
    let close = rest.find("](")?;
    let src = rest[close + 2..].strip_suffix(')')?;
    // `![a](src "title")`
    let src = src.split_once(" \"").map_or(src, |(s, _)| s).trim();
    (!src.is_empty() && !src.contains(' ') || src.starts_with('<')).then(|| src.trim_matches(['<', '>']))
}

/// Every `![alt](src)` in a page of Markdown, in order (sources only).
pub fn sources(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = md;
    while let Some(i) = rest.find("![") {
        rest = &rest[i + 2..];
        let Some(close) = rest.find("](") else { break };
        let tail = &rest[close + 2..];
        let Some(end) = tail.find(')') else { break };
        let src = tail[..end].split_once(" \"").map_or(&tail[..end], |(s, _)| s).trim().trim_matches(['<', '>']);
        if !src.is_empty() && !out.iter().any(|s| s == src) {
            out.push(src.to_string());
        }
        rest = &tail[end..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_and_markdown_images_are_keys() {
        assert_eq!(key_of("*[figure p3-2]*"), Some("p3-2"));
        assert_eq!(key_of("  ![logo](assets/kiln.png)  "), Some("assets/kiln.png"));
        assert_eq!(key_of("![a](x.png \"title\")"), Some("x.png"));
        assert_eq!(key_of("see ![a](x.png) here"), None);
        assert_eq!(sources("a ![x](one.png) b ![y](two.jpg \"t\") ![x](one.png)"), vec!["one.png", "two.jpg"]);
    }

    #[test]
    fn draws_two_pixels_a_cell_at_its_share_of_the_column() {
        // 4×4: top half red, bottom half blue.
        let mut rgba = Vec::new();
        for y in 0..4 {
            for _ in 0..4 {
                rgba.extend_from_slice(if y < 2 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
            }
        }
        let mut p = Pic::from_rgba(4, 4, &rgba, [0, 0, 0]).unwrap();
        p.share = Some(0.25);
        // 64 wide → 16 columns (the floor for small pictures) → 8 rows.
        let lines = p.lines(64);
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[0].spans.len(), 1 + 16);
        assert_eq!(lines[0].spans[1].style.bg, Some(Color::Rgb(255, 0, 0)));
        assert_eq!(lines[7].spans[1].style.bg, Some(Color::Rgb(0, 0, 255)));
        // Transparent pixels take the colour underneath.
        let t = Pic::from_rgba(1, 1, &[0, 0, 0, 0], [9, 8, 7]).unwrap();
        assert_eq!(t.rgb, vec![9, 8, 7]);
    }
}
