//! The backdrop: three ridgelines under a night sky, ordered-dithered into
//! half-block pixels and painted only into cells nothing else uses.
//!
//! The ridges pan at different speeds as the transcript scrolls (parallax) and
//! drift slowly while an agent works. When nothing moves, nothing is redrawn,
//! so the scene costs no CPU at rest.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::theme::{mix, Pal};

/// Camera for one paint.
#[derive(Clone, Copy, Default)]
pub struct Look {
    /// Transcript scroll, in lines from the bottom: drives the parallax.
    pub pan: f32,
    /// Seconds of agent work so far: the ridges drift only while this grows.
    pub drift: f32,
    /// 0..1: how warm the horizon glows (an agent at work warms it).
    pub warm: f32,
}

const BAYER: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(374_761_393) ^ (y as u32).wrapping_mul(668_265_263);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) & 0xFFFF) as f32 / 65535.0
}

/// Smooth 1-D value noise, three octaves, roughly 0..1.
fn ridge(x: f32, seed: i32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.55;
    let mut f = 1.0;
    for o in 0..3 {
        let p = x * f;
        let i = p.floor();
        let t = p - i;
        let t = t * t * (3.0 - 2.0 * t);
        let a = hash(i as i32, seed + o * 31);
        let b = hash(i as i32 + 1, seed + o * 31);
        sum += (a + (b - a) * t) * amp;
        amp *= 0.5;
        f *= 2.1;
    }
    sum / 0.9625
}

/// Quantize `u` (0..1) to `levels` steps with a 4×4 ordered dither.
fn dither(u: f32, x: u16, py: u16, levels: f32) -> f32 {
    let b = BAYER[((py & 3) * 4 + (x & 3)) as usize] as f32 / 16.0;
    ((u * levels + b).floor() / levels).clamp(0.0, 1.0)
}

fn dark(c: Color) -> bool {
    match c {
        Color::Rgb(r, g, b) => (r as u32 * 3 + g as u32 * 6 + b as u32) / 10 < 128,
        _ => true,
    }
}

struct Layer {
    /// Pixel row of each column's ridge top.
    top: Vec<f32>,
    color: Color,
}

pub struct Scene {
    frame: Rect,
    horizon: f32,
    night: bool,
    moon: (f32, f32, f32),
    moon_lit: Color,
    moon_dim: Color,
    sky_top: Color,
    sky_mid: Color,
    sky_low: Color,
    star: Color,
    rim: Color,
    layers: [Layer; 3],
    pan_far: f32,
}

impl Scene {
    /// Lay out the ridges for `frame` (the space the landscape spans; painting can
    /// cover any part of it). `horizon` is a fraction of the frame's height.
    pub fn new(frame: Rect, pal: &Pal, look: Look, horizon: f32) -> Scene {
        let h = frame.height as f32 * 2.0;
        let hz = h * horizon;
        let night = dark(pal.ground);
        let rgb = |x: u32| Color::Rgb((x >> 16) as u8, (x >> 8) as u8, x as u8);
        let w = look.warm;
        // Dusk: deep blue overhead, a kiln-warm band on the horizon that brightens
        // while an agent works, ridges stepping from lit haze to silhouette.
        let (sky_top, sky_mid, glow, far, mid, near, star) = if night {
            (
                pal.ground,
                rgb(0x141826),
                mix(rgb(0x3A2420), rgb(0x6A3418), w),
                rgb(0x262B3D),
                rgb(0x181B27),
                rgb(0x0A0B10),
                rgb(0xB8BCCB),
            )
        } else {
            (
                pal.ground,
                rgb(0xE4E6EE),
                mix(rgb(0xF2D6BE), rgb(0xF4BF92), w),
                rgb(0xC6CBD9),
                rgb(0xA9AFC2),
                rgb(0x868CA3),
                rgb(0x8A8F9E),
            )
        };
        let spec: [(f32, f32, f32, f32, f32, i32, Color); 3] = [
            // base, amp, wavelength, pan speed, drift speed, seed, colour
            (-0.14, 0.22, 34.0, 0.06, 0.20, 11, far),
            (0.04, 0.17, 19.0, 0.20, 0.55, 23, mid),
            (0.20, 0.13, 11.0, 0.50, 1.30, 37, near),
        ];
        let layers = spec.map(|(base, amp, wave, ps, ds, seed, color)| {
            let off = look.pan * ps + look.drift * ds;
            let top = (0..frame.width)
                .map(|cx| {
                    let x = (frame.x + cx) as f32 + off;
                    hz + base * h - ridge(x / wave, seed) * amp * h
                })
                .collect();
            Layer { top, color }
        });
        let mr = (frame.width as f32 / 36.0).clamp(2.5, 5.0);
        Scene {
            night,
            moon: (frame.width as f32 * 0.8 - look.pan * 0.01, hz * 0.28, mr),
            // By day the moon is a low warm sun.
            moon_lit: if night { rgb(0xE8E4D8) } else { rgb(0xF6B98A) },
            moon_dim: if night { rgb(0x6E6E78) } else { rgb(0xF3D3B6) },
            frame,
            horizon: hz,
            sky_top,
            sky_mid,
            sky_low: glow,
            star,
            rim: mix(glow, if night { rgb(0xFFB27A) } else { rgb(0xFFFFFF) }, 0.35),
            layers,
            pan_far: look.pan * 0.03 + look.drift * 0.08,
        }
    }

