//! Pictures in documents (figures, logos, photos).
//!
//! Where the terminal speaks the kitty graphics protocol (kitty, Ghostty) a picture
//! is sent once at full resolution and drawn with Unicode placeholders: cells of
//! U+10EEEE whose foreground colour names the image and whose diacritics name the
//! row and column. They are ordinary text to ratatui, so they diff, scroll and clip
//! like everything else, and the terminal paints the real pixels in them.
//!
//! Everywhere else (tmux, ssh to a plain terminal, `KILN_GRAPHICS=blocks`) pictures
//! are half-block pixel art: two square pixels a cell, top in the foreground and
//! bottom in the background.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// Largest side kept. As half-blocks the reader is at most a few hundred pixels
/// wide, so more would only cost RAM; real pixels (kitty) want enough to stay sharp.
pub fn max_side() -> u32 {
    if kitty() { 1400 } else { 480 }
}

pub fn max_pdf_side() -> u32 {
    if kitty() { 2400 } else { 960 }
}

/// The terminal shows real pixels through kitty's Unicode placeholders: kitty and
/// Ghostty, not inside tmux. `KILN_GRAPHICS=kitty` or `=blocks` decides instead.
pub fn kitty() -> bool {
    static K: OnceLock<bool> = OnceLock::new();
    *K.get_or_init(|| {
        let env = |k: &str| std::env::var(k).unwrap_or_default();
        match env("KILN_GRAPHICS").as_str() {
            "kitty" => return true,
            "blocks" | "off" => return false,
            _ => {}
        }
        if !env("TMUX").is_empty() || !crate::theme::truecolor() {
            return false;
        }
        let term = env("TERM");
        term.contains("kitty") || term.contains("ghostty") || env("TERM_PROGRAM") == "ghostty" || !env("KITTY_WINDOW_ID").is_empty()
    })
}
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
    /// Its kitty image id (also the placeholder cells' foreground colour).
    pub id: u32,
    /// PNG for the terminal, when pictures are shown as real pixels.
    pub png: Option<Arc<Vec<u8>>>,
}

/// Image ids for this process: 24 bits (they travel as a colour), never 0, and
/// spread by pid so two kilns in one terminal don't overwrite each other's pictures.
fn next_id() -> u32 {
    static NEXT: OnceLock<AtomicU32> = OnceLock::new();
    let n = NEXT.get_or_init(|| AtomicU32::new(1 + (std::process::id() % 0xFFFF) * 0x100));
    (n.fetch_add(1, Ordering::Relaxed) & 0xFF_FFFF).max(1)
}

pub fn allocate_id() -> u32 {
    next_id()
}

pub fn kitty_frame(id: u32, w: u32, h: u32, png: Vec<u8>) -> Pic {
    Pic { w: w.max(1), h: h.max(1), rgb: Vec::new(), share: None, id, png: Some(Arc::new(png)) }
}

impl Pic {
    pub fn from_rgba(w: u32, h: u32, rgba: &[u8], under: [u8; 3]) -> Option<Pic> {
        Pic::from_rgba_at(w, h, rgba, under, max_side())
    }

    pub fn from_rgba_at(w: u32, h: u32, rgba: &[u8], under: [u8; 3], side: u32) -> Option<Pic> {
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
        Some(Pic { w, h, rgb, share: None, id: next_id(), png: None }.shrink(side))
    }

    pub fn decode(bytes: &[u8], under: [u8; 3]) -> Option<Pic> {
        Pic::decode_at(bytes, under, max_side())
    }

    pub fn decode_at(bytes: &[u8], under: [u8; 3], side: u32) -> Option<Pic> {
        let img = image::load_from_memory(bytes).ok()?;
        let img = if img.width().max(img.height()) > side { img.thumbnail(side, side) } else { img };
        let rgba = img.to_rgba8();
        Pic::from_rgba_at(rgba.width(), rgba.height(), rgba.as_raw(), under, side)
    }

