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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Weather {
    pub cloud_cover: f32,
    pub rain_intensity: f32,
    pub snow_intensity: f32,
    pub fog: f32,
    pub storm: bool,
    pub wind_vx: f32,
    pub wind_kmh: f32,
    pub temp_c: f32,
    pub day_frac: f32,
    pub is_evening: bool,
    pub sun_x: f32,
    pub moon_x: f32,
    pub moon_elev: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WeatherKey {
    cloud: u8,
    rain: u8,
    snow: u8,
    fog: u8,
    storm: bool,
    temp: i8,
    day: i8,
    evening: bool,
    sun_x: u8,
    moon_x: u8,
    moon_elev: u8,
}

impl Weather {
    fn key(self) -> WeatherKey {
        WeatherKey {
            cloud: (self.cloud_cover * 40.0).round() as u8,
            rain: (self.rain_intensity * 20.0).round() as u8,
            snow: (self.snow_intensity * 20.0).round() as u8,
            fog: (self.fog * 20.0).round() as u8,
            storm: self.storm,
            temp: self.temp_c.round().clamp(-60.0, 60.0) as i8,
            day: (self.day_frac * 32.0).round().clamp(-32.0, 32.0) as i8,
            evening: self.is_evening,
            sun_x: (self.sun_x * 40.0).round() as u8,
            moon_x: (self.moon_x * 40.0).round() as u8,
            moon_elev: (self.moon_elev * 24.0).round() as u8,
        }
    }
}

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
    pub weather: Option<Weather>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mood {
    Dusk,
    Dawn,
    Ember,
    Storm,
    Night,
    Aurora,
    Peaks,
    Dunes,
    Sea,
}

struct Preset {
    name: &'static str,
    desc: &'static str,
    /// sky top, sky middle, horizon, cloud shadow, cloud light, cloud rim (sun side)
    sky: [u32; 6],
    /// Where the sun sits across the width (0..1).
    sun_x: f32,
    /// How much of the sky is cloud (0..1).
    cover: f32,
    stars: bool,
    mood: Mood,
}

const PRESETS: [Preset; 9] = [
    Preset { name: "dusk", desc: "violet twilight and peach cloud rims", sky: [0x2A2656, 0x6858A6, 0xE69A7C, 0x463A74, 0xFFCB8C, 0xF2837A], sun_x: 0.52, cover: 0.62, stars: false, mood: Mood::Dusk },
    Preset { name: "dawn", desc: "soft blue morning and rose mist", sky: [0x1C2A58, 0x5876B4, 0xF0B9A2, 0x4F5A8C, 0xFFE4C4, 0xF6A4B2], sun_x: 0.30, cover: 0.55, stars: false, mood: Mood::Dawn },
    Preset { name: "ember", desc: "warm copper and glowing kiln embers", sky: [0x24162A, 0x642A46, 0xEE7438, 0x441E34, 0xFFB45E, 0xFF6848], sun_x: 0.68, cover: 0.64, stars: false, mood: Mood::Ember },
    Preset { name: "storm", desc: "slate thunderheads, lightning and rain", sky: [0x141A28, 0x323E58, 0x8A90A8, 0x283044, 0xC6CEE2, 0x98A6C6], sun_x: 0.42, cover: 0.78, stars: false, mood: Mood::Storm },
    Preset { name: "night", desc: "deep indigo sky, crescent moon and stars", sky: [0x0A0E1E, 0x18224A, 0x3C3C6C, 0x1A2042, 0x8A96C8, 0x6C7AB2], sun_x: 0.74, cover: 0.46, stars: true, mood: Mood::Night },
    Preset { name: "aurora", desc: "polar night with swaying northern lights", sky: [0x07131E, 0x0E3A4A, 0x3CE6B0, 0x13263E, 0x56F2BE, 0x8A78FF], sun_x: 0.48, cover: 0.44, stars: true, mood: Mood::Aurora },
    Preset { name: "peaks", desc: "crisp alpine twilight over layered ridges", sky: [0x182442, 0x3A5886, 0xC9D8EE, 0x283B5E, 0xE6EEF8, 0x9EBEE8], sun_x: 0.36, cover: 0.52, stars: false, mood: Mood::Peaks },
    Preset { name: "dunes", desc: "apricot desert sunset over rolling dunes", sky: [0x2C1820, 0x7A3C38, 0xF0A862, 0x4A2628, 0xFFD08C, 0xF48A5A], sun_x: 0.62, cover: 0.38, stars: false, mood: Mood::Dunes },
    Preset { name: "sea", desc: "coastal cobalt sky and sunlit rolling surf", sky: [0x0B1F3A, 0x18527C, 0x6ECED8, 0x14385A, 0xA8EEEC, 0x74C8EA], sun_x: 0.28, cover: 0.48, stars: false, mood: Mood::Sea },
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

/// Short description of a built-in sky, for menus.
pub fn desc(n: &str) -> &'static str {
    PRESETS.iter().find(|p| p.name == n).map_or("", |p| p.desc)
}

/// Next sky index after `v`, wrapping around.
pub fn next_variant(v: u8) -> u8 {
    ((v as usize + 1) % PRESETS.len()) as u8
}

/// Accent colour for one preset, used as a swatch dot in `/scene`.
pub fn preview_color(v: u8) -> Color {
    pix::to_color(pix::rgb(PRESETS[v as usize % PRESETS.len()].sky[2]))
}

pub fn weather_preview_color(w: Weather) -> Color {
    let (sky, _, _, _) = weather_palette(w);
    pix::to_color(sky[2])
}

fn lerp_pal(a: [Rgb; 6], b: [Rgb; 6], t: f32) -> [Rgb; 6] {
    let t = t.clamp(0.0, 1.0);
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
        lerp(a[3], b[3], t),
        lerp(a[4], b[4], t),
        lerp(a[5], b[5], t),
    ]
}

