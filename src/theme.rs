//! Graphite everywhere, and one colour: heat. A room warms from ash to flame
//! while its agent works, goes white-hot when it needs you, and cools to a dull
//! ember when it is done. Provider tints are kept low so heat always reads first.

use ratatui::style::Color;

use crate::provider::Kind;

#[derive(Clone, Debug)]
pub struct Pal {
    pub ground: Color,
    pub ink: Color,
    pub dim: Color,
    pub haze: Color,
    /// An unlit window / room floor.
    pub wall: Color,
    pub code_bg: Color,
    pub code_fg: Color,
    /// Needs you: the brightest light on the block.
    pub signal: Color,
    /// Working: steady tungsten.
    pub beacon: Color,
    /// Done, unread: a low glow.
    pub glow: Color,
    /// Failed: an ember.
    pub ember: Color,
    pub ok: Color,
    /// Text that sits on a lit window.
    pub on_light: Color,
    /// Painted shutters, one colour per agent family.
    pub hues: [Color; 5],
    pub syn: Syn,
}

/// Syntax colours for code blocks and diffs.
#[derive(Clone, Debug)]
pub struct Syn {
    pub kw: Color,
    pub string: Color,
    pub num: Color,
    pub comment: Color,
    pub func: Color,
    pub typ: Color,
    pub punct: Color,
}

pub const fn rgb(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

impl Pal {
    pub fn night() -> Pal {
        Pal {
            ground: rgb(0x0F1011),
            ink: rgb(0xE9E7E3),
            dim: rgb(0x8F9196),
            haze: rgb(0x3B3D41),
            wall: rgb(0x1B1C1E),
            code_bg: rgb(0x151618),
            code_fg: rgb(0xE6BC8E),
            signal: rgb(0xFFDDA6),
            beacon: rgb(0xFF7A2E),
            glow: rgb(0x9A6A4C),
            ember: rgb(0xC2412D),
            ok: rgb(0x8FAA88),
            on_light: rgb(0x1A0F08),
            hues: [rgb(0xCB9370), rgb(0x84A9B5), rgb(0xA198C6), rgb(0x8FAA88), rgb(0xBBA878)],
            syn: Syn {
                kw: rgb(0xD98E5F),
                string: rgb(0xB3BE86),
                num: rgb(0xD2B068),
                comment: rgb(0x5E6064),
                func: rgb(0x9DBBC4),
                typ: rgb(0xB9AEDB),
                punct: rgb(0x8A8C90),
            },
        }
    }

    pub fn day() -> Pal {
        Pal {
            ground: rgb(0xF5F4F1),
            ink: rgb(0x1C1D1F),
            dim: rgb(0x66686D),
            haze: rgb(0xCBCAC6),
            wall: rgb(0xE8E7E3),
            code_bg: rgb(0xECEBE7),
            code_fg: rgb(0x8A4B12),
            signal: rgb(0xB0300C),
            beacon: rgb(0xE0702A),
            glow: rgb(0xB89B85),
            ember: rgb(0x8E2418),
            ok: rgb(0x4B7743),
            on_light: rgb(0xFFF8F0),
            hues: [rgb(0x9C5A34), rgb(0x3D6E7D), rgb(0x5F5591), rgb(0x4B7743), rgb(0x7D6A2E)],
            syn: Syn {
                kw: rgb(0xA8461A),
                string: rgb(0x55701E),
                num: rgb(0x8C6A10),
                comment: rgb(0x9A9A96),
                func: rgb(0x1F6A7C),
                typ: rgb(0x6A4FC0),
                punct: rgb(0x6F7176),
            },
        }
    }

    pub fn hue(&self, k: &Kind) -> Color {
        self.hues[match k {
            Kind::Claude => 0,
            Kind::Codex => 1,
            Kind::Agy => 2,
            Kind::OpenCode => 3,
            Kind::Acp { .. } => 4,
        }]
    }
}

/// Blend `a` toward `b` by `t` (0 = a, 1 = b).
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
            Color::Rgb(l(r1, r2), l(g1, g2), l(b1, b2))
        }
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

/// Does the terminal take 24-bit colour? Apple Terminal and plain xterm do not,
/// and near-black shades would collapse into one there.
pub fn truecolor() -> bool {
    static TC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TC.get_or_init(|| {
        if let Ok(v) = std::env::var("KILN_COLOR") {
            return v != "256";
        }
        let ct = std::env::var("COLORTERM").unwrap_or_default();
        if ct == "truecolor" || ct == "24bit" {
            return true;
        }
        let tp = std::env::var("TERM_PROGRAM").unwrap_or_default();
        matches!(tp.as_str(), "iTerm.app" | "WezTerm" | "ghostty" | "vscode" | "zed" | "WarpTerminal")
            || std::env::var("TERM").unwrap_or_default().contains("kitty")
            || std::env::var("TERM").unwrap_or_default().contains("ghostty")
    })
}

/// Nearest xterm-256 index for an RGB colour (cube or grey ramp).
pub fn to_256(r: u8, g: u8, b: u8) -> u8 {
    let lv = [0u8, 95, 135, 175, 215, 255];
    let q = |v: u8| -> usize {
        let mut best = 0;
        for (i, &l) in lv.iter().enumerate() {
            if (l as i32 - v as i32).abs() < (lv[best] as i32 - v as i32).abs() {
                best = i;
            }
        }
        best
    };
    let (ri, gi, bi) = (q(r), q(g), q(b));
    let cube = (lv[ri], lv[gi], lv[bi]);
    let d = |c: (u8, u8, u8)| {
        let dr = c.0 as i32 - r as i32;
        let dg = c.1 as i32 - g as i32;
        let db = c.2 as i32 - b as i32;
        dr * dr * 3 + dg * dg * 4 + db * db * 2
    };
    let avg = (r as u32 + g as u32 + b as u32) / 3;
    let gi_ = (((avg as i32 - 8).max(0)) / 10).min(23) as u8;
    let gv = 8 + gi_ * 10;
    if d((gv, gv, gv)) < d(cube) {
        232 + gi_
    } else {
        16 + 36 * ri as u8 + 6 * gi as u8 + bi as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_levels_stay_distinct_in_256() {
        // Idle wall, unread glow, working light must not merge without truecolor.
        let p = Pal::night();
        let idx = |c: Color| match c {
            Color::Rgb(r, g, b) => to_256(r, g, b),
            _ => 0,
        };
        let levels = [idx(p.ground), idx(p.glow), idx(p.beacon), idx(p.signal), idx(p.ember)];
        for i in 0..levels.len() {
            for j in i + 1..levels.len() {
                assert_ne!(levels[i], levels[j], "{i} vs {j}");
            }
        }
    }
}