    /// Box-filtered down so the longer side is at most `side`.
    fn shrink(self, side: u32) -> Pic {
        let big = self.w.max(self.h);
        if big <= side {
            return self;
        }
        let k = side as f32 / big as f32;
        let (w, h) = (((self.w as f32 * k).round() as u32).max(1), ((self.h as f32 * k).round() as u32).max(1));
        Pic { w, h, rgb: self.resample(w, h), share: self.share, id: self.id, png: None }
    }

    /// Ready for this terminal: with real pixels, encoded once as PNG (off the UI
    /// thread) and the raw pixels dropped, since only the terminal draws them.
    pub fn for_terminal(mut self) -> Pic {
        if kitty() && self.png.is_none() {
            let mut png = Vec::new();
            let ok = image::RgbImage::from_raw(self.w, self.h, std::mem::take(&mut self.rgb))
                .map(|img| img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_ok());
            if ok == Some(true) {
                self.png = Some(Arc::new(png));
            }
        }
        self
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

    /// The picture as lines, centred in `width` columns: placeholders for real
    /// pixels where the terminal can, half-blocks otherwise.
    pub fn lines(&self, width: usize) -> Vec<Line<'static>> {
        match &self.png {
            Some(png) => self.placeholders(png, width),
            None => self.blocks(width),
        }
    }

    fn placement(&self, width: usize) -> (usize, usize) {
        let cols = self.cols(width).min(DIACRITICS.len());
        // Cells aren't square: size the rows from the terminal's real cell shape.
        let rows = ((cols as f32 * self.h as f32 / self.w as f32 / cell_aspect()).round() as usize).clamp(1, DIACRITICS.len());
        (cols, rows)
    }

