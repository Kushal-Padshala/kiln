//! A small sub-cell canvas for kiln's art, after termflix's approach: draw in
//! floating-point colour at two pixels per cell (half-blocks, each cell's top
//! and bottom carried by fg and bg), anti-alias every edge by coverage, add
//! light instead of painting flat fills, and put fine points (stars, embers)
//! in braille, which has 2×4 dots per cell.
//!
//! Nothing here keeps time: callers pass seconds, so motion is as smooth as
//! the frame rate allows and a still picture costs nothing.

use ratatui::buffer::Buffer;
use ratatui::style::Color;

/// Linear-ish RGB in 0..1. Plain sRGB maths: cheap, and fine at these sizes.
pub type Rgb = [f32; 3];

pub fn rgb(c: u32) -> Rgb {
    [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0]
}

pub fn of(c: Color) -> Rgb {
    match c {
        Color::Rgb(r, g, b) => [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0],
        _ => [0.0, 0.0, 0.0],
    }
}

pub fn to_color(c: Rgb) -> Color {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    Color::Rgb(q(c[0]), q(c[1]), q(c[2]))
}

pub fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

pub fn scale(a: Rgb, k: f32) -> Rgb {
    [a[0] * k, a[1] * k, a[2] * k]
}

/// Smoothstep on 0..1.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Fast start, long soft landing: for things that arrive.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Integer hash → 0..1.
pub fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(374_761_393) ^ (y as u32).wrapping_mul(668_265_263);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) & 0xFFFF) as f32 / 65535.0
}

/// Smooth 2-D value noise, 0..1.
pub fn noise(x: f32, y: f32, seed: i32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (ix, iy) = (ix as i32, iy as i32);
    // Wrapping: big seeds overflow, and only the bits matter.
    let h = |dx: i32, dy: i32| hash(ix.wrapping_add(dx).wrapping_add(seed.wrapping_mul(7919)), iy.wrapping_add(dy).wrapping_sub(seed.wrapping_mul(104_729)));
    let a = h(0, 0) + (h(1, 0) - h(0, 0)) * sx;
    let b = h(0, 1) + (h(1, 1) - h(0, 1)) * sx;
    a + (b - a) * sy
}

/// Two octaves of `noise`, 0..1.
pub fn fbm(x: f32, y: f32, seed: i32) -> f32 {
    (noise(x, y, seed) * 0.65 + noise(x * 2.03, y * 2.03, seed + 1) * 0.35).clamp(0.0, 1.0)
}

/// A point of light drawn in braille, at 2×4 dots per cell.
#[derive(Clone, Copy)]
pub struct Spark {
    /// Dot coordinates: x in 0..cols*2, y in 0..rows*4.
    pub x: f32,
    pub y: f32,
    pub color: Rgb,
    /// 0..1 brightness.
    pub a: f32,
}

pub struct Canvas {
    /// Pixel size: one column per cell, two rows per cell.
    pub w: usize,
    pub h: usize,
    pub px: Vec<Rgb>,
    /// How much was drawn at each pixel (0 = untouched, shows what's beneath).
    pub cover: Vec<f32>,
    pub sparks: Vec<Spark>,
    /// Scratch row for polygon coverage.
    row: Vec<f32>,
}

impl Canvas {
    pub fn new(cols: u16, rows: u16) -> Canvas {
        let (w, h) = (cols as usize, rows as usize * 2);
        Canvas { w, h, px: vec![[0.0; 3]; w * h], cover: vec![0.0; w * h], sparks: Vec::new(), row: vec![0.0; w + 2] }
    }

    #[inline]
    fn put(&mut self, x: usize, y: usize, c: Rgb, a: f32) {
        if a <= 0.0 {
            return;
        }
        let i = y * self.w + x;
        let a = a.min(1.0);
        self.px[i] = lerp(self.px[i], c, a);
        self.cover[i] = (self.cover[i] + a * (1.0 - self.cover[i])).min(1.0);
    }

