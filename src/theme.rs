//! Colours of a Cairo housing-block courtyard seen from the roof.
//!
//! Night (default): limewashed walls gone almost black, and each room's state
//! is how much light its window throws — dark when idle, a low glow when it
//! has news, steady tungsten while it works, a hot blinking white when it needs
//! you, an ember when it failed. Day: noon on the same walls, where an open
//! window reads as a dark hole, so the levels invert but keep their order.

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
    /// Faint mashrabiya lattice drawn behind everything.
    pub lattice: Color,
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
            ground: rgb(0x0C0A08),
            ink: rgb(0xECE3D2),
            dim: rgb(0x92876F),
            haze: rgb(0x3A3229),
            wall: rgb(0x1C1813),
            lattice: rgb(0x1A1611),
            code_bg: rgb(0x15120E),
            code_fg: rgb(0xE9B872),
            signal: rgb(0xFFF0C2),
            beacon: rgb(0xE8A23A),
            glow: rgb(0x5A4424),
            ember: rgb(0xB8432A),
            ok: rgb(0x86B46E),
            on_light: rgb(0x120E09),
            hues: [rgb(0xE08A55), rgb(0x52AFC2), rgb(0xA996E8), rgb(0x86B46E), rgb(0xD4AE52)],
            syn: Syn {
                kw: rgb(0xE08A55),
                string: rgb(0xB9C77A),
                num: rgb(0xD4AE52),
                comment: rgb(0x6E6453),
                func: rgb(0x7FC4D2),
                typ: rgb(0xC9A8F0),
                punct: rgb(0x9A8F7A),
            },
        }
    }

    pub fn day() -> Pal {
        Pal {
            ground: rgb(0xEFE8DA),
            ink: rgb(0x231D16),
            dim: rgb(0x6F6452),
            haze: rgb(0xCDC3AF),
            wall: rgb(0xE2D9C7),
            lattice: rgb(0xE6DECF),
            code_bg: rgb(0xE5DDCC),
            code_fg: rgb(0x8A4B12),
            signal: rgb(0x2A1608),
            beacon: rgb(0x8C5A1C),
            glow: rgb(0xC8B48C),
            ember: rgb(0xA8361E),
            ok: rgb(0x3E7A2C),
            on_light: rgb(0xF6F0E4),
            hues: [rgb(0xB0531F), rgb(0x1F7486), rgb(0x6A4FC0), rgb(0x3E7A2C), rgb(0x8C6A10)],
            syn: Syn {
                kw: rgb(0xA8461A),
                string: rgb(0x55701E),
                num: rgb(0x8C6A10),
                comment: rgb(0x9A8E78),
                func: rgb(0x1F6A7C),
                typ: rgb(0x6A4FC0),
                punct: rgb(0x7A6F5C),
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
        if let Ok(v) = std::env::var("HOSH_COLOR") {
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
