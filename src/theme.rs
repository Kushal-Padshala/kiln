//! Colours. Day: the pale, dust-hazed light through a crane cab's glass.
//! Night: the same street after dark, when the light trails carry everything.

use ratatui::style::Color;

use crate::provider::Kind;

#[derive(Clone, Debug)]
pub struct Pal {
    pub ground: Color,
    pub ink: Color,
    pub dim: Color,
    pub haze: Color,
    pub code_bg: Color,
    pub code_fg: Color,
    pub signal: Color,
    pub beacon: Color,
    pub ok: Color,
    pub hues: [Color; 5],
}

const fn rgb(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

impl Pal {
    pub fn day() -> Pal {
        Pal {
            ground: rgb(0xE3E8EA),
            ink: rgb(0x1B2227),
            dim: rgb(0x56626A),
            haze: rgb(0xB4BFC5),
            code_bg: rgb(0xD3DBDF),
            code_fg: rgb(0x1F4E8C),
            signal: rgb(0xC02D1A),
            beacon: rgb(0xC46F00),
            ok: rgb(0x1E7A52),
            hues: [rgb(0xC45A22), rgb(0x235BC8), rgb(0x7B3FC4), rgb(0x1E7A52), rgb(0x8A5A00)],
        }
    }

    pub fn night() -> Pal {
        Pal {
            ground: rgb(0x0E1316),
            ink: rgb(0xDCE3E6),
            dim: rgb(0x8A979E),
            haze: rgb(0x2E393F),
            code_bg: rgb(0x182126),
            code_fg: rgb(0x8FC1FF),
            signal: rgb(0xFF5A3D),
            beacon: rgb(0xFFAA2B),
            ok: rgb(0x4FD18B),
            hues: [rgb(0xFF8A4C), rgb(0x5C9DFF), rgb(0xB688FF), rgb(0x4FD18B), rgb(0xE0B040)],
        }
    }

    pub fn hue(&self, k: &Kind) -> Color {
        self.hues[match k {
            Kind::Claude => 0,
            Kind::Codex => 1,
            Kind::Gemini => 2,
            Kind::OpenCode => 3,
            Kind::Acp { .. } => 4,
        }]
    }
}

/// Blend `a` toward `b` by `t` (0 = a, 1 = b). Used to fade light trails
/// into whatever is behind them.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
            Color::Rgb(l(r1, r2), l(g1, g2), l(b1, b2))
        }
        _ => a,
    }
}