    /// The colour of one half-block pixel (frame-relative column, pixel row).
    fn pixel(&self, cx: u16, py: u16) -> Color {
        let x = self.frame.x + cx;
        let fy = py as f32;
        for l in self.layers.iter().rev() {
            let top = l.top[cx as usize];
            if fy >= top {
                let depth = fy - top;
                if depth < 1.0 {
                    return mix(l.color, self.rim, 0.45);
                }
                // Mist pooled in each valley: the crest catches light, the body fades down.
                let u = 1.0 - (depth / 10.0).min(1.0);
                return mix(l.color, self.sky_low, dither(u * 0.45, x, py, 4.0));
            }
        }
        if fy < self.horizon {
            // Moon: a disc with a dithered halo, far enough to barely pan.
            let (mx, my, mr) = self.moon;
            let dx = cx as f32 - mx;
            let dy = fy - my;
            let d = (dx * dx + dy * dy).sqrt();
            if d < mr {
                // A crescent's terminator: the lit limb faces the horizon glow.
                let ex = dx + mr * 0.55;
                let e = (ex * ex + (dy + mr * 0.3).powi(2)).sqrt();
                let lit = if !self.night || e >= mr * 0.95 { 1.0 } else { 0.0 };
                return mix(self.moon_lit, self.moon_dim, (1.0 - lit) * 0.55);
            }
            if d < mr * 2.4 {
                let u = 1.0 - (d - mr) / (mr * 1.4);
                let base = self.sky_at(fy, x, py);
                return mix(base, self.moon_dim, dither(u * u * 0.3, x, py, 4.0));
            }
            let sx = (x as f32 + self.pan_far).floor() as i32;
            let n = hash(sx, py as i32 * 7 + 3);
            if fy < self.horizon * 0.7 && n > 0.993 {
                let base = self.sky_at(fy, x, py);
                return if n > 0.9985 { self.star } else { mix(base, self.star, 0.3) };
            }
        }
        self.sky_at(fy, x, py)
    }

    fn sky_at(&self, fy: f32, x: u16, py: u16) -> Color {
        let u = (fy / self.horizon.max(1.0)).clamp(0.0, 1.0);
        if u < 0.6 {
            mix(self.sky_top, self.sky_mid, dither(u / 0.6, x, py, 4.0))
        } else {
            mix(self.sky_mid, self.sky_low, dither(((u - 0.6) / 0.4).powf(1.5), x, py, 4.0))
        }
    }
}

type Key = (Rect, u32, i32, i32, i32, Color);