fn hex_pal(h: [u32; 6]) -> [Rgb; 6] {
    h.map(pix::rgb)
}

fn weather_palette(w: Weather) -> ([Rgb; 6], f32, (f32, f32), bool) {
    let night_pal = hex_pal([0x080C1C, 0x131F44, 0x2F3B68, 0x17203E, 0x7E8EC2, 0x9BB0E2]);
    let dawn_pal = hex_pal([0x1A2856, 0x5272AE, 0xF0B298, 0x4A5484, 0xFFE2BE, 0xF59FB0]);
    let dusk_pal = hex_pal([0x241F4C, 0x6A4E94, 0xEE8E64, 0x46366E, 0xFFD086, 0xF47F6A]);
    let day_pal = hex_pal([0x10346A, 0x2460A4, 0x6AAAE0, 0x3A5884, 0xEDF4FF, 0xFFEBC8]);
    let twilight = if w.is_evening { dusk_pal } else { dawn_pal };
    let mut sky = if w.day_frac < 0.0 {
        lerp_pal(night_pal, twilight, ease((w.day_frac + 1.0).clamp(0.0, 1.0)))
    } else {
        lerp_pal(twilight, day_pal, ease((w.day_frac / 0.38).clamp(0.0, 1.0)))
    };

    let day_vis = ((w.day_frac + 0.35) / 0.7).clamp(0.0, 1.0);
    if w.temp_c <= 2.0 {
        let cold = ((2.0 - w.temp_c) / 16.0).clamp(0.0, 0.32) * day_vis;
        sky[2] = lerp(sky[2], pix::rgb(0x9BC2E8), cold);
        sky[5] = lerp(sky[5], pix::rgb(0xDAF0FF), cold);
    } else if w.temp_c >= 26.0 {
        let hot = ((w.temp_c - 26.0) / 14.0).clamp(0.0, 0.28) * day_vis;
        sky[2] = lerp(sky[2], pix::rgb(0xF0AE74), hot);
        sky[5] = lerp(sky[5], pix::rgb(0xFFD998), hot);
    }

    let overcast_k = ((w.cloud_cover - 0.30) / 0.70).clamp(0.0, 1.0);
    if overcast_k > 0.0 {
        let oc_day = hex_pal([0x1E293A, 0x394960, 0x728094, 0x2F3B4D, 0xAEBAC9, 0xC8D2DE]);
        let oc_night = hex_pal([0x0B0F1A, 0x182032, 0x323D52, 0x171E2C, 0x4E5B74, 0x67758E]);
        sky = lerp_pal(sky, lerp_pal(oc_night, oc_day, day_vis), overcast_k * 0.78);
    }

    if w.rain_intensity > 0.0 || w.storm {
        let r_day = hex_pal([0x131B2A, 0x2B3952, 0x647490, 0x212B3E, 0x99A8C2, 0xB4C2DA]);
        let r_night = hex_pal([0x090D18, 0x151D30, 0x2E3B56, 0x141B2B, 0x4E5C78, 0x667694]);
        let k = (w.rain_intensity * 0.75 + if w.storm { 0.35 } else { 0.0 }).clamp(0.0, 0.92);
        sky = lerp_pal(sky, lerp_pal(r_night, r_day, day_vis), k);
    }

    if w.snow_intensity > 0.0 {
        let s_day = hex_pal([0x17243A, 0x354B6B, 0x8BA2C0, 0x2C3D57, 0xD8E6F8, 0xEEF6FF]);
        let s_night = hex_pal([0x0C1324, 0x1A2742, 0x3E5070, 0x192338, 0x7488AA, 0x94A8CA]);
        sky = lerp_pal(sky, lerp_pal(s_night, s_day, day_vis), (w.snow_intensity * 0.85).clamp(0.0, 0.9));
    }

    if w.fog > 0.0 {
        let f_day = hex_pal([0x24303E, 0x4A5A6C, 0x95A4B2, 0x425162, 0xC2CED9, 0xD8E2EA]);
        let f_night = hex_pal([0x101622, 0x1E2838, 0x3D4B5E, 0x1D2635, 0x58687C, 0x708094]);
        sky = lerp_pal(sky, lerp_pal(f_night, f_day, day_vis), (w.fog * 0.74).clamp(0.0, 0.85));
    }

    let cover = (if w.cloud_cover <= 0.04 { 0.06 } else { 0.14 + w.cloud_cover * 0.80 } + w.fog * 0.14).clamp(0.05, 0.94);
    let sun_pos = if w.day_frac >= -0.15 {
        (w.sun_x.clamp(0.08, 0.92), (0.98 - 0.70 * w.day_frac.max(0.0)).clamp(0.22, 1.0))
    } else {
        (w.moon_x.clamp(0.12, 0.88), (0.90 - 0.56 * w.moon_elev).clamp(0.26, 0.95))
    };
    let stars = w.day_frac < -0.15 && !w.storm && w.fog < 0.75;
    (sky, cover, sun_pos, stars)
}