    fn placeholders(&self, png: &[u8], width: usize) -> Vec<Line<'static>> {
        let (cols, rows) = self.placement(width);
        show(self.id, png, cols, rows);
        self.paint_placeholders(cols, rows, width)
    }

    pub fn fit_dims(w: u32, h: u32, max_w: usize, max_h: usize) -> (usize, usize) {
        let max_cols = max_w.clamp(1, DIACRITICS.len());
        let max_rows = max_h.clamp(1, DIACRITICS.len());
        let w = w.max(1) as f32;
        let h = h.max(1) as f32;
        let aspect = cell_aspect();
        let mut cols = max_cols;
        let mut rows = ((cols as f32 * h) / (w * aspect)).round() as usize;
        if rows > max_rows {
            rows = max_rows;
            cols = ((rows as f32 * aspect * w) / h).round() as usize;
        }
        (cols.clamp(1, max_cols), rows.clamp(1, max_rows))
    }

    pub fn scaled_dims(w: u32, h: u32, view_w: usize, view_h: usize, zoom: f32) -> (usize, usize) {
        let (fc, fr) = Pic::fit_dims(w, h, view_w.max(1), view_h.max(1));
        if (zoom - 1.0).abs() < 0.01 {
            return (fc, fr);
        }
        let cap = DIACRITICS.len();
        let aspect = cell_aspect();
        let mut cols = ((fc as f32 * zoom).round() as usize).clamp(4.min(view_w.max(1)), cap);
        let mut rows = ((cols as f32 * h.max(1) as f32 / w.max(1) as f32 / aspect).round() as usize).clamp(1, cap + 1);
        if rows > cap {
            rows = cap;
            cols = ((rows as f32 * aspect * w.max(1) as f32 / h.max(1) as f32).round() as usize).clamp(1, cap);
        }
        (cols, rows)
    }

    pub(crate) fn fit_placement(&self, max_w: usize, max_h: usize) -> (usize, usize) {
        Pic::fit_dims(self.w, self.h, max_w, max_h)
    }

    pub(crate) fn push_pixels_fit(&self, cols: usize, rows: usize) {
        let Some(png) = &self.png else { return };
        replace_frame(self.id, png, cols, rows);
    }

    pub(crate) fn live_lines_fit(&self, cols: usize, rows: usize, width: usize) -> Vec<Line<'static>> {
        self.paint_placeholders(cols, rows, width)
    }

    pub fn scaled_placement(&self, view_w: usize, view_h: usize, zoom: f32) -> (usize, usize) {
        Pic::scaled_dims(self.w, self.h, view_w, view_h, zoom)
    }

    pub fn viewport_slice(
        &self,
        cols: usize,
        rows: usize,
        pan_x: usize,
        y0: usize,
        view_w: usize,
        slice_h: usize,
        cache: &mut Option<(usize, usize, Vec<u8>)>,
    ) -> Vec<Line<'static>> {
        let cols = cols.clamp(1, DIACRITICS.len());
        let rows = rows.clamp(1, DIACRITICS.len());
        let x0 = pan_x.min(cols.saturating_sub(view_w));
        let x1 = (x0 + view_w).min(cols);
        let y0 = y0.min(rows);
        let y1 = (y0 + slice_h).min(rows);
        let pad = " ".repeat(view_w.saturating_sub(cols) / 2);
        if let Some(png) = &self.png {
            show(self.id, png, cols, rows);
            let fg = Color::Rgb((self.id >> 16) as u8, (self.id >> 8) as u8, self.id as u8);
            return (y0..y1)
                .map(|r| {
                    let mut s = String::with_capacity((x1 - x0) * 10);
                    for c in x0..x1 {
                        s.push('\u{10EEEE}');
                        s.push(DIACRITICS[r]);
                        s.push(DIACRITICS[c]);
                    }
                    if pad.is_empty() {
                        Line::from(Span::styled(s, Style::new().fg(fg)))
                    } else {
                        Line::from(vec![Span::raw(pad.clone()), Span::styled(s, Style::new().fg(fg))])
                    }
                })
                .collect();
        }
        if cache.as_ref().is_none_or(|(cw, ch, _)| *cw != cols || *ch != rows) {
            *cache = Some((cols, rows, self.resample(cols as u32, rows as u32 * 2)));
        }
        let px = &cache.as_ref().unwrap().2;
        let at = |x: usize, y: usize| {
            let i = (y * cols + x) * 3;
            Color::Rgb(px[i], px[i + 1], px[i + 2])
        };
        (y0..y1)
            .map(|r| {
                let mut spans = Vec::with_capacity((x1 - x0) + 1);
                if !pad.is_empty() {
                    spans.push(Span::raw(pad.clone()));
                }
                for x in x0..x1 {
                    let (top, low) = (at(x, r * 2), at(x, r * 2 + 1));
                    spans.push(if top == low { Span::styled(" ", Style::new().bg(top)) } else { Span::styled("▀", Style::new().fg(top).bg(low)) });
                }
                Line::from(spans)
            })
            .collect()
    }

    pub fn viewport_lines(
        &self,
        cols: usize,
        rows: usize,
        pan_x: usize,
        scroll_y: usize,
        view_w: usize,
        view_h: usize,
        cache: &mut Option<(usize, usize, Vec<u8>)>,
    ) -> Vec<Line<'static>> {
        let cols = cols.clamp(1, DIACRITICS.len());
        let rows = rows.clamp(1, DIACRITICS.len());
        let y0 = scroll_y.min(rows.saturating_sub(view_h));
        self.viewport_slice(cols, rows, pan_x, y0, view_w, view_h, cache)
    }

    fn paint_placeholders(&self, cols: usize, rows: usize, width: usize) -> Vec<Line<'static>> {
        let fg = Color::Rgb((self.id >> 16) as u8, (self.id >> 8) as u8, self.id as u8);
        let pad = " ".repeat(width.saturating_sub(cols) / 2);
        (0..rows)
            .map(|r| {
                let mut s = String::with_capacity(cols * 10);
                for c in 0..cols {
                    s.push('\u{10EEEE}');
                    s.push(DIACRITICS[r]);
                    s.push(DIACRITICS[c]);
                }
                Line::from(vec![Span::raw(pad.clone()), Span::styled(s, Style::new().fg(fg))])
            })
            .collect()
    }

    fn blocks(&self, width: usize) -> Vec<Line<'static>> {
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

