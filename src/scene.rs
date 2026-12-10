//! The backdrop: a room-specific landscape under a sky lit by local weather.
//! Clouds drift in two layers; terrain pans with the transcript. The bottom
//! of the frame fades into the terminal background beneath the composer.
//!
//! Drawn in half-block pixels with continuous colour. True colour keeps that
//! colour; a coarse grain on a dark sky reads as black spots. A 256-colour
//! terminal still dithers so its few levels don't band. When nothing moves,
//! nothing is redrawn.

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
    wind: u8,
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
            wind: self.wind_kmh.round() as u8,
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
    /// Which backdrop and the seed that shapes it, both derived from the room id.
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
    Landscape(Terrain),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Terrain {
    Peaks,
    Dunes,
    Sea,
    Beach,
    Jungle,
    City,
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

const PRESETS: [Preset; 12] = [
    Preset { name: "dusk", desc: "violet twilight and peach cloud rims", sky: [0x2A2656, 0x6858A6, 0xE69A7C, 0x463A74, 0xFFCB8C, 0xF2837A], sun_x: 0.52, cover: 0.62, stars: false, mood: Mood::Dusk },
    Preset { name: "dawn", desc: "soft blue morning and rose mist", sky: [0x1C2A58, 0x5876B4, 0xF0B9A2, 0x4F5A8C, 0xFFE4C4, 0xF6A4B2], sun_x: 0.30, cover: 0.55, stars: false, mood: Mood::Dawn },
    Preset { name: "ember", desc: "warm copper and glowing kiln embers", sky: [0x24162A, 0x642A46, 0xEE7438, 0x441E34, 0xFFB45E, 0xFF6848], sun_x: 0.68, cover: 0.64, stars: false, mood: Mood::Ember },
    Preset { name: "storm", desc: "slate thunderheads, lightning and rain", sky: [0x141A28, 0x323E58, 0x8A90A8, 0x283044, 0xC6CEE2, 0x98A6C6], sun_x: 0.42, cover: 0.78, stars: false, mood: Mood::Storm },
    Preset { name: "night", desc: "deep indigo sky, crescent moon and stars", sky: [0x0A0E1E, 0x18224A, 0x3C3C6C, 0x1A2042, 0x8A96C8, 0x6C7AB2], sun_x: 0.74, cover: 0.46, stars: true, mood: Mood::Night },
    Preset { name: "aurora", desc: "polar night with swaying northern lights", sky: [0x07131E, 0x0E3A4A, 0x3CE6B0, 0x13263E, 0x56F2BE, 0x8A78FF], sun_x: 0.48, cover: 0.44, stars: true, mood: Mood::Aurora },
    Preset { name: "peaks", desc: "crisp alpine twilight over layered ridges", sky: [0x182442, 0x3A5886, 0xC9D8EE, 0x283B5E, 0xE6EEF8, 0x9EBEE8], sun_x: 0.36, cover: 0.52, stars: false, mood: Mood::Landscape(Terrain::Peaks) },
    Preset { name: "dunes", desc: "apricot desert sunset over rolling dunes", sky: [0x2C1820, 0x7A3C38, 0xF0A862, 0x4A2628, 0xFFD08C, 0xF48A5A], sun_x: 0.62, cover: 0.38, stars: false, mood: Mood::Landscape(Terrain::Dunes) },
    Preset { name: "sea", desc: "coastal cobalt sky and sunlit rolling surf", sky: [0x0B1F3A, 0x18527C, 0x6ECED8, 0x14385A, 0xA8EEEC, 0x74C8EA], sun_x: 0.28, cover: 0.48, stars: false, mood: Mood::Landscape(Terrain::Sea) },
    Preset { name: "beach", desc: "turquoise shallows and a curling tide line", sky: [0x224779, 0x4C91B2, 0xFFC998, 0x305879, 0xFFF3DC, 0xFFD2AD], sun_x: 0.28, cover: 0.34, stars: false, mood: Mood::Landscape(Terrain::Beach) },
    Preset { name: "jungle", desc: "layered emerald canopy and towering palms", sky: [0x214A67, 0x4B8792, 0xB9DD98, 0x284E55, 0xE5F3B7, 0xFFD89C], sun_x: 0.32, cover: 0.42, stars: false, mood: Mood::Landscape(Terrain::Jungle) },
    Preset { name: "city", desc: "stepped rooftops and windows that glow at night", sky: [0x282447, 0x594870, 0xED9D91, 0x3C365A, 0xFFCB9C, 0xFFC0AE], sun_x: 0.67, cover: 0.44, stars: false, mood: Mood::Landscape(Terrain::City) },
];

pub fn is_landscape(v: u8) -> bool {
    matches!(PRESETS[v as usize % PRESETS.len()].mood, Mood::Landscape(_))
}

/// Names of the built-in backdrops, in order.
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
    let stars = w.day_frac < -0.15 && !w.storm && w.fog < 0.65 && w.cloud_cover < 0.78;
    (sky, cover, sun_pos, stars)
}

