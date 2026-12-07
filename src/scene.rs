//! The backdrop: a sky of clouds lit by a low sun, after a painted sunset.
//! Two cloud layers drift at different speeds (parallax) as the transcript
//! scrolls and while an agent works; the light marches through each cloud
//! toward the sun, so edges glow gold and pink while bellies stay violet.
//! The bottom of the frame sinks into the ground colour, so text and the
//! composer always sit on dark.
//!
//! Drawn in half-block pixels with continuous colour (a fine ordered grain
//! gives it a painted texture). When nothing moves, nothing is redrawn.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::pix::{self, ease, lerp, Rgb};
use crate::theme::Pal;

/// Camera for one paint.
#[derive(Clone, Copy, Default)]
pub struct Look {
    /// Transcript scroll, in lines from the bottom: drives the parallax.
    pub pan: f32,
    /// Seconds of agent work so far: the clouds drift only while this grows.
    pub drift: f32,
    /// 0..1: how bright the sun burns (an agent at work warms it).
    pub warm: f32,
    /// Which built-in sky, and the seed that shapes its clouds.
    /// Each room derives both from its id, so every new chat gets its own.
    pub variant: u8,
    pub seed: i32,
    /// Seconds for the stars' twinkle (held still unless something animates).
    pub twinkle: f32,
}

struct Preset {
    name: &'static str,
    /// sky top, sky middle, horizon, cloud shadow, cloud light, cloud rim (sun side)
    sky: [u32; 6],
    /// Where the sun sits across the width (0..1).
    sun_x: f32,
    /// How much of the sky is cloud (0..1).
    cover: f32,
    stars: bool,
}

const PRESETS: [Preset; 5] = [
    Preset { name: "dusk", sky: [0x2A2656, 0x6858A6, 0xE69A7C, 0x463A74, 0xFFCB8C, 0xF2837A], sun_x: 0.52, cover: 0.62, stars: false },
    Preset { name: "dawn", sky: [0x1C2A58, 0x5876B4, 0xF0B9A2, 0x4F5A8C, 0xFFE4C4, 0xF6A4B2], sun_x: 0.30, cover: 0.55, stars: false },
    Preset { name: "ember", sky: [0x24162A, 0x642A46, 0xEE7438, 0x441E34, 0xFFB45E, 0xFF6848], sun_x: 0.68, cover: 0.66, stars: false },
    Preset { name: "storm", sky: [0x141A28, 0x323E58, 0x8A90A8, 0x283044, 0xC6CEE2, 0x98A6C6], sun_x: 0.42, cover: 0.78, stars: false },
    Preset { name: "night", sky: [0x0A0E1E, 0x18224A, 0x3C3C6C, 0x1A2042, 0x8A96C8, 0x6C7AB2], sun_x: 0.74, cover: 0.48, stars: true },
];

/// Names of the built-in skies, in order.
pub fn names() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|p| p.name)
}

/// Index of a sky by name.
pub fn by_name(n: &str) -> Option<u8> {
    PRESETS.iter().position(|p| p.name == n).map(|i| i as u8)
}

pub fn name(v: u8) -> &'static str {
    PRESETS[v as usize % PRESETS.len()].name
}

/// The sky a room gets: picked from its id so each new chat differs from the
/// last, with a seed so two rooms on the same sky still differ.
pub fn for_room(id: u64) -> (u8, i32) {
    let h = pix::hash(id as i32, 0x5EED) * 65535.0;
    ((id % PRESETS.len() as u64) as u8, h as i32)
}

pub fn is_night(c: Color) -> bool {
    match c {
        Color::Rgb(r, g, b) => (r as u32 * 3 + g as u32 * 6 + b as u32) / 10 < 128,
        _ => true,
    }
}

const BAYER: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

/// Four octaves of value noise with a little domain warp: billowing, not blotchy.
fn billow(x: f32, y: f32, seed: i32) -> f32 {
    let wx = pix::noise(x * 0.5 + 3.1, y * 0.5, seed + 9) - 0.5;
    let wy = pix::noise(x * 0.5, y * 0.5 + 7.7, seed + 13) - 0.5;
    let (x, y) = (x + wx * 1.6, y + wy * 1.1);
    // Big rounded masses, then cauliflower detail that only bites at the edges.
    let mut sum = 0.0;
    let mut amp = 0.55;
    let mut f = 1.0;
    for o in 0..5 {
        let n = pix::noise(x * f, y * f, seed + o * 31);
        // Higher octaves billow (puffs), the base stays smooth.
        let n = if o == 0 { n } else { 1.0 - (n * 2.0 - 1.0).abs() * 0.9 - 0.05 };
        sum += n * amp;
        amp *= 0.48;
        f *= 2.07;
    }
    sum / 1.04
}