fn match_luminance(src: Rgb, target: Rgb) -> Rgb {
    let lum = |c: Rgb| (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).max(0.01);
    let scale = (lum(target) / lum(src)).clamp(0.25, 2.2);
    src.map(|v| (v * scale).clamp(0.0, 1.0))
}

fn blend_mood_under_weather(mut sky: [Rgb; 6], pr: &Preset, wx: Weather) -> [Rgb; 6] {
    let tint = pr.sky.map(pix::rgb);
    let k = if wx.storm || wx.fog > 0.7 { 0.08 } else { 0.16 };
    for i in 0..6 {
        let matched = match_luminance(tint[i], sky[i]);
        sky[i] = lerp(sky[i], matched, k);
    }
    sky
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
    mood: Mood,
    pan: f32,
    drift: f32,
    seed: i32,
    weather: Option<Weather>,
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
        let (mut sky, cover, sun_norm, mood) = if let Some(wx) = look.weather {
            let (sky, mut cover, sun_norm, _) = weather_palette(wx);
            let sky = blend_mood_under_weather(sky, pr, wx);
            if pr.mood == Mood::Storm {
                cover = (cover + 0.06).min(0.95);
            }
            (sky, cover, sun_norm, pr.mood)
        } else {
            (pr.sky.map(pix::rgb), pr.cover, (pr.sun_x, 0.98), pr.mood)
        };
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
            sun: (w * sun_norm.0, hz * sun_norm.1),
            sky,
            ground: pix::of(pal.ground),
            cover,
            warm: look.warm,
            mood,
            pan: look.pan,
            drift: look.drift,
            seed: s,
            weather: look.weather,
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
        let glow_k = if let Some(wx) = self.weather {
            let sun_vis = (1.0 - wx.cloud_cover * 0.65) * (1.0 - wx.fog * 0.65);
            let day_k = ((wx.day_frac + 0.35) / 0.7).clamp(0.0, 1.0);
            (0.18 + 0.48 * day_k) * sun_vis
        } else if matches!(self.mood, Mood::Night | Mood::Aurora) {
            0.18
        } else {
            0.60
        };
        col = lerp(col, lerp(low, rim, 0.4), glow.min(1.0) * glow_k);
        if let Some(wx) = self.weather {
            if wx.day_frac > -0.04 && wx.cloud_cover < 0.74 && wx.fog < 0.65 && !wx.storm {
                let vis = ((wx.day_frac + 0.04) / 0.25).clamp(0.0, 1.0) * (1.0 - wx.cloud_cover / 0.74) * (1.0 - wx.fog / 0.65);
                let sr = (self.h * 0.068).max(2.6);
                let dist = ((x - self.sun.0).powi(2) + ((y - self.sun.1) * 0.95).powi(2)).sqrt();
                let corona = (-((dist / sr) * 0.48).powi(2)).exp() * 0.34 * vis;
                col = lerp(col, rim, corona);
                if dist < sr {
                    let edge = ((sr - dist) / 1.1).clamp(0.0, 1.0);
                    let disc = lerp(rim, [1.0, 0.97, 0.88], 0.75);
                    col = lerp(col, disc, ease(edge) * 0.82 * vis);
                }
            } else if wx.day_frac < -0.05 && wx.fog < 0.75 {
                let vis = ((-wx.day_frac - 0.05) / 0.45).clamp(0.0, 1.0) * (1.0 - wx.cloud_cover * 0.72) * (1.0 - wx.fog / 0.75);
                let mx = self.w * wx.moon_x.clamp(0.12, 0.88);
                let my = self.horizon * (0.90 - 0.56 * wx.moon_elev).clamp(0.26, 0.95);
                let mr = (self.h * 0.082).max(3.0);
                let d_main = ((x - mx).powi(2) + ((y - my) * 0.95).powi(2)).sqrt();
                let d_cut = ((x - (mx - mr * 0.42)).powi(2) + ((y - (my - mr * 0.22)) * 0.95).powi(2)).sqrt();
                let halo = (-((d_main / mr) * 0.55).powi(2)).exp() * 0.24 * vis;
                col = lerp(col, lit, halo);
                if d_main < mr && d_cut > mr * 0.82 {
                    let edge = ((mr - d_main) / 1.2).clamp(0.0, 1.0) * ((d_cut - mr * 0.82) / 1.2).clamp(0.0, 1.0);
                    col = lerp(col, [0.95, 0.96, 1.0], ease(edge) * 0.90 * vis);
                }
            }
        }
        match self.mood {
            Mood::Aurora => {
                let aurora_vis = match self.weather {
                    Some(wx) if wx.day_frac < -0.05 && !wx.storm && wx.fog < 0.75 => {
                        ((-wx.day_frac - 0.05) / 0.45).clamp(0.0, 1.0) * (1.0 - wx.cloud_cover * 0.6)
                    }
                    Some(_) => 0.0,
                    None => 1.0,
                };
                if aurora_vis > 0.0 {
                    let v = y / self.h;
                    let band = (-((v - 0.31) / 0.22).powi(2)).exp();
                    let u = x / self.w.max(1.0);
                    let wave = (u * 7.5 + self.drift * 0.45 + v * 3.2).sin() * 0.5 + 0.5;
                    let wave2 = (u * 12.0 - self.drift * 0.30 + 1.4).sin() * 0.5 + 0.5;
                    let curtain = (pix::noise(x / (self.w * 0.16).max(1.0) + self.drift * 0.14, v * 2.1, self.seed + 71) * 1.2 - 0.32).clamp(0.0, 1.0);
                    let veil = band * curtain * (0.30 + 0.45 * wave + 0.25 * wave2);
                    let aurora_pal = if self.weather.is_some() {
                        (pix::rgb(0x3CE6B0), pix::rgb(0x8A78FF))
                    } else {
                        (low, rim)
                    };
                    let ribbon = lerp(aurora_pal.0, aurora_pal.1, wave * 0.65 + wave2 * 0.35);
                    col = lerp(col, ribbon, (veil * 0.82 * aurora_vis).clamp(0.0, 0.82));
                }
            }
            Mood::Night if self.weather.is_none() => {
                // Crescent moon high in clear evening sky with soft halo.
                let (mx, my) = (self.w * 0.78, self.horizon * 0.36);
                let mr = (self.h * 0.085).max(3.2);
                let d_main = ((x - mx).powi(2) + ((y - my) * 0.95).powi(2)).sqrt();
                let d_cut = ((x - (mx - mr * 0.42)).powi(2) + ((y - (my - mr * 0.22)) * 0.95).powi(2)).sqrt();
                let halo = (-((d_main / mr) * 0.55).powi(2)).exp() * 0.24;
                col = lerp(col, lit, halo);
                if d_main < mr && d_cut > mr * 0.82 {
                    let edge = ((mr - d_main) / 1.2).clamp(0.0, 1.0) * ((d_cut - mr * 0.82) / 1.2).clamp(0.0, 1.0);
                    col = lerp(col, [0.95, 0.96, 1.0], ease(edge) * 0.92);
                }
            }
            Mood::Dawn => {
                let mist = (-((y - self.horizon) / (self.h * 0.14).max(1.0)).powi(2)).exp();
                col = lerp(col, lit, mist * if self.weather.is_some() { 0.24 } else { 0.32 });
            }
            Mood::Ember => {
                let hearth = (-((y - self.horizon * 1.05) / (self.h * 0.18).max(1.0)).powi(2)).exp();
                let warm_glow = if self.weather.is_some() { lerp(rim, pix::rgb(0xFF8848), 0.35) } else { rim };
                let k = if self.weather.is_some() { 0.20 + 0.12 * self.warm } else { 0.28 + 0.16 * self.warm };
                col = lerp(col, warm_glow, hearth * k);
            }
            _ => {}
        }
        for l in &self.layers {
            if self.mood == Mood::Sea && y > self.horizon * 0.98 {
                continue;
            }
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
        if let Some(wx) = self.weather {
            if wx.fog > 0.05 {
                let mist = (-((y - self.horizon * 0.92) / (self.h * 0.24).max(1.0)).powi(2)).exp();
                let wisp = 0.72 + 0.28 * pix::noise((x + self.drift * 0.6) / (self.w * 0.22).max(1.0), y / (self.h * 0.14).max(1.0), self.seed + 53);
                col = lerp(col, lit, (mist * wisp * wx.fog * 0.56).clamp(0.0, 0.65));
            }
        }
        match self.mood {
            Mood::Peaks => {
                let snow_cap = self.weather.map_or(0.0, |wx| {
                    (wx.snow_intensity * 0.65 + ((1.5 - wx.temp_c) / 10.0).clamp(0.0, 0.35)).clamp(0.0, 0.7)
                });
                let u0 = x / self.w.max(1.0) + self.pan * 0.002;
                let ridge0 = self.horizon * 0.78
                    + (pix::noise(u0 * 4.5, 1.7, self.seed + 11) - 0.5) * self.h * 0.24
                    - (u0 * 9.0 + 0.8).sin().abs() * self.h * 0.08;
                if y >= ridge0 {
                    let rim_k = (1.0 - (y - ridge0) / 3.2).clamp(0.0, 1.0);
                    let m_far = lerp(shadow, self.sky[1], 0.45);
                    col = lerp(m_far, lerp(lit, [0.95, 0.97, 1.0], snow_cap), rim_k * (0.55 + snow_cap * 0.3));
                }
                let u1 = x / self.w.max(1.0) + self.pan * 0.006;
                let ridge1 = self.horizon * 0.98
                    + (pix::noise(u1 * 6.5, 3.1, self.seed + 41) - 0.5) * self.h * 0.22
                    - (u1 * 13.0 + 2.2).cos().abs() * self.h * 0.06;
                if y >= ridge1 {
                    let rim_k = (1.0 - (y - ridge1) / 2.6).clamp(0.0, 1.0);
                    let m_near = lerp(self.ground, shadow, 0.55);
                    col = lerp(m_near, lerp(rim, [0.95, 0.97, 1.0], snow_cap), rim_k * (0.45 + snow_cap * 0.3));
                }
            }
            Mood::Dunes => {
                let u0 = x / self.w.max(1.0) + self.pan * 0.002;
                let d0 = self.horizon * 0.88 + (u0 * 5.2 + self.seed as f32 * 0.1).sin() * self.h * 0.085
                    + (u0 * 2.4).cos() * self.h * 0.045;
                if y >= d0 {
                    let depth = ((y - d0) / (self.h * 0.18).max(1.0)).clamp(0.0, 1.0);
                    let crest = (1.0 - (y - d0) / 3.0).clamp(0.0, 1.0);
                    col = lerp(lerp(low, shadow, ease(depth) * 0.8), lit, crest * 0.65);
                }
                let u1 = x / self.w.max(1.0) + self.pan * 0.006;
                let d1 = self.horizon * 1.04 + (u1 * 4.0 + 1.4).cos() * self.h * 0.09;
                if y >= d1 {
                    let depth = ((y - d1) / (self.h * 0.16).max(1.0)).clamp(0.0, 1.0);
                    let slope = (-(u1 * 4.0 + 1.4).sin()).clamp(-1.0, 1.0) * 0.5 + 0.5;
                    let base = lerp(shadow, lerp(self.ground, shadow, 0.4), ease(depth));
                    col = lerp(base, rim, (1.0 - depth) * slope * 0.65);
                }
            }
            Mood::Sea => {
                if y >= self.horizon {
                    let d = ((y - self.horizon) / (self.h - self.horizon).max(1.0)).clamp(0.0, 1.0);
                    let deep = lerp(self.sky[1], self.ground, 0.45);
                    let mut water = lerp(lerp(self.sky[1], low, 0.45), deep, ease(d));
                    let swell_k = self.weather.map_or(1.0, |wx| (0.7 + wx.wind_kmh / 24.0).clamp(0.6, 2.2));
                    let swell = (x * (0.14 - d * 0.05) + self.drift * 1.3 * swell_k + y * 0.7).sin()
                        + (x * 0.07 - self.drift * 0.8 * swell_k + y * 0.35).cos() * 0.6;
                    let crest = ((swell - 0.75) / 0.85).clamp(0.0, 1.0);
                    let glint_path = (-((x - self.sun.0) / (self.w * (0.12 + d * 0.18)).max(1.0)).powi(2)).exp();
                    let glint_k = self.weather.map_or(1.0, |wx| (1.0 - wx.cloud_cover * 0.65) * (1.0 - wx.fog * 0.65));
                    water = lerp(water, lit, crest * 0.35 + glint_path * (0.28 + crest * 0.45) * glint_k);
                    col = water;
                }
            }
            Mood::Dawn if self.weather.is_some() => {
                let u = x / self.w.max(1.0) + self.pan * 0.003;
                let hill = self.horizon * 0.92 + (pix::noise(u * 3.2, 2.1, self.seed + 19) - 0.5) * self.h * 0.14;
                if y >= hill {
                    let depth = ((y - hill) / (self.h * 0.16).max(1.0)).clamp(0.0, 1.0);
                    col = lerp(lerp(shadow, lit, 0.25), self.ground, ease(depth) * 0.75);
                }
            }
            Mood::Ember if self.weather.is_some() => {
                let u = x / self.w.max(1.0) + self.pan * 0.004;
                let mesa = self.horizon * 0.95 + ((pix::noise(u * 4.0, 1.3, self.seed + 29) - 0.5) * 4.0).round() * self.h * 0.025;
                if y >= mesa {
                    let edge = (1.0 - (y - mesa) / 2.4).clamp(0.0, 1.0);
                    col = lerp(lerp(self.ground, shadow, 0.5), lerp(rim, pix::rgb(0xFF9048), 0.3), edge * 0.42);
                }
            }
            Mood::Night | Mood::Aurora | Mood::Storm if self.weather.is_some() => {
                let u = x / self.w.max(1.0) + self.pan * 0.003;
                let base_y = match self.mood {
                    Mood::Aurora => self.horizon * 0.90,
                    Mood::Night => self.horizon * 0.94,
                    _ => self.horizon * 0.97,
                };
                let ridge = base_y + (pix::noise(u * 5.5, 4.1, self.seed + 61) - 0.5) * self.h * 0.12;
                if y >= ridge {
                    let edge = (1.0 - (y - ridge) / 2.2).clamp(0.0, 1.0);
                    col = lerp(lerp(self.ground, shadow, 0.45), lit, edge * 0.35);
                }
            }
            _ => {}
        }
        let v = y / self.h;
        let sink_start = if matches!(self.mood, Mood::Peaks | Mood::Dunes | Mood::Sea)
            || (self.weather.is_some() && !matches!(self.mood, Mood::Dusk))
        {
            0.56
        } else {
            0.48
        };
        lerp(col, self.ground, ease(((v - sink_start) / (1.0 - sink_start)).clamp(0.0, 1.0)).powf(0.85) * 0.94)
    }

    /// Texture: a fine ordered grain in full colour, a proper dither otherwise.
    fn finish(&self, c: Rgb, x: u16, py: u16) -> Rgb {
        let b = BAYER[((py & 3) * 4 + (x & 3)) as usize] as f32 / 16.0 - 0.5;
        let levels = if self.tc { 28.0 } else { 6.0 };
        c.map(|v| ((v * levels + b).round() / levels).clamp(0.0, 1.0))
    }
}