thread_local! {
    /// The last two rendered landscapes (room and welcome use different horizons).
    static CACHE: std::cell::RefCell<Vec<(Key, std::rc::Rc<Vec<Color>>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Paint the landscape for `frame` into `region`, reusing the rendered pixels
/// while the camera hasn't moved enough to change any of them. While an agent
/// works the drift re-renders about four times a second; at rest, never.
pub fn paint(buf: &mut Buffer, frame: Rect, pal: &Pal, look: Look, horizon: f32, region: Rect, alpha: impl Fn(u16, u16) -> f32) {
    let q = Look { pan: (look.pan * 4.0).round() / 4.0, drift: (look.drift * 4.0).floor() / 4.0, warm: (look.warm * 20.0).round() / 20.0 };
    let key: Key = (frame, horizon.to_bits(), (q.pan * 4.0) as i32, (q.drift * 4.0) as i32, (q.warm * 20.0) as i32, pal.ground);
    let px = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(i) = c.iter().position(|(k, _)| *k == key) {
            return c[i].1.clone();
        }
        let scene = Scene::new(frame, pal, q, horizon);
        let rows = frame.height * 2;
        let mut v = Vec::with_capacity(frame.width as usize * rows as usize);
        for py in 0..rows {
            for cx in 0..frame.width {
                v.push(scene.pixel(cx, py));
            }
        }
        let v = std::rc::Rc::new(v);
        c.retain(|(k, _)| k.0 != key.0 || k.1 != key.1);
        if c.len() >= 2 {
            c.remove(0);
        }
        c.push((key, v.clone()));
        v
    });
    let ground = pal.ground;
    let w = frame.width as usize;
    let region = region.intersection(frame);
    for y in region.top()..region.bottom() {
        let row = (y - frame.y) as usize * 2;
        for x in region.left()..region.right() {
            let a = alpha(x, y);
            if a <= 0.01 {
                continue;
            }
            let Some(cell) = buf.cell_mut((x, y)) else { continue };
            if !(cell.bg == ground || cell.bg == Color::Reset) {
                continue;
            }
            let cx = (x - frame.x) as usize;
            let top = mix(ground, px[row * w + cx], a);
            let low = mix(ground, px[(row + 1) * w + cx], a);
            if cell.symbol() != " " {
                cell.set_bg(mix(top, low, 0.5));
            } else if top == low {
                cell.set_bg(top);
            } else {
                cell.set_symbol("▀").set_fg(top).set_bg(low);
            }
        }
    }
}

/// Is every cell of row `y` between `x0..x1` blank ground?
pub fn blank_row(buf: &Buffer, y: u16, x0: u16, x1: u16, ground: Color) -> bool {
    (x0..x1).all(|x| buf.cell((x, y)).is_none_or(|c| c.symbol() == " " && (c.bg == ground || c.bg == Color::Reset)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paints_only_blank_cells() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 40, 20);
        let mut buf = Buffer::empty(area);
        buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
        buf.set_string(5, 15, "hi", ratatui::style::Style::new().bg(pal.ground));
        paint(&mut buf, area, &pal, Look::default(), 0.6, area, |_, _| 1.0);
        assert_eq!(buf.cell((5, 15)).unwrap().symbol(), "h");
        let mut slab = Buffer::empty(area);
        slab.set_style(area, ratatui::style::Style::new().bg(pal.wall));
        paint(&mut slab, area, &pal, Look::default(), 0.6, area, |_, _| 1.0);
        assert_eq!(slab.cell((20, 19)).unwrap().bg, pal.wall);
        // The low rows are ridge, not ground.
        let low = buf.cell((20, 19)).unwrap();
        assert!(low.bg != pal.ground || low.fg != pal.ground);
    }

    #[test]
    fn panning_moves_the_near_ridge_more_than_the_far() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 60, 20);
        let a = Scene::new(area, &pal, Look::default(), 0.6);
        let b = Scene::new(area, &pal, Look { pan: 10.0, ..Look::default() }, 0.6);
        let moved = |i: usize| (0..60).map(|x| (a.layers[i].top[x] - b.layers[i].top[x]).abs()).sum::<f32>();
        assert!(moved(2) > moved(0));
    }
}