/// Shuffle every group of rooms, without repeating a landscape across groups.
pub fn for_room(id: u64) -> (u8, i32) {
    const COUNT: usize = 6;
    let hash = |id: u64, salt| pix::hash(id as i32, (id >> 32) as i32 ^ salt);
    let shuffle = |group| {
        let mut order = [0; COUNT];
        for (slot, (i, _)) in order.iter_mut().zip(PRESETS.iter().enumerate().filter(|(_, p)| matches!(p.mood, Mood::Landscape(_)))) {
            *slot = i as u8;
        }
        for i in (1..COUNT).rev() {
            let j = ((hash(group, 0x734F + i as i32) * (i + 1) as f32) as usize).min(i);
            order.swap(i, j);
        }
        order
    };
    let slot = id.saturating_sub(1);
    let group = slot / COUNT as u64;
    let mut order = shuffle(group);
    if group > 0 && order[0] == shuffle(group - 1)[COUNT - 1] {
        order.swap(0, 1);
    }
    (order[(slot % COUNT as u64) as usize], (hash(id, 0x5EED) * 65535.0) as i32)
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
    stars: bool,
    pan: f32,
    drift: f32,
    seed: i32,
    weather: Option<Weather>,
    layers: [Layer; 2],
    /// True colour paints the computed colour. A coarse grain there turns a flat
    /// night into a checker of darker cells. The 256-colour palette still dithers.
    tc: bool,
}