    /// Blend `c` over the pixel at `alpha`.
    pub fn blend(&mut self, x: i32, y: i32, c: Rgb, a: f32) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            self.put(x as usize, y as usize, c, a);
        }
    }

    /// Add light: brightens what's there without covering it.
    pub fn add(&mut self, x: i32, y: i32, c: Rgb, k: f32) {
        if k <= 0.0 || x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let i = y as usize * self.w + x as usize;
        let p = &mut self.px[i];
        for ch in 0..3 {
            p[ch] = (p[ch] + c[ch] * k).min(1.0);
        }
        self.cover[i] = (self.cover[i] + k * 0.5).min(1.0);
    }

    /// Fill every pixel with `c`, fully covered.
    #[allow(dead_code)]
    pub fn fill(&mut self, c: Rgb) {
        self.px.fill(c);
        self.cover.fill(1.0);
    }

    /// Fill a polygon (pixel coordinates) with exact horizontal coverage and four
    /// sub-scanlines per pixel row, so edges are smooth at any slope.
    pub fn poly(&mut self, pts: &[(f32, f32)], c: Rgb, alpha: f32) {
        self.poly_fn(pts, |_, _| c, alpha);
    }

    /// `poly`, with each pixel's colour from `shade(x, y)` (pixel centre).
    pub fn poly_fn(&mut self, pts: &[(f32, f32)], shade: impl Fn(f32, f32) -> Rgb, alpha: f32) {
        if pts.len() < 3 || alpha <= 0.0 {
            return;
        }
        let (mut y0, mut y1) = (f32::MAX, f32::MIN);
        for p in pts {
            y0 = y0.min(p.1);
            y1 = y1.max(p.1);
        }
        let ya = (y0.floor().max(0.0)) as usize;
        let yb = (y1.ceil().min(self.h as f32)) as usize;
        let mut xs: Vec<f32> = Vec::with_capacity(8);
        for y in ya..yb {
            self.row.iter_mut().for_each(|v| *v = 0.0);
            let (mut lo, mut hi) = (usize::MAX, 0usize);
            for s in 0..4 {
                let sy = y as f32 + (s as f32 + 0.5) / 4.0;
                xs.clear();
                for i in 0..pts.len() {
                    let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                    if (a.1 <= sy && b.1 > sy) || (b.1 <= sy && a.1 > sy) {
                        xs.push(a.0 + (sy - a.1) / (b.1 - a.1) * (b.0 - a.0));
                    }
                }
                xs.sort_by(|a, b| a.total_cmp(b));
                for span in xs.chunks_exact(2) {
                    let (l, r) = (span[0].max(0.0), span[1].min(self.w as f32));
                    if r <= l {
                        continue;
                    }
                    let (il, ir) = (l.floor() as usize, (r.ceil() as usize).min(self.w));
                    lo = lo.min(il);
                    hi = hi.max(ir);
                    for x in il..ir {
                        let ov = (r.min(x as f32 + 1.0) - l.max(x as f32)).max(0.0);
                        self.row[x] += ov * 0.25;
                    }
                }
            }
            for x in lo..hi.min(self.w) {
                let cov = self.row[x].min(1.0);
                if cov > 0.0 {
                    let c = shade(x as f32 + 0.5, y as f32 + 0.5);
                    self.put(x, y, c, cov * alpha);
                }
            }
        }
    }

    /// An axis-aligned rectangle (pixel coordinates), anti-aliased.
    pub fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, c: Rgb, alpha: f32) {
        self.poly(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)], c, alpha);
    }

    #[allow(dead_code)]
    /// A disc with a one-pixel soft edge. Pixels are square here: callers pass
    /// pixel units (a cell is 1 wide and 2 tall in pixels, about square on screen).
    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, c: Rgb, alpha: f32) {
        let (xa, xb) = ((cx - r - 1.0).floor().max(0.0) as i32, (cx + r + 1.0).ceil() as i32);
        let (ya, yb) = ((cy - r - 1.0).floor().max(0.0) as i32, (cy + r + 1.0).ceil() as i32);
        for y in ya..yb {
            for x in xa..xb {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                self.blend(x, y, c, (r - d + 0.5).clamp(0.0, 1.0) * alpha);
            }
        }
    }

    /// A soft round light, added: falls off like a lamp in haze.
    pub fn glow(&mut self, cx: f32, cy: f32, r: f32, c: Rgb, k: f32) {
        if k <= 0.0 {
            return;
        }
        let reach = r * 2.2;
        let (xa, xb) = ((cx - reach).floor().max(0.0) as i32, (cx + reach).ceil() as i32);
        let (ya, yb) = ((cy - reach).floor().max(0.0) as i32, (cy + reach).ceil() as i32);
        for y in ya..yb {
            for x in xa..xb {
                let d2 = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)) / (r * r);
                self.add(x, y, c, k * (-d2 * 1.6).exp());
            }
        }
    }

    pub fn spark(&mut self, s: Spark) {
        if s.a > 0.02 && s.x >= 0.0 && s.y >= 0.0 && s.x < self.w as f32 * 2.0 && s.y < self.h as f32 * 2.0 {
            self.sparks.push(s);
        }
    }

    /// Write the picture into `buf` at `at` over whatever is there. Untouched
    /// pixels let the cell beneath show; `fade` (0..1) dims the whole picture
    /// toward `ground` (for entrances and exits). Sparks become braille dots in
    /// cells whose two halves match; elsewhere they brighten the pixel instead.
    pub fn blit(&self, buf: &mut Buffer, at: (u16, u16), ground: Rgb, fade: f32) {
        let rows = self.h / 2;
        let cols = self.w;
        // Braille dots per cell, and the brightest colour among them.
        let mut dots: Vec<(u8, Rgb, f32)> = vec![(0, [0.0; 3], 0.0); cols * rows];
        let mut px = self.px.clone();
        let mut cover = self.cover.clone();
        for s in &self.sparks {
            let (dx, dy) = (s.x as usize, s.y as usize);
            let (cx, cy) = (dx / 2, dy / 4);
            if cx >= cols || cy >= rows {
                continue;
            }
            let (t, b) = ((cy * 2) * cols + cx, (cy * 2 + 1) * cols + cx);
            let uniform = (0..3).all(|k| (px[t][k] - px[b][k]).abs() < 0.04) && (cover[t] - cover[b]).abs() < 0.2;
            if uniform {
                let bit = match (dx % 2, dy % 4) {
                    (0, 0) => 0x01, (0, 1) => 0x02, (0, 2) => 0x04, (1, 0) => 0x08,
                    (1, 1) => 0x10, (1, 2) => 0x20, (0, _) => 0x40, _ => 0x80,
                };
                let d = &mut dots[cy * cols + cx];
                d.0 |= bit;
                if s.a > d.2 {
                    d.1 = s.color;
                    d.2 = s.a;
                }
            } else {
                // Too much detail here for a dot: the spark lights its half-pixel.
                let i = if dy % 4 < 2 { t } else { b };
                px[i] = lerp(px[i], s.color, s.a * 0.8);
                cover[i] = cover[i].max(s.a);
            }
        }
        for cy in 0..rows {
            for cx in 0..cols {
                let Some(cell) = buf.cell_mut((at.0 + cx as u16, at.1 + cy as u16)) else { continue };
                let (t, b) = ((cy * 2) * cols + cx, (cy * 2 + 1) * cols + cx);
                let (ct, cb) = (cover[t] * fade, cover[b] * fade);
                let d = dots[cy * cols + cx];
                if ct <= 0.003 && cb <= 0.003 && d.0 == 0 {
                    continue;
                }
                let under = |c: Color| if matches!(c, Color::Rgb(..)) { of(c) } else { ground };
                let base = under(cell.bg);
                let top = lerp(base, px[t], ct);
                let bot = lerp(base, px[b], cb);
                // Text stays text: light only tints the cell behind it.
                let sym = cell.symbol();
                let blank = sym == " " || sym == "▀" || sym.chars().next().is_some_and(|ch| ('\u{2800}'..='\u{28FF}').contains(&ch));
                // Light over text only tints it; a solid shape in front hides it.
                if !blank && ct.max(cb) < 0.6 {
                    cell.set_bg(to_color(lerp(top, bot, 0.5)));
                    continue;
                }
                if d.0 != 0 {
                    let bg = lerp(top, bot, 0.5);
                    let ch = char::from_u32(0x2800 + d.0 as u32).unwrap_or(' ');
                    cell.set_char(ch).set_fg(to_color(lerp(bg, d.1, d.2 * fade))).set_bg(to_color(bg));
                } else if to_color(top) == to_color(bot) {
                    cell.set_char(' ').set_bg(to_color(top));
                } else {
                    cell.set_char('▀').set_fg(to_color(top)).set_bg(to_color(bot));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn edges_are_anti_aliased_and_interiors_solid() {
        let mut c = Canvas::new(20, 10);
        c.poly(&[(2.0, 2.0), (17.5, 2.0), (17.5, 17.0), (2.0, 17.0)], [1.0, 0.0, 0.0], 1.0);
        assert!((c.cover[5 * 20 + 8] - 1.0).abs() < 1e-4, "interior");
        let edge = c.cover[5 * 20 + 17];
        assert!(edge > 0.4 && edge < 0.6, "half-covered right edge: {edge}");
        assert_eq!(c.cover[0], 0.0, "outside untouched");
        // A diagonal edge gives intermediate coverage, not a staircase of 0/1.
        let mut d = Canvas::new(20, 10);
        d.poly(&[(0.0, 0.0), (20.0, 20.0), (0.0, 20.0)], [1.0; 3], 1.0);
        let partial = d.cover.iter().filter(|v| **v > 0.05 && **v < 0.95).count();
        assert!(partial >= 15, "diagonal edge pixels partially covered: {partial}");
    }

    #[test]
    fn sparks_become_braille_over_flat_cells() {
        let mut c = Canvas::new(4, 2);
        c.fill([0.1, 0.1, 0.2]);
        c.spark(Spark { x: 1.0, y: 1.0, color: [1.0; 3], a: 1.0 });
        let area = Rect::new(0, 0, 4, 2);
        let mut buf = Buffer::empty(area);
        c.blit(&mut buf, (0, 0), [0.0; 3], 1.0);
        let s = buf.cell((0, 0)).unwrap().symbol().chars().next().unwrap() as u32;
        assert!((0x2801..=0x28FF).contains(&s), "braille dot drawn");
    }
}