struct Layer {
    /// Cloud size in pixels (horizontal, vertical).
    sx: f32,
    sy: f32,
    off: f32,
    seed: i32,
    /// Vertical band the layer lives in (fractions of the frame height) and how dark it is.
    band: (f32, f32),
    shade: f32,
}

pub struct Scene {
    w: f32,
    h: f32,
    horizon: f32,
    sun: (f32, f32),
    sky: [Rgb; 6],
    ground: Rgb,
    cover: f32,
    warm: f32,
    layers: [Layer; 2],
    /// Full colour: a fine grain for texture. Otherwise ordered dither so the
    /// 256-colour palette doesn't band.
    tc: bool,
}

impl Scene {
    pub fn new(frame: Rect, pal: &Pal, look: Look, horizon: f32) -> Scene {
        let (w, h) = (frame.width as f32, frame.height as f32 * 2.0);
        let night = is_night(pal.ground);
        let pr = &PRESETS[look.variant as usize % PRESETS.len()];
        let mut sky = pr.sky.map(pix::rgb);
        if !night {
            // By day the same sky, lifted and softened.
            for c in &mut sky {
                *c = lerp(*c, [1.0, 1.0, 1.0], 0.5);
            }
        }
        let hz = h * horizon;
        // Cloud scale follows the window, so a small terminal isn't all noise.
        let k = (w / 110.0).clamp(0.6, 1.6);
        let s = look.seed;
        Scene {
            w,
            h,
            horizon: hz,
            sun: (w * pr.sun_x, hz * 0.98),
            sky,
            ground: pix::of(pal.ground),
            cover: pr.cover,
            warm: look.warm,
            layers: [
                // Far: smaller, higher, slower.
                Layer { sx: 24.0 * k, sy: 12.0 * k, off: look.pan * 0.05 + look.drift * 0.35, seed: 11 + s, band: (0.0, 0.85), shade: 0.0 },
                // Near: big masses low on the frame, darker, faster.
                Layer { sx: 40.0 * k, sy: 19.0 * k, off: look.pan * 0.22 + look.drift * 1.1, seed: 37 + s, band: (0.35, 1.25), shade: 0.35 },
            ],
            tc: crate::theme::truecolor(),
        }
    }

    fn sky_at(&self, y: f32) -> Rgb {
        let v = (y / self.horizon.max(1.0)).clamp(0.0, 1.3);
        let [top, mid, low, ..] = self.sky;
        if v < 0.55 {
            lerp(top, mid, ease(v / 0.55))
        } else {
            lerp(mid, low, ease(((v - 0.55) / 0.45).min(1.0)))
        }
    }

    /// Cloud density of one layer at a pixel, 0..1.
    fn density(&self, l: &Layer, x: f32, y: f32) -> f32 {
        let v = y / self.h;
        // Clouds thin out at the band's edges and frame the middle of the sky:
        // denser toward the sides, a clearing over the centre.
        let band = ease(((v - l.band.0) / 0.25).min(1.0)) * ease(((l.band.1 - v) / 0.3).min(1.0));
        let u = x / self.w - 0.5;
        let frame = 0.72 + 0.55 * (u.abs() * 2.0).min(1.0).powf(1.4) - 0.25 * (-((v - 0.42) / 0.16).powi(2)).exp() * (1.0 - u.abs() * 2.0).max(0.0);
        let t = 1.0 - self.cover;
        // billow() stays below 1, so where the envelope alone can't clear the cover
        // threshold there is no cloud: skip the noise (most of the clear sky).
        if band * frame <= t * 0.8 {
            return 0.0;
        }
        let n = billow((x + l.off) / l.sx, y / l.sy, l.seed);
        ((n * band * frame - t * 0.8) / 0.11).clamp(0.0, 1.0)
    }