/// Height over width of a terminal cell, from the tty's pixel size (2 if unknown).
fn cell_aspect() -> f32 {
    if cfg!(test) {
        return 2.0;
    }
    match crossterm::terminal::window_size() {
        Ok(w) if w.width > 0 && w.height > 0 && w.columns > 0 && w.rows > 0 => {
            aspect_from(w.width, w.height, w.columns, w.rows)
        }
        _ => 2.0,
    }
}

fn aspect_from(width: u16, height: u16, columns: u16, rows: u16) -> f32 {
    ((height as f32 / rows as f32) / (width as f32 / columns as f32)).clamp(1.0, 4.0)
}

/// Images the terminal holds (id → the cells its placement spans).
static SHOWN: Mutex<Option<HashMap<u32, (usize, usize)>>> = Mutex::new(None);
/// Graphics commands to send ahead of the next frame.
static PENDING: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// One kitty graphics command, in chunks of 4096 base64 bytes as the protocol asks.
fn command(out: &mut Vec<u8>, keys: &str, payload: &[u8]) {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
    if b64.is_empty() {
        out.extend_from_slice(format!("\x1b_G{keys}\x1b\\").as_bytes());
        return;
    }
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(4096).collect();
    for (i, c) in chunks.iter().enumerate() {
        let more = (i + 1 < chunks.len()) as u8;
        let head = if i == 0 { format!("{keys},m={more}") } else { format!("m={more}") };
        out.extend_from_slice(b"\x1b_G");
        out.extend_from_slice(head.as_bytes());
        out.push(b';');
        out.extend_from_slice(c);
        out.extend_from_slice(b"\x1b\\");
    }
}

/// Send a new PNG for an image the terminal already shows at `id`. Video frames
/// share one id; `show` would skip the second transmit and the picture would freeze.
fn replace_frame(id: u32, png: &[u8], cols: usize, rows: usize) {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let shown = shown.get_or_insert_with(HashMap::new);
    let mut out = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    command(&mut out, &format!("a=T,U=1,f=100,i={id},p=1,c={cols},r={rows},q=2"), png);
    shown.insert(id, (cols, rows));
}

/// Make sure the terminal has image `id` with a virtual placement `cols`×`rows`.
/// The first time it is transmitted; after that only a resize is sent. q=2: no
/// replies, which would otherwise arrive on stdin as keystrokes.
fn show(id: u32, png: &[u8], cols: usize, rows: usize) {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let shown = shown.get_or_insert_with(HashMap::new);
    let mut out = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    match shown.get(&id) {
        Some(&s) if s == (cols, rows) => return,
        Some(_) => command(&mut out, &format!("a=p,U=1,i={id},p=1,c={cols},r={rows},q=2"), &[]),
        None => command(&mut out, &format!("a=T,U=1,f=100,i={id},p=1,c={cols},r={rows},q=2"), png),
    }
    shown.insert(id, (cols, rows));
}

/// The terminal may let go of these pictures (a document was closed).
pub fn forget(ids: impl IntoIterator<Item = u32>) {
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(shown) = shown.as_mut() else { return };
    let mut out = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        if shown.remove(&id).is_some() {
            command(&mut out, &format!("a=d,d=I,i={id},q=2"), &[]);
        }
    }
}

/// Every picture kiln sent, freed (at exit).
pub fn forget_all() -> Vec<u8> {
    let ids: Vec<u32> = SHOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| s.keys().copied().collect()).unwrap_or_default();
    forget(ids);
    take_pending()
}