impl Scene {
    pub fn new(frame: Rect, pal: &Pal, look: Look, horizon: f32) -> Scene {
        let (w, h) = (frame.width as f32, frame.height as f32 * 2.0);
        let night = is_night(pal.ground);
        let pr = &PRESETS[look.variant as usize % PRESETS.len()];
        let (mut sky, cover, sun_norm, stars) = if let Some(wx) = look.weather {
            weather_palette(wx)
        } else {
            (pr.sky.map(pix::rgb), pr.cover, (pr.sun_x, 0.98), pr.stars)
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
            mood: pr.mood,
            stars: stars && night,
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
    fn pixel(&self, x: f32, y: f32) -> (Rgb, bool) {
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
            } else if wx.day_frac < -0.05 && wx.fog < 0.75 && wx.cloud_cover < 0.9 && !wx.storm {
                let vis = ((-wx.day_frac - 0.05) / 0.45).clamp(0.0, 1.0) * (1.0 - wx.cloud_cover / 0.9) * (1.0 - wx.fog / 0.75);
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
            if matches!(self.mood, Mood::Landscape(Terrain::Sea | Terrain::Beach)) && y > self.horizon {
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
        let land = match self.mood {
            Mood::Landscape(terrain) => self.landscape(terrain, x, y),
            _ => None,
        };
        if let Some(land) = land {
            let fog = self.weather.map_or(0.0, |w| w.fog);
            col = lerp(land, self.sky_at(y), fog * 0.68);
        }
        let sink_start = if matches!(self.mood, Mood::Landscape(_)) { 0.57 } else { 0.48 };
        let sink = ease((y / self.h - sink_start) / (1.0 - sink_start)).powf(0.85);
        (lerp(col, self.ground, sink * 0.94), land.is_none())
    }

    fn terrain_color(&self, pigment: u32) -> Rgb {
        let tone = pix::rgb(pigment);
        let light = self.weather.map_or(0.65, |w| {
            ease((w.day_frac + 0.6) / 1.1) * (1.0 - w.cloud_cover * 0.38) * if w.storm { 0.65 } else { 1.0 }
        });
        lerp(lerp(self.ground, self.sky[3], 0.60), lerp(tone, self.sky[2], 0.16), 0.16 + 0.84 * light)
    }

    fn landscape(&self, terrain: Terrain, x: f32, y: f32) -> Option<Rgb> {
        let [_, _, low, shadow, lit, ..] = self.sky;
        let u = x / self.w;
        let v = (y - self.horizon) / self.h;
        match terrain {
            Terrain::Peaks => {
                let ridge = |u: f32, seed: i32| {
                    let teeth = 1.0 - (u * 2.0).sin().abs();
                    teeth * 0.12 + pix::fbm(u * 2.6, 2.3, seed) * 0.17
                };
                let far_x = u * 4.2 + self.pan * 0.012;
                let near_x = u * 3.4 + 1.8 + self.pan * 0.023;
                let far = v + ridge(far_x, self.seed) - 0.075;
                let near = v + ridge(near_x, self.seed + 31) * 0.85 - 0.14;
                let light = (near_x * 2.0).sin().signum() * (near_x * 2.0).cos();
                let rock = lerp(self.terrain_color(0x26354E), self.terrain_color(0x738497), 0.5 + light * 0.37);
                let fresh = self.weather.map_or(0.0, |w| w.snow_intensity * 0.10);
                if near >= 0.0 {
                    let snowline = -0.032 + fresh + (pix::fbm(near_x * 5.0, 1.1, self.seed + 8) - 0.5) * 0.032;
                    let cap = ease((snowline - v) * 43.0);
                    let snow = lerp(self.terrain_color(0x96AFCB), self.terrain_color(0xEEF6FA), 0.5 + light * 0.33);
                    Some(lerp(rock, snow, cap))
                } else if far >= 0.0 {
                    Some(lerp(self.terrain_color(0x536E92), self.terrain_color(0xC2DAED), ease((-v - 0.05) * 8.0)))
                } else {
                    None
                }
            }
            Terrain::Dunes => {
                let u0 = u + self.pan * 0.002;
                let d0 = -0.06 + (u0 * 5.2 + self.seed as f32 * 0.1).sin() * 0.085 + (u0 * 2.4).cos() * 0.045;
                let u1 = u + self.pan * 0.006;
                let d1 = 0.02 + (u1 * 4.0 + 1.4).cos() * 0.09;
                if v >= d1 {
                    let depth = ease((v - d1) / 0.16);
                    let slope = (-(u1 * 4.0 + 1.4).sin()) * 0.5 + 0.5;
                    let base = lerp(self.terrain_color(0xA96542), self.terrain_color(0x563845), depth);
                    Some(lerp(base, self.terrain_color(0xE5B77B), (1.0 - depth) * slope * 0.75))
                } else if v >= d0 {
                    Some(lerp(self.terrain_color(0xE9B77D), self.terrain_color(0x9C675D), ease((v - d0) / 0.18)))
                } else {
                    None
                }
            }
            Terrain::Sea | Terrain::Beach if v >= 0.0 => {
                let depth = ease(v * 2.0);
                let wind = self.weather.map_or(1.0, |w| (0.7 + w.wind_kmh / 24.0).clamp(0.6, 2.2));
                let swell = (x * (0.14 - depth * 0.05) + self.drift * 1.3 * wind + y * 0.7).sin()
                    + (x * 0.07 - self.drift * 0.8 * wind + y * 0.35).cos() * 0.6;
                let crest = ease((swell - 0.75) / 0.85);
                let glint = (-((x - self.sun.0) / (self.w * (0.12 + depth * 0.18)).max(1.0)).powi(2)).exp();
                let clear = self.weather.map_or(1.0, |w| (1.0 - w.cloud_cover * 0.85) * (1.0 - w.fog * 0.75));
                let water = lerp(lerp(self.terrain_color(0x246D94), low, 0.33), self.terrain_color(0x183D62), depth);
                let water = lerp(water, lit, crest * 0.26 + glint * (0.15 + crest * 0.33) * clear);
                if terrain == Terrain::Sea {
                    return Some(water);
                }
                let shore_x = if self.seed & 1 == 0 { u } else { 1.0 - u };
                let tide = 0.125 + shore_x * 0.23 + (shore_x * 7.0 + self.pan * 0.05).sin() * 0.053
                    + (self.drift * 1.2).sin() * 0.009;
                let d = v - tide;
                let foam = ease(1.0 - d.abs() * 48.0) * (0.68 + 0.32 * crest);
                let surf = if d > 0.0 {
                    lerp(self.terrain_color(0x997960), self.terrain_color(0xE5B680), ease(d * 15.0))
                } else {
                    lerp(water, self.terrain_color(0x47BAAD), ease(1.0 + d * 9.0) * 0.86)
                };
                Some(lerp(surf, lerp(lit, self.terrain_color(0xE2F9ED), 0.75), foam))
            }
            Terrain::Jungle => {
                let canopy = |u: f32, seed: i32| pix::noise(u, 2.0, seed) * 0.65 + pix::noise(u * 3.9, 3.0, seed + 1) * 0.35;
                let far = v + canopy(u * 7.0 + self.pan * 0.014, self.seed) * 0.24 - 0.16;
                let near = v + canopy(u * 11.0 + self.pan * 0.027, self.seed + 23) * 0.18 - 0.22;
                let x = u * 5.0 + self.pan * 0.028;
                let palm = x.floor() as i32;
                let dx = x.rem_euclid(1.0) - 0.5;
                let top = -0.14 + pix::hash(palm, self.seed) * 0.19;
                let h = v - top;
                // A curved trunk and five drooping fronds break the soft canopy silhouette.
                let trunk = h > 0.0 && (dx - 0.34 * h).abs() < 0.022;
                let f = (dx.abs() * 4.0).min(1.0);
                let frond = dx.abs() < 0.25 && ([-0.035, 0.0, 0.035].into_iter()
                    .any(|s| (h - (f * f * 0.09 + f * s * 2.0 - f * 0.05)).abs() < 0.012)
                    || (dx.abs() < 0.065 && (-0.075..0.018).contains(&h)));
                if (trunk || frond) && near < 0.045 {
                    Some(self.terrain_color(if trunk { 0x253D32 } else { 0x245943 }))
                } else if near >= 0.0 {
                    Some(lerp(self.terrain_color(0x448259), self.terrain_color(0x15392B), ease(near * 11.0)))
                } else if far >= 0.0 {
                    Some(lerp(self.terrain_color(0x76A87D), self.terrain_color(0x366E59), ease(far * 8.0)))
                } else {
                    None
                }
            }
            Terrain::City => {
                let building = |scale: f32, pan: f32, seed: i32, front: bool| {
                    let lot_w = (self.w / scale).max(3.0);
                    let shift = (self.pan * pan * lot_w).round();
                    let wx = x + shift;
                    let id = (wx / lot_w).floor() as i32;
                    let t = pix::hash(id, seed);
                    let roof = if front { 0.04 - t * 0.29 } else { 0.035 - t * 0.17 };
                    let roof_py = ((self.horizon + roof * self.h) / 2.0).round() * 2.0;
                    let left_lot = (id as f32 * lot_w - 0.5).ceil() as i32;
                    let right_lot = ((id + 1) as f32 * lot_w - 0.5).ceil() as i32;
                    let lot_cols = (right_lot - left_lot).max(3);
                    let max_half = ((lot_cols - 1) / 2).max(1);
                    let half_cols = (((0.38 + t * 0.08) * lot_cols as f32).round() as i32).clamp(1, max_half);
                    let center_col = left_lot + lot_cols / 2;
                    let col_dx = wx.floor() as i32 - center_col;
                    let step_half = (half_cols * 2 / 3).max(1);
                    let step_py = roof_py - ((0.028 * self.h) / 2.0).round().max(1.0) * 2.0;
                    let ant_py = roof_py - (0.082 * self.h).round();
                    let in_main = y >= roof_py && col_dx.abs() <= half_cols;
                    let in_step = t > 0.65 && col_dx.abs() <= step_half && y >= step_py;
                    let in_ant = t > 0.83 && col_dx == 0 && y >= ant_py;
                    if !(in_main || in_step || in_ant) {
                        return None;
                    }
                    let shade = t * 0.55 + if col_dx <= half_cols / 3 { 0.22 } else { 0.0 };
                    let face = if front {
                        let base = lerp(self.terrain_color(0x28364C), self.terrain_color(0x485872), shade);
                        if self.ground[0] < 0.3 {
                            let dim = self.weather.map_or(0.18, |w| (1.0 - ease((w.day_frac + 0.5) / 1.0)) * 0.30);
                            lerp(base, self.ground, dim)
                        } else {
                            base
                        }
                    } else {
                        lerp(lerp(self.terrain_color(0x364760), self.terrain_color(0x556680), shade), self.sky[2], 0.18)
                    };
                    let night = self.weather.map_or(0.52, |w| ease((0.12 - w.day_frac) / 0.7));
                    let cell_dy = ((y - roof_py) / 2.0).floor() as i32;
                    let win_col = col_dx.abs() < half_cols && (half_cols - col_dx.abs()) % 2 == 1;
                    let win_row = cell_dy >= 1 && cell_dy % 2 == 1;
                    let w_idx = col_dx + half_cols;
                    let r_idx = (cell_dy - 1) / 2;
                    let occupied = pix::hash(id.wrapping_mul(89) + w_idx, seed + r_idx);
                    Some(if win_col && win_row && occupied > 0.44 {
                        lerp(face, pix::rgb(if occupied > 0.76 { 0xFFD089 } else { 0xB6CBDE }), night * if front { 0.76 } else { 0.44 })
                    } else {
                        face
                    })
                };
                building(13.0, 0.047, self.seed, true)
                    .or_else(|| building(20.0, 0.021, self.seed + 63, false))
                    .or_else(|| (v > 0.14).then(|| lerp(shadow, self.ground, 0.32)))
            }
            _ => None,
        }
    }

    /// 256-colour frames dither so a few levels don't band. True colour keeps the
    /// computed colour: the same grain on a dark flat sky is a checker of black spots.
    fn finish(&self, c: Rgb, x: u16, py: u16) -> Rgb {
        if self.tc {
            return c;
        }
        let b = BAYER[((py & 3) * 4 + (x & 3)) as usize] as f32 / 16.0 - 0.5;
        c.map(|v| ((v * 6.0 + b).round() / 6.0).clamp(0.0, 1.0))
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
fn quantize(mut look: Look) -> Look {
    look.drift = (look.drift / DRIFT_STEP).floor() * DRIFT_STEP;
    look.warm = (look.warm * 24.0).round() / 24.0;
    look.pan = look.pan.round();
    look
}

/// The sky's pixel buffer. The last two frames stay cached, so a dissolve can
/// sample the sky being left and the sky being entered without drawing twice.
fn field(frame: Rect, pal: &Pal, look: Look, horizon: f32) -> std::rc::Rc<(Vec<Rgb>, Vec<bool>)> {
    let look = quantize(look);
    let wkey = look.weather.map(Weather::key);
    let key: Key = (frame, horizon.to_bits(), look.pan.to_bits(), look.drift.to_bits(), look.warm.to_bits(), pal.ground, look.variant, look.seed, wkey);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some(i) = c.iter().position(|(k, _)| *k == key) {
            return c[i].1.clone();
        }
        let scene = Scene::new(frame, pal, look, horizon);
        let rows = frame.height * 2;
        // The same sky a moment earlier (only drift, warmth or pan moved). A pixel
        // keeps its old colour unless the change would show: otherwise one drift
        // step repaints every cell, and every cell is an escape sequence.
        let prev = c
            .iter()
            .rev()
            .find(|(k, _)| k.0 == key.0 && k.1 == key.1 && k.5 == key.5 && k.6 == key.6 && k.7 == key.7 && k.8 == key.8)
            .map(|(_, d)| d.clone());
        let step = if scene.tc { 0.5 / 255.0 } else { 0.0 };
        let mut v = Vec::with_capacity(frame.width as usize * rows as usize);
        let mut clear = Vec::with_capacity(v.capacity());
        for py in 0..rows {
            for cx in 0..frame.width {
                let (x, y) = (cx as f32 + 0.5, py as f32 + 0.5);
                let (pixel, sky) = scene.pixel(x, y);
                let mut p = scene.finish(pixel, frame.x + cx, py);
                if let Some(old) = prev.as_ref().and_then(|d| d.0.get(v.len())) {
                    if (0..3).all(|i| (p[i] - old[i]).abs() <= step) {
                        p = *old;
                    }
                }
                v.push(p);
                // Only skies that show stars need to know where it's clear.
                clear.push(scene.stars && sky && y < scene.horizon * 0.8 && scene.layers.iter().all(|l| scene.density(l, x, y) < 0.02));
            }
        }
        let v = std::rc::Rc::new((v, clear));
        c.retain(|(k, _)| k.0 != key.0 || k.1 != key.1);
        if c.len() >= 2 {
            c.remove(0);
        }
        c.push((key, v.clone()));
        v
    })
}

pub fn paint(buf: &mut Buffer, frame: Rect, pal: &Pal, look: Look, horizon: f32, region: Rect, alpha: impl Fn(u16, u16) -> f32) {
    paint_prose(buf, frame, pal, look, horizon, region, None, None, alpha);
}

/// `blend` is `(sky being left, 0..1 toward look)`. The two cached fields are
/// mixed per pixel, so a preset change keeps a sky under the transcript instead
/// of dipping the frame to empty ground.
pub fn paint_prose(
    buf: &mut Buffer,
    frame: Rect,
    pal: &Pal,
    look: Look,
    horizon: f32,
    region: Rect,
    prose: Option<Rect>,
    blend: Option<(Look, f32)>,
    alpha: impl Fn(u16, u16) -> f32,
) {
    // The clouds drift about a pixel a second while an agent works, and warmth eases
    // over half a second: rendering them at frame rate (up to 120 times a second,
    // ~10 noise lookups a pixel) bought nothing visible. Step each to the smallest
    // change that shows, so a working screen re-renders the sky ~4 times a second.
    let look = quantize(look);
    let mix = blend.map(|(_, m)| m.clamp(0.0, 1.0)).unwrap_or(1.0);
    let veil = if blend.is_some() { mix } else { 1.0 };
    let data = field(frame, pal, look, horizon);
    let under = blend.map(|(from, _)| field(frame, pal, from, horizon));
    let (px, clear) = (&data.0, &data.1);
    let ground = pix::of(pal.ground);
    let pr = &PRESETS[look.variant as usize % PRESETS.len()];
    let night_pal = is_night(pal.ground);
    let weather = look.weather;
    let pan_far = look.pan * 0.03 + look.drift * 0.08;
    let is_storm = weather.map_or(pr.mood == Mood::Storm && night_pal, |w| w.storm);
    let storm_flash = if is_storm {
        let wave = (look.twinkle * 0.7).sin() * (look.twinkle * 2.9 + 1.3).cos();
        if wave > 0.86 { ((wave - 0.86) / 0.14).powi(2) * 0.55 } else { 0.0 }
    } else {
        0.0
    };
    let hz_cell = ((frame.height as f32) * horizon) as u16 + frame.y;
    let bolt_x = frame.width as f32 * if (look.twinkle * 0.24) as i32 % 2 == 0 { 0.18 } else { 0.82 };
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
            let i = row * w + cx;
            let (src_top, src_low) = if let Some(under) = under.as_ref() {
                (lerp(under.0[i], px[i], mix), lerp(under.0[i + w], px[i + w], mix))
            } else {
                (px[i], px[i + w])
            };
            let mut top = lerp(ground, src_top, a);
            let mut low = lerp(ground, src_low, a);
            if veil > 0.01 && storm_flash > 0.0 {
                let patch = pix::hash((x / 6) as i32 + (look.twinkle * 0.3) as i32, (y / 3) as i32);
                if patch > 0.45 && y < hz_cell + 2 {
                    let f = storm_flash * ((patch - 0.45) / 0.55) * a * veil;
                    top = lerp(top, pix::rgb(0xDCE6FF), f);
                    low = lerp(low, pix::rgb(0xDCE6FF), f);
                }
            }
            if cell.symbol() != " " || prose.is_some_and(|p| p.contains(ratatui::layout::Position::new(x, y))) {
                cell.set_bg(pix::to_color(lerp(top, low, 0.5)));
                continue;
            }
            if storm_flash > 0.0 && y < hz_cell && hz_cell > frame.y {
                let v = (y - frame.y) as f32 / (hz_cell - frame.y) as f32;
                let zig = [0.0, -0.08, -0.015, -0.105, -0.055, -0.14];
                let segment = v * (zig.len() - 1) as f32;
                let i = segment.floor() as usize;
                let edge = zig[i] + (zig[i + 1] - zig[i]) * segment.fract();
                let distance = (cx as f32 - bolt_x - edge * frame.width as f32).abs();
                let flash = storm_flash * ease((1.7 - distance) / 1.7) * ease((1.0 - v) * 5.0) * a;
                top = lerp(top, pix::rgb(0xDEE8FF), flash);
                low = lerp(low, pix::rgb(0xB6C6FB), flash * 0.8);
            }
            // Stars in clear night sky, in braille: a dot each, twinkling slowly.
            let wx = ((x as f32 + pan_far) * 2.0).floor() as i32;
            let n = pix::hash(wx / 2, y as i32 * 7 + 3);
            if veil > 0.01 && clear[row * w + cx] && clear[(row + 1) * w + cx] && n > 0.965 {
                let bit = [0x01, 0x02, 0x04, 0x40, 0x08, 0x10, 0x20, 0x80][(pix::hash(wx / 2, y as i32) * 7.99) as usize];
                let tw = 0.6 + 0.4 * (look.twinkle * (0.5 + pix::hash(wx, 5) * 1.5) + pix::hash(wx, 9) * std::f32::consts::TAU).sin();
                let b = (0.35 + 0.65 * ((n - 0.965) / 0.035).powi(2)) * tw * a * veil;
                let bg = lerp(top, low, 0.5);
                cell.set_char(char::from_u32(0x2800 + bit).unwrap_or(' ')).set_fg(pix::to_color(lerp(bg, pix::rgb(0xDDE4FF), b))).set_bg(pix::to_color(bg));
            } else if veil > 0.01 && weather.is_none() && pr.mood == Mood::Ember && night_pal && y + 1 >= hz_cell.saturating_sub(4) && y < frame.bottom().saturating_sub(2) {
                let drift_y = y as i32 + (look.twinkle * 2.2) as i32;
                let e = pix::hash(x as i32 * 3 + 5, drift_y * 5 + 11);
                if e > 0.986 {
                    let flicker = 0.45 + 0.55 * (look.twinkle * 4.0 + e * 40.0).sin().abs();
                    let bit = [0x01, 0x04, 0x10, 0x40][(e * 399.0) as usize % 4];
                    let bg = lerp(top, low, 0.5);
                    let fg = lerp(bg, pix::rgb(0xFFAE52), flicker * a * veil * 0.9);
                    cell.set_char(char::from_u32(0x2800 + bit).unwrap_or(' ')).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                } else if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
            } else if veil > 0.01 && (weather.is_some_and(|w| w.rain_intensity > 0.0) || (weather.is_none() && pr.mood == Mood::Storm && night_pal)) && y < frame.bottom().saturating_sub(2) {
                let (intensity, slant) = weather.map_or((0.65, 0.5), |w| (w.rain_intensity, w.wind_vx * 0.7));
                let fall = (y as i32 - (look.twinkle * (9.0 + 5.0 * intensity)) as i32).rem_euclid(19);
                let shift = ((y as f32) * slant).round() as i32;
                let col_r = (x as i32 - shift).rem_euclid(17);
                let r = pix::hash(col_r * 7 + (x as i32 - shift) / 17, fall + 19);
                let thresh = 0.993 - 0.025 * intensity;
                if r > thresh {
                    let bg = lerp(top, low, 0.5);
                    let fg = lerp(bg, pix::rgb(0xA4B8DC), (0.28 + 0.22 * intensity) * a * veil);
                    let ch = if slant > 0.35 { '⢇' } else if slant < -0.35 { '⡎' } else if r > thresh + 0.008 { '⡇' } else { '⠇' };
                    cell.set_char(ch).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                } else if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
            } else if veil > 0.01 && let Some(w) = weather.filter(|w| w.snow_intensity > 0.0) && y < frame.bottom().saturating_sub(2) {
                let speed = 2.6 + 1.4 * w.snow_intensity;
                let fall = (y as i32 - (look.twinkle * speed) as i32).rem_euclid(23);
                let drift = ((look.twinkle * 1.4 + y as f32 * 0.35).sin() * 1.2 + look.twinkle * w.wind_vx * 2.2).round() as i32;
                let sx = (x as i32 - drift).rem_euclid(19);
                let r = pix::hash(sx * 11 + (x as i32 - drift) / 19, fall + 43);
                let thresh = 0.992 - 0.022 * w.snow_intensity;
                if r > thresh {
                    let bit = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20][(r * 599.0) as usize % 6];
                    let bg = lerp(top, low, 0.5);
                    let fg = lerp(bg, pix::rgb(0xEAF2FF), (0.55 + 0.30 * w.snow_intensity) * a * veil);
                    cell.set_char(char::from_u32(0x2800 + bit).unwrap_or(' ')).set_fg(pix::to_color(fg)).set_bg(pix::to_color(bg));
                } else if pix::to_color(top) == pix::to_color(low) {
                    cell.set_bg(pix::to_color(top));
                } else {
                    cell.set_char('▀').set_fg(pix::to_color(top)).set_bg(pix::to_color(low));
                }
            } else if veil > 0.01 && pr.mood == Mood::Landscape(Terrain::Sea) && weather.is_none_or(|w| w.cloud_cover < 0.75 && w.fog < 0.6 && w.rain_intensity <= 0.0 && w.snow_intensity <= 0.0) && y >= hz_cell && y < frame.bottom().saturating_sub(2) {
                let glint = pix::hash(x as i32 * 5 + (look.twinkle * 3.0) as i32, y as i32 * 13);
                if glint > 0.988 {
                    let sun_norm_x = weather.map_or(pr.sun_x, |w| if w.day_frac >= -0.15 { w.sun_x } else { w.moon_x });
                    let sun_col = (frame.x as f32 + frame.width as f32 * sun_norm_x - x as f32).abs();
                    if sun_col < frame.width as f32 * 0.16 {
                        let bg = lerp(top, low, 0.5);
                        let fg = lerp(bg, pix::rgb(0xD8FAFF), 0.72 * a * veil);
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
        for expected in ["dusk", "dawn", "ember", "storm", "night", "aurora", "peaks", "dunes", "sea", "beach", "jungle", "city"] {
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
        assert!(weather_palette(clear_night).3);
        assert!(!weather_palette(Weather { cloud_cover: 1.0, ..clear_night }).3);
        let d = render(clear_day);
        let n = render(clear_night);
        let r = render(rainy);
        let s = render(snowy);
        assert_ne!(d.cell((25, 4)).unwrap().bg, n.cell((25, 4)).unwrap().bg);
        assert_ne!(d.cell((25, 4)).unwrap().bg, r.cell((25, 4)).unwrap().bg);
        assert_ne!(r.cell((25, 4)).unwrap().bg, s.cell((25, 4)).unwrap().bg);
    }

    #[test]
    fn landscape_silhouettes_survive_weather_changes() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 64, 24);
        let clear = Weather { day_frac: 0.8, ..Weather::default() };
        let storm = Weather { day_frac: -0.9, cloud_cover: 1.0, snow_intensity: 0.6, storm: true, ..Weather::default() };
        let mut masks = Vec::new();
        for name in ["peaks", "beach", "jungle", "city", "dunes", "sea"] {
            let day = Scene::new(area, &pal, Look { variant: by_name(name).unwrap(), weather: Some(clear), ..Look::default() }, 0.5);
            let night = Scene::new(area, &pal, Look { variant: by_name(name).unwrap(), weather: Some(storm), ..Look::default() }, 0.5);
            assert_eq!(day.sky, weather_palette(clear).0);
            assert_eq!(night.sky, weather_palette(storm).0);
            let Mood::Landscape(terrain) = day.mood else { panic!("{name} has no terrain") };
            let mask = |scene: &Scene| {
                (0..48).flat_map(|y| (0..64).map(move |x| scene.landscape(terrain, x as f32 + 0.5, y as f32 + 0.5).is_some())).collect::<Vec<_>>()
            };
            let silhouette = mask(&day);
            assert!(silhouette.iter().any(|&land| land));
            assert_eq!(silhouette, mask(&night), "{name} changed shape in a storm");
            // Both coastal scenes share a flat horizon; their foreground colours differ.
            if name != "beach" {
                assert!(!masks.contains(&silhouette), "{name} has a duplicate silhouette");
                masks.push(silhouette);
            }
        }
    }

    #[test]
    fn paint_prose_keeps_spaces_clean_inside_prose_rect() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 60, 24);
        let prose = Rect::new(10, 4, 40, 16);
        let mut buf = Buffer::empty(area);
        buf.set_style(area, ratatui::style::Style::new().bg(pal.ground).fg(pal.ink));
        let weather = Weather { storm: true, rain_intensity: 1.0, ..Weather::default() };
        let look = Look { variant: by_name("city").unwrap(), weather: Some(weather), twinkle: 10.2, ..Look::default() };
        paint_prose(&mut buf, area, &pal, look, 0.5, area, Some(prose), None, |_, _| 0.6);
        assert!((0..area.height).any(|y| (0..prose.x).any(|x| matches!(buf[(x, y)].symbol(), "⡇" | "⠇"))));
        for y in prose.top()..prose.bottom() {
            for x in prose.left()..prose.right() {
                assert_eq!(buf.cell((x, y)).unwrap().symbol(), " ");
            }
        }
    }

    #[test]
    fn a_crossfade_matches_each_sky_at_its_ends() {
        let pal = Pal::night();
        let area = Rect::new(0, 0, 36, 14);
        let dusk = Look { variant: by_name("dusk").unwrap(), ..Look::default() };
        let dawn = Look { variant: by_name("dawn").unwrap(), ..Look::default() };
        let paint_at = |look: Look, blend: Option<(Look, f32)>| {
            let mut buf = Buffer::empty(area);
            buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
            paint_prose(&mut buf, area, &pal, look, 0.55, area, None, blend, |_, _| 1.0);
            buf[(8, 3)].bg
        };
        assert_eq!(paint_at(dawn, Some((dusk, 0.0))), paint_at(dusk, None));
        assert_eq!(paint_at(dawn, Some((dusk, 1.0))), paint_at(dawn, None));
        assert_ne!(paint_at(dusk, None), paint_at(dawn, None));
    }

    #[test]
    fn shuffled_room_landscapes_are_stable_and_do_not_repeat_at_boundaries() {
        let landscapes: std::collections::HashSet<_> = ["peaks", "beach", "jungle", "city", "dunes", "sea"].into_iter().collect();
        let assigned: Vec<_> = (1..=60).map(for_room).collect();
        assert!(assigned.windows(2).all(|w| w[0].0 != w[1].0));
        for group in assigned.chunks_exact(landscapes.len()) {
            assert_eq!(group.iter().map(|&(variant, _)| name(variant)).collect::<std::collections::HashSet<_>>(), landscapes);
        }
        assert!(assigned[0..6].iter().zip(&assigned[6..12]).any(|(a, b)| a.0 != b.0));
        assert_eq!(assigned, (1..=60).map(for_room).collect::<Vec<_>>());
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
        let frames: Vec<_> = (1..=6).map(snapshot).collect();
        for i in 0..frames.len() {
            for j in (i + 1)..frames.len() {
                assert_ne!(frames[i], frames[j], "rooms {i} and {j} rendered identical weather scenes");
            }
        }
    }

    #[test]
    fn city_windows_stay_distinct_in_prose_and_margins() {
        let pal = Pal::night();
        let weather = Weather { day_frac: -0.8, cloud_cover: 0.3, ..Weather::default() };
        let lum = |c: Color| match c {
            Color::Rgb(r, g, b) => r as u16 + g as u16 + b as u16,
            _ => 0,
        };
        let mut lit_count = 0usize;
        for width in [60u16, 100, 150] {
            let area = Rect::new(0, 0, width, 48);
            let prose = Rect::new(width / 5, 1, width * 3 / 5, 46);
            for pan in [0.0, 1.0, 2.0, 7.0] {
                let look = Look { variant: by_name("city").unwrap(), weather: Some(weather), seed: 123, pan, ..Look::default() };
                let scene = Scene::new(area, &pal, look, 0.5);
                let mut buf = Buffer::empty(area);
                buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
                paint_prose(&mut buf, area, &pal, look, 0.5, area, Some(prose), None, |x, _| {
                    if prose.contains(ratatui::layout::Position::new(x, 2)) { 0.34 } else { 1.0 }
                });
                let is_lit = |x: u16, y: u16| {
                    let in_bldg = scene.landscape(Terrain::City, x as f32 + 0.5, y as f32 * 2.0 + 0.5).is_some();
                    if !in_bldg {
                        return false;
                    }
                    let c = buf.cell((x, y)).unwrap();
                    let col = if c.symbol() == "▀" { c.fg } else { c.bg };
                    let thresh = if prose.contains(ratatui::layout::Position::new(x, y)) { 92 } else { 180 };
                    lum(col) > thresh
                };
                for y in (area.height / 2)..area.height - 2 {
                    for x in 1..area.width - 1 {
                        if is_lit(x, y) {
                            lit_count += 1;
                            assert!(!is_lit(x, y + 1), "vertical window smear at ({x}, {y}) w={width} pan={pan}");
                            assert!(!is_lit(x + 1, y), "horizontal window merge at ({x}, {y}) w={width} pan={pan}");
                        }
                    }
                }
            }
        }
        assert!(lit_count > 50, "expected lit city windows, saw {lit_count}");
    }
}