    /// One half-block pixel.
    fn pixel(&self, x: f32, y: f32) -> Rgb {
        let [_, _, low, shadow, lit, rim] = self.sky;
        let mut col = self.sky_at(y);
        // The sun: a soft disc of glow under the clouds.
        let (dx, dy) = ((x - self.sun.0) / self.w, (y - self.sun.1) / self.h);
        let d2 = dx * dx * 3.0 + dy * dy * 9.0;
        let glow = (-d2 * 9.0).exp() * (0.55 + 0.45 * self.warm) + (-d2 * 1.6).exp() * 0.25;
        col = lerp(col, lerp(low, rim, 0.4), glow.min(1.0) * 0.6);
        for l in &self.layers {
            let d = self.density(l, x, y);
            if d <= 0.0 {
                continue;
            }
            // March toward the sun through the cloud: less in the way, more light.
            let (tx, ty) = (self.sun.0 - x, self.sun.1 - y);
            let len = (tx * tx + ty * ty).sqrt().max(1.0);
            // Light comes from the sun and from above: cloud tops catch it.
            let (ux, uy) = (tx / len * 0.6, ty / len * 0.6 - 0.8);
            let ul = (ux * ux + uy * uy).sqrt();
            let (stx, sty) = (ux / ul * l.sx * 0.10, uy / ul * l.sy * 0.16);
            let mut occl = 0.0;
            for k in 1..=3 {
                occl += self.density(l, x + stx * k as f32, y + sty * k as f32);
            }
            let light = (-occl * 1.3).exp();
            // Facing the sun: rim-lit and warm. Away: violet shadow.
            let near_sun = (-d2 * 2.2).exp();
            let mut c = lerp(shadow, lit, ease(light) * (0.55 + 0.45 * near_sun) + self.warm * 0.08);
            c = lerp(c, rim, (light * (1.0 - light) * 2.2 * (0.4 + near_sun)).min(0.7));
            c = lerp(c, self.ground, l.shade);
            // Soft edges: thin cloud lets the sky through.
            col = lerp(col, c, ease(d));
        }
        // Sink into the ground toward the bottom, so text sits on dark.
        let v = y / self.h;
        lerp(col, self.ground, ease(((v - 0.48) / 0.52).clamp(0.0, 1.0)).powf(0.85) * 0.94)
    }

    /// Texture: a fine ordered grain in full colour, a proper dither otherwise.
    fn finish(&self, c: Rgb, x: u16, py: u16) -> Rgb {
        let b = BAYER[((py & 3) * 4 + (x & 3)) as usize] as f32 / 16.0 - 0.5;
        let levels = if self.tc { 28.0 } else { 6.0 };
        c.map(|v| ((v * levels + b).round() / levels).clamp(0.0, 1.0))
    }
}

type Key = (Rect, u32, u32, u32, u32, Color, u8, i32);

/// Seconds of drift between sky renders: the near layer moves ~0.3 px a step.
const DRIFT_STEP: f32 = 0.25;