type Key = (Rect, u32, u32, u32, u32, Color, u8, i32, Option<WeatherKey>);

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
    paint_prose(buf, frame, pal, look, horizon, region, None, alpha);
}

pub fn paint_prose(buf: &mut Buffer, frame: Rect, pal: &Pal, look: Look, horizon: f32, region: Rect, prose: Option<Rect>, alpha: impl Fn(u16, u16) -> f32) {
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
    let wkey = look.weather.map(Weather::key);
    let key: Key = (frame, horizon.to_bits(), look.pan.to_bits(), look.drift.to_bits(), look.warm.to_bits(), pal.ground, look.variant, look.seed, wkey);
    let data = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(i) = c.iter().position(|(k, _)| *k == key) {
            return c[i].1.clone();
        }
        let scene = Scene::new(frame, pal, look, horizon);
        let rows = frame.height * 2;
        let stars = if let Some(wx) = look.weather {
            weather_palette(wx).3 && is_night(pal.ground)
        } else {
            PRESETS[look.variant as usize % PRESETS.len()].stars && is_night(pal.ground)
        };
        // The same sky a moment earlier (only drift, warmth or pan moved). A pixel
        // keeps its old colour unless it moved by more than a grain step: otherwise
        // the grain flickers across the whole sky on every drift step, and every flip
        // is an escape sequence to the terminal. Only what visibly moved is resent.
        let prev = c
            .iter()
            .rev()
            .find(|(k, _)| k.0 == key.0 && k.1 == key.1 && k.5 == key.5 && k.6 == key.6 && k.7 == key.7 && k.8 == key.8)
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
    let night_pal = is_night(pal.ground);
    let weather = look.weather;
    let stars = if let Some(w) = weather {
        weather_palette(w).3 && night_pal
    } else {
        pr.stars && night_pal
    };
    let pan_far = look.pan * 0.03 + look.drift * 0.08;
    let is_storm = weather.map_or(pr.mood == Mood::Storm && night_pal, |w| w.storm);
    let storm_flash = if is_storm {
        let wave = (look.twinkle * 0.7).sin() * (look.twinkle * 2.9 + 1.3).cos();
        if wave > 0.86 { ((wave - 0.86) / 0.14).powi(2) * 0.55 } else { 0.0 }
    } else {
        0.0
    };
    let hz_cell = ((frame.height as f32) * horizon) as u16 + frame.y;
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
            let mut top = lerp(ground, px[row * w + cx], a);
            let mut low = lerp(ground, px[(row + 1) * w + cx], a);
            if storm_flash > 0.0 {
                let patch = pix::hash((x / 6) as i32 + (look.twinkle * 0.3) as i32, (y / 3) as i32);
                if patch > 0.45 && y < hz_cell + 2 {
                    let f = storm_flash * ((patch - 0.45) / 0.55) * a;
                    top = lerp(top, pix::rgb(0xDCE6FF), f);
                    low = lerp(low, pix::rgb(0xDCE6FF), f);
                }
            }
            if cell.symbol() != " " || prose.is_some_and(|p| p.contains(ratatui::layout::Position::new(x, y))) {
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
            } else if weather.is_none() && pr.mood == Mood::Ember && night_pal && y + 1 >= hz_cell.saturating_sub(4) && y < frame.bottom().saturating_sub(2) {
                let drift_y = y as i32 + (look.twinkle * 2.2) as i32;
                let e = pix::hash(x as i32 * 3 + 5, drift_y * 5 + 11);
                if e > 0.986 {
                    let flicker = 0.45 + 0.55 * (look.twinkle * 4.0 + e * 40.0).sin().abs();
                    let bit = [0x01, 0x04, 0x10, 0x40][(e * 399.0) as usize % 4];
                    let bg = lerp(top, low, 0.5);
                    let fg = lerp(bg, pix::rgb(0xFFAE52), flicker * a * 0.9);
                    cell.set_char(char::from_u32(0x2800 + bit).unwrap_or(' ')).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                } else if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
            } else if (weather.is_some_and(|w| w.rain_intensity > 0.0) || (weather.is_none() && pr.mood == Mood::Storm && night_pal)) && y < frame.bottom().saturating_sub(2) {
                let (intensity, slant) = weather.map_or((0.65, 0.5), |w| (w.rain_intensity, w.wind_vx * 0.7));
                let fall = (y as i32 - (look.twinkle * (9.0 + 5.0 * intensity)) as i32).rem_euclid(19);
                let shift = ((y as f32) * slant).round() as i32;
                let col_r = (x as i32 - shift).rem_euclid(17);
                let r = pix::hash(col_r * 7 + (x as i32 - shift) / 17, fall + 19);
                let thresh = 0.993 - 0.025 * intensity;
                if r > thresh {
                    let bg = lerp(top, low, 0.5);
                    let fg = lerp(bg, pix::rgb(0xA4B8DC), (0.28 + 0.22 * intensity) * a);
                    let ch = if slant > 0.35 { '⢇' } else if slant < -0.35 { '⡎' } else if r > thresh + 0.008 { '⡇' } else { '⠇' };
                    cell.set_char(ch).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                } else if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
            } else if let Some(w) = weather.filter(|w| w.snow_intensity > 0.0) && y < frame.bottom().saturating_sub(2) {
                let speed = 2.6 + 1.4 * w.snow_intensity;
                let fall = (y as i32 - (look.twinkle * speed) as i32).rem_euclid(23);
                let drift = ((look.twinkle * 1.4 + y as f32 * 0.35).sin() * 1.2 + look.twinkle * w.wind_vx * 2.2).round() as i32;
                let sx = (x as i32 - drift).rem_euclid(19);
                let r = pix::hash(sx * 11 + (x as i32 - drift) / 19, fall + 43);
                let thresh = 0.992 - 0.022 * w.snow_intensity;
                if r > thresh {
                    let bit = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20][(r * 599.0) as usize % 6];
                    let bg = lerp(top, low, 0.5);
                    let fg = lerp(bg, pix::rgb(0xEAF2FF), (0.55 + 0.30 * w.snow_intensity) * a);
                    cell.set_char(char::from_u32(0x2800 + bit).unwrap_or(' ')).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                } else if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
            } else if pr.mood == Mood::Sea && weather.is_none_or(|w| w.cloud_cover < 0.75 && w.fog < 0.6 && w.rain_intensity <= 0.0 && w.snow_intensity <= 0.0) && y >= hz_cell && y < frame.bottom().saturating_sub(2) {
                let glint = pix::hash(x as i32 * 5 + (look.twinkle * 3.0) as i32, y as i32 * 13);
                if glint > 0.988 {
                    let sun_norm_x = weather.map_or(pr.sun_x, |w| if w.day_frac >= -0.15 { w.sun_x } else { w.moon_x });
                    let sun_col = (frame.x as f32 + frame.width as f32 * sun_norm_x - x as f32).abs();
                    if sun_col < frame.width as f32 * 0.16 {
                        let bg = lerp(top, low, 0.5);
                        let fg = lerp(bg, pix::rgb(0xD8FAFF), 0.72 * a);
                        cell.set_char(if glint > 0.994 { '⠉' } else { '⠒' }).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                        continue;
                    }
                }
                if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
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

    #[test]
    fn built_in_presets_include_new_landscapes_and_cycle() {
        let all: Vec<&str> = names().collect();
        for expected in ["dusk", "dawn", "ember", "storm", "night", "aurora", "peaks", "dunes", "sea"] {
            assert!(all.contains(&expected), "missing preset {expected}");
            let idx = by_name(expected).expect("preset lookup");
            assert_eq!(name(idx), expected);
            assert!(!desc(expected).is_empty());
        }
        assert_eq!(next_variant((all.len() - 1) as u8), 0);
        let pal = Pal::night();
        let area = Rect::new(0, 0, 60, 20);
        for preset in all {
            let mut buf = Buffer::empty(area);
            buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
            let variant = by_name(preset).unwrap();
            paint(&mut buf, area, &pal, Look { variant, drift: 1.5, twinkle: 2.3, ..Look::default() }, 0.55, area, |_, _| 1.0);
            assert_ne!(buf.cell((20, 4)).unwrap().bg, pal.ground, "preset {preset} upper sky did not paint");
        }
    }

    #[test]
    fn weather_skies_render_day_night_rain_and_snow() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 64, 24);
        let clear_day = Weather { cloud_cover: 0.0, day_frac: 0.85, sun_x: 0.4, temp_c: 18.0, ..Weather::default() };
        let clear_night = Weather { cloud_cover: 0.0, day_frac: -0.9, moon_x: 0.7, moon_elev: 0.8, ..Weather::default() };
        let rainy = Weather { cloud_cover: 0.9, rain_intensity: 0.8, wind_vx: 0.7, day_frac: 0.4, ..Weather::default() };
        let snowy = Weather { cloud_cover: 0.85, snow_intensity: 0.8, wind_vx: -0.4, temp_c: -3.0, day_frac: 0.3, ..Weather::default() };
        let render = |weather| {
            let mut buf = Buffer::empty(area);
            buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
            paint(&mut buf, area, &pal, Look { weather: Some(weather), drift: 1.2, twinkle: 3.1, ..Look::default() }, 0.55, area, |_, _| 1.0);
            buf
        };
        let d = render(clear_day);
        let n = render(clear_night);
        let r = render(rainy);
        let s = render(snowy);
        assert_ne!(d.cell((25, 4)).unwrap().bg, n.cell((25, 4)).unwrap().bg);
        assert_ne!(d.cell((25, 4)).unwrap().bg, r.cell((25, 4)).unwrap().bg);
        assert_ne!(r.cell((25, 4)).unwrap().bg, s.cell((25, 4)).unwrap().bg);
    }

    #[test]
    fn paint_prose_keeps_spaces_clean_inside_prose_rect() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 60, 24);
        let prose = Rect::new(10, 4, 40, 16);
        let mut buf = Buffer::empty(area);
        buf.set_style(area, ratatui::style::Style::new().bg(pal.ground).fg(pal.ink));
        paint_prose(&mut buf, area, &pal, Look::default(), 0.5, area, Some(prose), |_, _| 0.6);
        for y in prose.top()..prose.bottom() {
            for x in prose.left()..prose.right() {
                assert_eq!(buf.cell((x, y)).unwrap().symbol(), " ");
            }
        }
    }

    #[test]
    fn weather_keeps_each_chat_background_distinct() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 64, 24);
        let clear_day = Weather { cloud_cover: 0.2, day_frac: 0.7, sun_x: 0.45, temp_c: 15.0, ..Weather::default() };
        let snapshot = |room_id: u64| {
            let (variant, seed) = for_room(room_id);
            let mut buf = Buffer::empty(area);
            buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
            paint(&mut buf, area, &pal, Look { variant, seed, weather: Some(clear_day), drift: 1.0, twinkle: 2.0, ..Look::default() }, 0.55, area, |_, _| 1.0);
            (0..24).flat_map(|y| (0..64).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let c = buf.cell((x, y)).unwrap();
                    (c.symbol().to_string(), c.fg, c.bg)
                })
                .collect::<Vec<_>>()
        };
        let frames: Vec<_> = (0..PRESETS.len() as u64).map(snapshot).collect();
        for i in 0..frames.len() {
            for j in (i + 1)..frames.len() {
                assert_ne!(frames[i], frames[j], "rooms {i} and {j} rendered identical weather scenes");
            }
        }
    }
}
