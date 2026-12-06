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
    /// Which built-in landscape, and the seed that shapes its ridges.
    /// Each room derives both from its id, so every new chat gets its own.
    pub variant: u8,
    pub seed: i32,
}

#[derive(Clone, Copy, PartialEq)]
enum Feature {
    Plain,
    Aurora,
    Sea,
    Snow,
}

struct Preset {
    name: &'static str,
    /// sky_mid, glow cool, glow warm, far, mid, near, star
    night: [u32; 7],
    day: [u32; 7],
    /// base, amp, wavelength per ridge (far → near)
    ridge: [(f32, f32, f32); 3],
    /// 0 = rolling hills, 1 = jagged peaks
    sharp: f32,
    /// moon x, y (fractions of width / horizon), size multiplier
    moon: (f32, f32, f32),
    feature: Feature,
}

const PRESETS: [Preset; 5] = [
    Preset {
        name: "dusk",
        night: [0x141826, 0x3A2420, 0x6A3418, 0x262B3D, 0x181B27, 0x0A0B10, 0xB8BCCB],
        day: [0xE4E6EE, 0xF2D6BE, 0xF4BF92, 0xC6CBD9, 0xA9AFC2, 0x868CA3, 0x8A8F9E],
        ridge: [(-0.14, 0.22, 34.0), (0.04, 0.17, 19.0), (0.20, 0.13, 11.0)],
        sharp: 0.0,
        moon: (0.8, 0.28, 1.0),
        feature: Feature::Plain,
    },
    Preset {
        name: "peaks",
        night: [0x10182A, 0x1C2A40, 0x3A3A52, 0x2A3550, 0x1A2236, 0x0B0F18, 0xDDE6F5],
        day: [0xDCE8F4, 0xEEF2F8, 0xF6E6DA, 0xB9C9DE, 0x93A6C2, 0x6E7F9C, 0x9AA8BC],
        ridge: [(-0.22, 0.34, 22.0), (0.00, 0.24, 14.0), (0.22, 0.12, 9.0)],
        sharp: 0.85,
        moon: (0.22, 0.22, 0.8),
        feature: Feature::Snow,
    },
    Preset {
        name: "dunes",
        night: [0x1A1622, 0x40261C, 0x7A3A14, 0x3A2A28, 0x2A1E1E, 0x140E10, 0xD8C8B0],
        day: [0xF4E8D8, 0xF6D2A8, 0xF8B878, 0xE6C49C, 0xD4A878, 0xB88A5C, 0xB09070],
        ridge: [(-0.04, 0.12, 46.0), (0.10, 0.10, 30.0), (0.24, 0.08, 20.0)],
        sharp: 0.0,
        moon: (0.68, 0.36, 1.5),
        feature: Feature::Plain,
    },
    Preset {
        name: "aurora",
        night: [0x0C1420, 0x14262A, 0x2A3A30, 0x16222C, 0x0E161E, 0x06090C, 0xC8D8E0],
        day: [0xE2EEEE, 0xDDEFE6, 0xF0E2C8, 0xB8CCC8, 0x93ABA8, 0x6C8682, 0x8EA4A0],
        ridge: [(-0.10, 0.18, 26.0), (0.06, 0.20, 9.0), (0.22, 0.16, 6.0)],
        sharp: 0.55,
        moon: (0.12, 0.18, 0.7),
        feature: Feature::Aurora,
    },
    Preset {
        name: "sea",
        night: [0x101A2A, 0x22283A, 0x5A3428, 0x1C2436, 0x0A1220, 0x0A1220, 0xC0C8D8],
        day: [0xE0EAF2, 0xF0DCCC, 0xF6C49C, 0xB4C2D2, 0x8FA6BC, 0x8FA6BC, 0x8E98A8],
        ridge: [(-0.04, 0.12, 24.0), (9.0, 0.0, 1.0), (9.0, 0.0, 1.0)],
        sharp: 0.2,
        moon: (0.86, 0.40, 1.1),
        feature: Feature::Sea,
    },
];

/// Names of the built-in landscapes, in order.
pub fn names() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|p| p.name)
}

/// Index of a landscape by name.
pub fn by_name(n: &str) -> Option<u8> {
    PRESETS.iter().position(|p| p.name == n).map(|i| i as u8)
}

pub fn name(v: u8) -> &'static str {
    PRESETS[v as usize % PRESETS.len()].name
}