thread_local! {
    /// The last two rendered skies (room and welcome use different horizons).
    static CACHE: std::cell::RefCell<Vec<(Key, std::rc::Rc<(Vec<Rgb>, Vec<bool>)>)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Paint the sky for `frame` into `region`. Rendered pixels are kept while the
/// camera is still, so a resting screen costs nothing; while it moves (scroll,
/// drift) it re-renders in the smallest steps that show.
pub fn paint(buf: &mut Buffer, frame: Rect, pal: &Pal, look: Look, horizon: f32, region: Rect, alpha: impl Fn(u16, u16) -> f32) {
    // The clouds drift about a pixel a second while an agent works, and warmth eases
    // over half a second: rendering them at frame rate (up to 120 times a second,
    // ~10 noise lookups a pixel) bought nothing visible. Step each to the smallest
    // change that shows, so a working screen re-renders the sky ~4 times a second.
    let mut look = look;
    look.drift = (look.drift / DRIFT_STEP).floor() * DRIFT_STEP;
    look.warm = (look.warm * 24.0).round() / 24.0;
    // Scrolling glides through fractional lines, but a line moves the near layer
    // only ~0.2 px: whole lines look the same and render once per line, not per frame.
    look.pan = look.pan.round();
    let key: Key = (frame, horizon.to_bits(), look.pan.to_bits(), look.drift.to_bits(), look.warm.to_bits(), pal.ground, look.variant, look.seed);
    let data = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(i) = c.iter().position(|(k, _)| *k == key) {
            return c[i].1.clone();
        }
        let scene = Scene::new(frame, pal, look, horizon);
        let rows = frame.height * 2;
        let stars = PRESETS[look.variant as usize % PRESETS.len()].stars && is_night(pal.ground);
        // The same sky a moment earlier (only drift, warmth or pan moved). A pixel
        // keeps its old colour unless it moved by more than a grain step: otherwise
        // the grain flickers across the whole sky on every drift step, and every flip
        // is an escape sequence to the terminal. Only what visibly moved is resent.
        let prev = c
            .iter()
            .rev()
            .find(|(k, _)| k.0 == key.0 && k.1 == key.1 && k.5 == key.5 && k.6 == key.6 && k.7 == key.7)
            .map(|(_, d)| d.clone());
        let step = if scene.tc { 1.5 / 28.0 } else { 0.0 };
        let mut v = Vec::with_capacity(frame.width as usize * rows as usize);
        let mut clear = Vec::with_capacity(v.capacity());
        for py in 0..rows {
            for cx in 0..frame.width {
                let (x, y) = (cx as f32 + 0.5, py as f32 + 0.5);
                let mut p = scene.finish(scene.pixel(x, y), frame.x + cx, py);
                if let Some(old) = prev.as_ref().and_then(|d| d.0.get(v.len())) {
                    if (0..3).all(|i| (p[i] - old[i]).abs() <= step) {
                        p = *old;
                    }
                }
                v.push(p);
                // Only skies that show stars need to know where it's clear.
                clear.push(stars && y < scene.horizon * 0.8 && scene.layers.iter().all(|l| scene.density(l, x, y) < 0.02));
            }
        }
        let v = std::rc::Rc::new((v, clear));
        c.retain(|(k, _)| k.0 != key.0 || k.1 != key.1);
        if c.len() >= 2 {
            c.remove(0);
        }
        c.push((key, v.clone()));
        v
    });
    let (px, clear) = (&data.0, &data.1);
    let ground = pix::of(pal.ground);
    let pr = &PRESETS[look.variant as usize % PRESETS.len()];
    let stars = pr.stars && is_night(pal.ground);
    let pan_far = look.pan * 0.03 + look.drift * 0.08;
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
            if !(cell.bg == pal.ground || cell.bg == Color::Reset) {
                continue;
            }
            let cx = (x - frame.x) as usize;
            let top = lerp(ground, px[row * w + cx], a);
            let low = lerp(ground, px[(row + 1) * w + cx], a);
            if cell.symbol() != " " {
                cell.set_bg(pix::to_color(lerp(top, low, 0.5)));
                continue;
            }
            // Stars in clear night sky, in braille: a dot each, twinkling slowly.
            let wx = ((x as f32 + pan_far) * 2.0).floor() as i32;
            let n = pix::hash(wx / 2, y as i32 * 7 + 3);
            if stars && clear[row * w + cx] && clear[(row + 1) * w + cx] && n > 0.965 {
                let bit = [0x01, 0x02, 0x04, 0x40, 0x08, 0x10, 0x20, 0x80][(pix::hash(wx / 2, y as i32) * 7.99) as usize];
                let tw = 0.6 + 0.4 * (look.twinkle * (0.5 + pix::hash(wx, 5) * 1.5) + pix::hash(wx, 9) * std::f32::consts::TAU).sin();
                let b = (0.35 + 0.65 * ((n - 0.965) / 0.035).powi(2)) * tw * a;
                let bg = lerp(top, low, 0.5);
                cell.set_char(char::from_u32(0x2800 + bit).unwrap_or(' ')).set_fg(pix::to_color(lerp(bg, pix::rgb(0xDDE4FF), b))).set_bg(pix::to_color(bg));
            } else if pix::to_color(top) == pix::to_color(low) {
                cell.set_bg(pix::to_color(top));
            } else {
                cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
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
    fn paints_only_blank_cells_and_sinks_to_ground() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 60, 30);
        let mut buf = Buffer::empty(area);
        buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
        buf.set_string(5, 15, "hi", ratatui::style::Style::new().bg(pal.ground));
        paint(&mut buf, area, &pal, Look::default(), 0.6, area, |_, _| 1.0);
        assert_eq!(buf.cell((5, 15)).unwrap().symbol(), "h");
        let mut slab = Buffer::empty(area);
        slab.set_style(area, ratatui::style::Style::new().bg(pal.wall));
        paint(&mut slab, area, &pal, Look::default(), 0.6, area, |_, _| 1.0);
        assert_eq!(slab.cell((20, 10)).unwrap().bg, pal.wall);
        // The sky is lit up top and dark at the bottom.
        let lum = |c: Color| match c { Color::Rgb(r, g, b) => r as u32 + g as u32 + b as u32, _ => 0 };
        assert!(lum(buf.cell((30, 4)).unwrap().bg) > lum(buf.cell((30, 29)).unwrap().bg) + 60);
    }

    #[test]
    fn panning_moves_the_near_layer_more_than_the_far() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 60, 20);
        let a = Scene::new(area, &pal, Look::default(), 0.6);
        let b = Scene::new(area, &pal, Look { pan: 10.0, ..Look::default() }, 0.6);
        assert!(b.layers[1].off - a.layers[1].off > b.layers[0].off - a.layers[0].off);
    }
}