/// Commands queued for the terminal since the last frame.
pub fn take_pending() -> Vec<u8> {
    std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// kitty's row/column diacritics (gen/rowcolumn-diacritics.txt): index n encodes n.
const DIACRITICS: [char; 297] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}', '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}',
    '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}', '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}', '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}',
    '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}', '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}', '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}',
    '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}', '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}', '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}',
    '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}', '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}', '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}',
    '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}', '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}', '\u{082D}', '\u{0951}', '\u{0953}', '\u{0954}',
    '\u{0F82}', '\u{0F83}', '\u{0F86}', '\u{0F87}', '\u{135D}', '\u{135E}', '\u{135F}', '\u{17DD}', '\u{193A}', '\u{1A17}', '\u{1A75}', '\u{1A76}',
    '\u{1A77}', '\u{1A78}', '\u{1A79}', '\u{1A7A}', '\u{1A7B}', '\u{1A7C}', '\u{1B6B}', '\u{1B6D}', '\u{1B6E}', '\u{1B6F}', '\u{1B70}', '\u{1B71}',
    '\u{1B72}', '\u{1B73}', '\u{1CD0}', '\u{1CD1}', '\u{1CD2}', '\u{1CDA}', '\u{1CDB}', '\u{1CE0}', '\u{1DC0}', '\u{1DC1}', '\u{1DC3}', '\u{1DC4}',
    '\u{1DC5}', '\u{1DC6}', '\u{1DC7}', '\u{1DC8}', '\u{1DC9}', '\u{1DCB}', '\u{1DCC}', '\u{1DD1}', '\u{1DD2}', '\u{1DD3}', '\u{1DD4}', '\u{1DD5}',
    '\u{1DD6}', '\u{1DD7}', '\u{1DD8}', '\u{1DD9}', '\u{1DDA}', '\u{1DDB}', '\u{1DDC}', '\u{1DDD}', '\u{1DDE}', '\u{1DDF}', '\u{1DE0}', '\u{1DE1}',
    '\u{1DE2}', '\u{1DE3}', '\u{1DE4}', '\u{1DE5}', '\u{1DE6}', '\u{1DFE}', '\u{20D0}', '\u{20D1}', '\u{20D4}', '\u{20D5}', '\u{20D6}', '\u{20D7}',
    '\u{20DB}', '\u{20DC}', '\u{20E1}', '\u{20E7}', '\u{20E9}', '\u{20F0}', '\u{2CEF}', '\u{2CF0}', '\u{2CF1}', '\u{2DE0}', '\u{2DE1}', '\u{2DE2}',
    '\u{2DE3}', '\u{2DE4}', '\u{2DE5}', '\u{2DE6}', '\u{2DE7}', '\u{2DE8}', '\u{2DE9}', '\u{2DEA}', '\u{2DEB}', '\u{2DEC}', '\u{2DED}', '\u{2DEE}',
    '\u{2DEF}', '\u{2DF0}', '\u{2DF1}', '\u{2DF2}', '\u{2DF3}', '\u{2DF4}', '\u{2DF5}', '\u{2DF6}', '\u{2DF7}', '\u{2DF8}', '\u{2DF9}', '\u{2DFA}',
    '\u{2DFB}', '\u{2DFC}', '\u{2DFD}', '\u{2DFE}', '\u{2DFF}', '\u{A66F}', '\u{A67C}', '\u{A67D}', '\u{A6F0}', '\u{A6F1}', '\u{A8E0}', '\u{A8E1}',
    '\u{A8E2}', '\u{A8E3}', '\u{A8E4}', '\u{A8E5}', '\u{A8E6}', '\u{A8E7}', '\u{A8E8}', '\u{A8E9}', '\u{A8EA}', '\u{A8EB}', '\u{A8EC}', '\u{A8ED}',
    '\u{A8EE}', '\u{A8EF}', '\u{A8F0}', '\u{A8F1}', '\u{AAB0}', '\u{AAB2}', '\u{AAB3}', '\u{AAB7}', '\u{AAB8}', '\u{AABE}', '\u{AABF}', '\u{AAC1}',
    '\u{FE20}', '\u{FE21}', '\u{FE22}', '\u{FE23}', '\u{FE24}', '\u{FE25}', '\u{FE26}', '\u{10A0F}', '\u{10A38}', '\u{1D185}', '\u{1D186}', '\u{1D187}',
    '\u{1D188}', '\u{1D189}', '\u{1D1AA}', '\u{1D1AB}', '\u{1D1AC}', '\u{1D1AD}', '\u{1D242}', '\u{1D243}', '\u{1D244}',
];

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
    fn real_pixels_go_out_once_and_cells_name_image_row_and_column() {
        let mut p = Pic::from_rgba(2, 2, &[255; 16], [0, 0, 0]).unwrap();
        p.share = Some(0.5);
        p.png = Some(Arc::new(vec![1, 2, 3]));
        let id = p.id;
        let lines = p.lines(40);
        // 20 columns (half the width); rows from the cell shape (2:1 without a tty).
        assert_eq!(lines.len(), 10);
        let cells = &lines[3].spans[1];
        assert_eq!(cells.style.fg, Some(Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)));
        let first: Vec<char> = cells.content.chars().take(6).collect();
        assert_eq!(first, vec!['\u{10EEEE}', DIACRITICS[3], DIACRITICS[0], '\u{10EEEE}', DIACRITICS[3], DIACRITICS[1]]);
        // ratatui lays each placeholder out as one cell.
        let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 40, 1));
        buf.set_line(0, 0, &lines[3], 40);
        assert_eq!(buf[(10, 0)].symbol().chars().next(), Some('\u{10EEEE}'));
        assert_eq!(buf[(29, 0)].symbol().chars().next(), Some('\u{10EEEE}'));
        assert_eq!(buf[(30, 0)].symbol(), " ");
        let sent = String::from_utf8_lossy(&take_pending()).into_owned();
        assert!(sent.contains(&format!("\x1b_Ga=T,U=1,f=100,i={id},p=1,c=20,r=10,q=2,m=0;AQID\x1b\\")), "{sent}");
        // Drawn again at the same size: nothing new to send. A film frame sends
        // the picture again under the same id. Smaller: only a re-placement.
        p.lines(40);
        assert!(!String::from_utf8_lossy(&take_pending()).contains(&format!("i={id},")));
        p.push_pixels_fit(20, 10);
        let again = String::from_utf8_lossy(&take_pending()).into_owned();
        assert!(again.contains(&format!("a=T,U=1,f=100,i={id},p=1,c=20,r=10")), "{again}");
        let fit = p.live_lines_fit(20, 10, 40);
        assert_eq!(fit.len(), 10);
        let wide = kitty_frame(id, 1280, 720, vec![1, 2, 3]);
        assert_eq!(wide.fit_placement(80, 20), (71, 20));
        let tall = kitty_frame(id, 720, 1280, vec![1, 2, 3]);
        assert_eq!(tall.fit_placement(80, 40), (45, 40));
        p.lines(20);
        assert!(String::from_utf8_lossy(&take_pending()).contains(&format!("a=p,U=1,i={id},p=1,c=16")));
        forget([id]);
        assert!(String::from_utf8_lossy(&take_pending()).contains(&format!("a=d,d=I,i={id}")));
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

    #[test]
    fn aspect_from_computes_and_clamps_cell_ratio() {
        assert_eq!(aspect_from(800, 480, 100, 30), 2.0);
        assert_eq!(aspect_from(1000, 200, 100, 100), 1.0);
        assert_eq!(aspect_from(100, 1000, 100, 100), 4.0);
    }

    #[test]
    fn zoomed_viewport_slices_and_clamps_kitty_and_block_images() {
        let mut cache = None;
        let id = allocate_id();
        let p = kitty_frame(id, 800, 1000, vec![1, 2, 3]);
        let (fc, fr) = p.scaled_placement(40, 20, 1.0);
        assert!(fc <= 40 && fr <= 20);
        let (zc, zr) = p.scaled_placement(40, 20, 2.0);
        assert!(zc > fc && zr > fr);
        let cropped = p.viewport_lines(zc, zr, 4, 3, 20, 10, &mut cache);
        assert_eq!(cropped.len(), 10);
        let first: Vec<char> = cropped[0].spans[0].content.chars().collect();
        assert_eq!(first[..6], ['\u{10EEEE}', DIACRITICS[3], DIACRITICS[4], '\u{10EEEE}', DIACRITICS[3], DIACRITICS[5]]);

        let rgba = vec![200u8; 8 * 8 * 4];
        let b = Pic::from_rgba(8, 8, &rgba, [0, 0, 0]).unwrap();
        let (bc, br) = b.scaled_placement(20, 10, 2.0);
        let block_lines = b.viewport_lines(bc, br, 2, 1, 10, 5, &mut cache);
        assert_eq!(block_lines.len(), 5);
    }
}