/// The landscape a room gets: picked from its id so each new chat differs
/// from the last, with a seed so two rooms on the same preset still differ.
pub fn for_room(id: u64) -> (u8, i32) {
    let h = hash(id as i32, 0x5EED) * 65535.0;
    ((id % PRESETS.len() as u64) as u8, h as i32)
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
    feature: Feature,
    seed: i32,
    /// Pixel row where open water starts (sea landscape).
    sea: f32,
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
        let pr = &PRESETS[look.variant as usize % PRESETS.len()];
        let c = if night { pr.night } else { pr.day };
        let (sky_top, sky_mid, glow, far, mid, near, star) =
            (pal.ground, rgb(c[0]), mix(rgb(c[1]), rgb(c[2]), w), rgb(c[3]), rgb(c[4]), rgb(c[5]), rgb(c[6]));
        let r = pr.ridge;
        let sd = look.seed;
        let spec: [(f32, f32, f32, f32, f32, i32, Color); 3] = [
            // base, amp, wavelength, pan speed, drift speed, seed, colour
            (r[0].0, r[0].1, r[0].2, 0.06, 0.20, 11 + sd, far),
            (r[1].0, r[1].1, r[1].2, 0.20, 0.55, 23 + sd, mid),
            (r[2].0, r[2].1, r[2].2, 0.50, 1.30, 37 + sd, near),
        ];
        let sharp = pr.sharp;
        let layers = spec.map(|(base, amp, wave, ps, ds, seed, color)| {
            let off = look.pan * ps + look.drift * ds;
            let top = (0..frame.width)
                .map(|cx| {
                    let x = (frame.x + cx) as f32 + off;
                    let n = ridge(x / wave, seed);
                    // Ridged noise folds the hills into peaks.
                    let n = n + ((1.0 - (2.0 * n - 1.0).abs()) - n) * sharp;
                    hz + base * h - n * amp * h
                })
                .collect();
            Layer { top, color }
        });
        let mr = (frame.width as f32 / 36.0).clamp(2.5, 5.0) * pr.moon.2;
        Scene {
            night,
            feature: pr.feature,
            seed: sd,
            sea: hz + 0.04 * h,
            moon: (frame.width as f32 * pr.moon.0 - look.pan * 0.01, hz * pr.moon.1, mr),
            // By day the moon is a low warm sun.
            moon_lit: if night { rgb(0xE8E4D8) } else { rgb(0xF6B98A) },
            moon_dim: if night { rgb(0x6E6E78) } else { rgb(0xF3D3B6) },
            frame,
            horizon: hz,
            sky_top,
            sky_mid,
            sky_low: glow,
            star,
            rim: if pr.feature == Feature::Snow {
                mix(far, rgb(0xF4F8FF), if night { 0.55 } else { 0.85 })
            } else {
                mix(glow, if night { rgb(0xFFB27A) } else { rgb(0xFFFFFF) }, 0.35)
            },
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
                if self.feature == Feature::Snow && depth < 3.0 && top < self.horizon - 2.0 {
                    return mix(l.color, self.rim, dither(0.8 - depth * 0.22, x, py, 3.0));
                }
                // Mist pooled in each valley: the crest catches light, the body fades down.
                let u = 1.0 - (depth / 10.0).min(1.0);
                return mix(l.color, self.sky_low, dither(u * 0.45, x, py, 4.0));
            }
        }
        if self.feature == Feature::Sea && fy >= self.sea {
            return self.water(cx, fy, x, py);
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

    /// Open water: the sky mirrored and broken into dithered swell lines,
    /// with the moon's path laid across it.
    fn water(&self, cx: u16, fy: f32, x: u16, py: u16) -> Color {
        let d = fy - self.sea;
        let deep = self.layers[1].color;
        let swell = hash(x as i32 / 3 + (d as i32) * 17, self.seed) > 0.72;
        let u = (d / (self.frame.height as f32 * 2.0 - self.sea).max(1.0)).clamp(0.0, 1.0);
        let base = mix(self.sky_low, deep, dither(u.powf(0.6), x, py, 4.0));
        let (mx, _, mr) = self.moon;
        let path = (cx as f32 - mx).abs() < mr * (1.0 + d * 0.06);
        if path && swell {
            return mix(base, self.moon_lit, 0.55);
        }
        if swell {
            return mix(base, self.sky_low, 0.35);
        }
        base
    }

    fn sky_at(&self, fy: f32, x: u16, py: u16) -> Color {
        let u = (fy / self.horizon.max(1.0)).clamp(0.0, 1.0);
        if self.feature == Feature::Aurora && self.night {
            // A curtain of light: a wavy band whose brightness falls off below it.
            let xf = x as f32 + self.pan_far * 2.0;
            let edge = self.horizon * (0.10 + 0.06 * ((xf / 9.0 + self.seed as f32).sin() + 0.5 * (xf / 4.3).sin()));
            let below = fy - edge;
            // Vertical rays: brightness varies along the band.
            let ray = 0.55 + 0.45 * hash((xf / 2.0) as i32, self.seed).powf(0.7);
            if (0.0..self.horizon * 0.30).contains(&below) {
                let k = (1.0 - below / (self.horizon * 0.30)) * ray;
                let green = Color::Rgb(0x3C, 0xB4, 0x8C);
                let base = if u < 0.6 {
                    mix(self.sky_top, self.sky_mid, dither(u / 0.6, x, py, 4.0))
                } else {
                    mix(self.sky_mid, self.sky_low, dither(((u - 0.6) / 0.4).powf(1.5), x, py, 4.0))
                };
                return mix(base, green, dither(k * k * 0.5, x, py, 4.0));
            }
        }
        if u < 0.6 {
            mix(self.sky_top, self.sky_mid, dither(u / 0.6, x, py, 4.0))
        } else {
            mix(self.sky_mid, self.sky_low, dither(((u - 0.6) / 0.4).powf(1.5), x, py, 4.0))
        }
    }
}

type Key = (Rect, u32, i32, i32, i32, Color, u8, i32);

thread_local! {
    /// The last two rendered landscapes (room and welcome use different horizons).
    static CACHE: std::cell::RefCell<Vec<(Key, std::rc::Rc<Vec<Color>>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Paint the landscape for `frame` into `region`, reusing the rendered pixels
/// while the camera hasn't moved enough to change any of them. While an agent
/// works the drift re-renders about four times a second; at rest, never.
pub fn paint(buf: &mut Buffer, frame: Rect, pal: &Pal, look: Look, horizon: f32, region: Rect, alpha: impl Fn(u16, u16) -> f32) {
    let q = Look { pan: (look.pan * 4.0).round() / 4.0, drift: (look.drift * 4.0).floor() / 4.0, warm: (look.warm * 20.0).round() / 20.0, ..look };
    let key: Key = (frame, horizon.to_bits(), (q.pan * 4.0) as i32, (q.drift * 4.0) as i32, (q.warm * 20.0) as i32, pal.ground, look.variant, look.seed);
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
