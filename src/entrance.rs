//! kiln's entrance: a bottle kiln under the night sky. A brick slides into the
//! firing mouth, the kiln lights, embers lift off the chimney, and the whole
//! picture settles into a small emblem above the welcome screen, where the
//! fire keeps breathing while you're there.
//!
//! Drawn on `pix::Canvas` (anti-aliased half-blocks, braille embers) from a
//! design space of 120 × 72 square pixels, so it can be painted at any size
//! and position, every frame, with motion as smooth as the terminal allows.

use crate::pix::{self, ease, ease_out, fbm, hash, lerp, scale, Canvas, Rgb, Spark};

/// Seconds from launch until the emblem has settled and the welcome is fully in.
pub const DURATION: f32 = 4.4;
/// When the art starts moving from centre stage to the emblem.
pub const SETTLE_AT: f32 = 3.35;

pub const W: f32 = 120.0;
pub const H: f32 = 72.0;
const FLOOR: f32 = 62.0;
const CX: f32 = 60.0;

/// Half-width of the kiln's body at design height `y`: lip, neck, shoulder,
/// a full belly, and a wide foot.
fn half_width(y: f32) -> f32 {
    const P: [(f32, f32); 8] = [(3.0, 9.4), (5.5, 8.0), (15.0, 7.0), (20.0, 10.5), (27.0, 19.0), (37.0, 24.6), (49.0, 25.6), (FLOOR, 27.5)];
    if y <= P[0].0 {
        return P[0].1;
    }
    for k in 1..P.len() {
        if y <= P[k].0 {
            let (a, b) = (P[k - 1], P[k]);
            return a.1 + (b.1 - a.1) * ease((y - a.0) / (b.0 - a.0));
        }
    }
    P[P.len() - 1].1
}

/// Fire colour ramp: cool ember → deep red → orange → amber → near white.
fn fire(v: f32, base: Rgb) -> Rgb {
    let stops = [(0.0, base), (0.22, pix::rgb(0x5A140A)), (0.45, pix::rgb(0xC2410F)), (0.68, pix::rgb(0xF08A24)), (0.86, pix::rgb(0xFFC45E)), (1.0, pix::rgb(0xFFF3D6))];
    let v = v.clamp(0.0, 1.0);
    for k in 1..stops.len() {
        if v <= stops[k].0 {
            let (a, b) = (stops[k - 1], stops[k]);
            return lerp(a.1, b.1, (v - a.0) / (b.0 - a.0));
        }
    }
    stops[stops.len() - 1].1
}

pub struct Frame {
    /// Firing progress in seconds since launch (held at DURATION once settled).
    pub t: f32,
    /// Free-running seconds, for the flicker of flames and embers.
    pub clock: f32,
    /// Design-space → canvas pixels: X = ox + x·s, Y = oy + y·s.
    pub ox: f32,
    pub oy: f32,
    pub s: f32,
    pub night: bool,
    /// 0..1 how much of the scene is visible (fades the whole picture in).
    pub alpha: f32,
    /// 0..1: a sky of twinkling stars across the whole canvas.
    pub stars: f32,
    /// 0..1: the earth and shadow under the kiln (gone once it floats on a sky).
    pub earth: f32,
}

/// How hot the kiln is at firing time `t`: cold until the brick is in, then
/// it catches over about a second and holds.
pub fn heat(t: f32) -> f32 {
    ease((t - 1.95) / 1.3)
}

pub fn paint(c: &mut Canvas, f: &Frame) {
    let (ox, oy, s) = (f.ox, f.oy, f.s);
    let p = |x: f32, y: f32| (ox + x * s, oy + y * s);
    let d = |px: f32, py: f32| ((px - ox) / s, (py - oy) / s);
    let heat = heat(f.t);
    let flick = 0.86 + 0.14 * (fbm(f.clock * 2.3, 0.5, 9) * 2.0 - 0.5).clamp(0.0, 1.0);
    let a = f.alpha;

    let (clay_lit, clay_dark, mortar, iron) = if f.night {
        (pix::rgb(0xB06A4C), pix::rgb(0x3A211B), pix::rgb(0x2A1915), pix::rgb(0x2B201E))
    } else {
        (pix::rgb(0xD69A78), pix::rgb(0x7A4A3A), pix::rgb(0x6A4034), pix::rgb(0x5A4440))
    };
    let warm = pix::rgb(0xFF8A3A);

    // Ground: a low rise of earth the kiln stands on, fading out at the sides.
    {
        let (gx, gy) = p(CX, FLOOR);
        let earth = if f.night { pix::rgb(0x17130F) } else { pix::rgb(0xC9B8A4) };
        let (rx, depth) = (58.0 * s, 9.0 * s);
        let (xa, xb) = ((gx - rx) as i32, (gx + rx) as i32);
        for y in (gy - 0.5 * s) as i32..(gy + depth) as i32 {
            for x in xa.max(0)..xb {
                let u = (x as f32 + 0.5 - gx) / rx;
                let v = (y as f32 + 0.5 - gy) / depth;
                let k = (1.0 - u * u).max(0.0).powf(0.8) * (1.0 - v.max(0.0)).powf(1.5);
                c.blend(x, y, earth, k * 0.9 * a * f.earth);
            }
        }
    }

    // Light pooled on the ground in front of the mouth, and the kiln's shadow.
    {
        let (gx, gy) = p(CX, FLOOR + 1.0);
        let (rx, ry) = (34.0 * s, 5.0 * s);
        let (xa, xb) = ((gx - rx * 1.6) as i32, (gx + rx * 1.6) as i32);
        let (ya, yb) = ((gy - ry * 1.4) as i32, (gy + ry * 2.4) as i32);
        for y in ya.max(0)..yb {
            for x in xa.max(0)..xb {
                let (u, v) = ((x as f32 + 0.5 - gx) / rx, (y as f32 + 0.5 - gy) / ry);
                let r2 = u * u + v * v;
                c.add(x, y, warm, heat * flick * 0.42 * (-r2 * 1.4).exp() * a);
                if y as f32 >= gy - 0.5 * s {
                    c.blend(x, y, pix::rgb(0x050506), 0.35 * (-r2 * 2.2).exp() * a * f.earth * (1.0 - heat * 0.5));
                }
            }
        }
    }

    // The body: a bottle kiln laid in brick courses, lit from the left and
    // from its own fire below.
    let mut body: Vec<(f32, f32)> = Vec::with_capacity(140);
    let steps = 64;
    for k in 0..=steps {
        let y = FLOOR - (FLOOR - 3.0) * k as f32 / steps as f32;
        body.push(p(CX - half_width(y), y));
    }
    for k in (0..=steps).rev() {
        let y = FLOOR - (FLOOR - 3.0) * k as f32 / steps as f32;
        body.push(p(CX + half_width(y), y));
    }
    // Masonry only where it can be resolved (a course needs ~4 pixels);
    // smaller, it would alias into stripes, so the clay reads smooth instead.
    let course = 4.4;
    let detail = ((course * s - 3.0) / 2.5).clamp(0.0, 1.0);
    let px_per_unit = s.max(0.01);
    c.poly_fn(
        &body,
        |px, py| {
            let (x, y) = d(px, py);
            let hw = half_width(y).max(1.0);
            let u = ((x - CX) / hw).clamp(-1.0, 1.0);
            // Round body: lambert from a key light up-left, plus a cool rim.
            let n = (1.0 - u * u).max(0.0).sqrt();
            let key = (0.30 + 0.70 * (n * 0.82 - u * 0.48)).clamp(0.0, 1.0);
            // Smooth falloff toward both edges plus soft clay mottling.
            let key = key * (0.92 + 0.08 * fbm(x * 0.18, y * 0.22, 21));
            let mut col = lerp(clay_dark, clay_lit, ease(key));
            // Courses of brick, staggered, with a little variety per brick.
            let row = (y / course).floor();
            let ang = u.asin() * hw / 6.5;
            let off = if row as i32 % 2 == 0 { 0.0 } else { 0.5 };
            let brick = (ang + off).floor();
            col = scale(col, 1.0 + (hash(row as i32, brick as i32 + 77) - 0.5) * 0.10 * detail);
            let fy = (y / course).fract();
            let fx = (ang + off).fract();
            let lw = 0.5 / px_per_unit;
            let joint = ((lw - fy.min(1.0 - fy) * course) / lw).clamp(0.0, 1.0)
                .max(((lw - fx.min(1.0 - fx) * 6.5 * n.max(0.2)) / lw).clamp(0.0, 1.0) * (y > 18.0) as i32 as f32);
            col = lerp(col, mortar, joint * detail * 0.55);
            // Iron hoops around the belly and the shoulder.
            for (hy, hh) in [(25.0, 1.1), (40.5, 1.3)] {
                let k = (1.0 - ((y - hy).abs() - hh * 0.5) * px_per_unit).clamp(0.0, 1.0);
                col = lerp(col, lerp(iron, clay_lit, key * 0.25), k);
            }
            // Fire light washing up the face from the mouth.
            let dx = (x - CX) / 22.0;
            let dy = (FLOOR - 6.0 - y) / 26.0;
            let wash = (-(dx * dx + dy * dy) * 1.8).exp() * heat * flick;
            [
                (col[0] + warm[0] * wash * 0.55).min(1.0),
                (col[1] + warm[1] * wash * 0.38).min(1.0),
                (col[2] + warm[2] * wash * 0.22).min(1.0),
            ]
        },
        a,
    );
    // The lip of the chimney catches the sky.
    let (l0, l1) = (p(CX - 9.6, 2.6), p(CX + 9.6, 4.4));
    c.rect(l0.0, l0.1, l1.0, l1.1, lerp(clay_lit, pix::rgb(0xE8C2A6), 0.35), a);
    let (m0, m1) = (p(CX - 6.4, 2.9), p(CX + 6.4, 3.9));
    c.rect(m0.0, m0.1, m1.0, m1.1, pix::rgb(0x120B0A), a);

    // The firing mouth: an arch of voussoirs around a chamber that heats up.
    let (mx, my, mr) = (CX, 51.5, 8.2);
    let arch = |r: f32, extra: f32| {
        let mut v = vec![p(mx - r, FLOOR + extra)];
        for k in 0..=28 {
            let ang = std::f32::consts::PI * (1.0 + k as f32 / 28.0);
            v.push(p(mx + r * ang.cos(), my + r * ang.sin()));
        }
        v.push(p(mx + r, FLOOR + extra));
        v
    };
    c.poly_fn(
        &arch(mr + 2.6, 0.0),
        |px, py| {
            let (x, y) = d(px, py);
            let ang = (y - my).atan2(x - mx);
            let j = ((ang * 9.0 / std::f32::consts::PI).fract() - 0.5).abs();
            let base = lerp(clay_lit, pix::rgb(0xE3A27A), 0.25 + heat * 0.35);
            let joint = ((j - 0.42) / 0.08).clamp(0.0, 1.0);
            lerp(base, mortar, joint * detail * 0.8)
        },
        a,
    );
    let chamber = lerp(pix::rgb(0x0C0807), pix::rgb(0x3A120A), heat);
    c.poly(&arch(mr, 0.0), chamber, a);

    // The brick: slides in from the left along the ground, with a little hop,
    // and comes to rest in the mouth just before the kiln catches.
    let travel = ease_out((f.t - 0.45) / 1.5);
    if travel > 0.0 {
        let bx = -18.0 + (CX - 5.2 + 18.0) * travel;
        let hop = (travel * std::f32::consts::PI).sin() * 3.2 * (1.0 - travel);
        let by = FLOOR - 0.2 - hop;
        let (bw, bh, dz) = (10.4, 4.0, 2.2);
        let glow = heat;
        let face = lerp(pix::rgb(0xC07050), pix::rgb(0xFF9A54), glow * 0.8);
        let top = lerp(pix::rgb(0xE2A07A), pix::rgb(0xFFD2A0), glow * 0.7);
        let side = lerp(pix::rgb(0x8A4A34), pix::rgb(0xD0602C), glow * 0.7);
        // Soft shadow under it.
        let (s0, s1) = (p(bx - 0.6, FLOOR - 0.4), p(bx + bw + dz + 0.4, FLOOR + 0.9));
        c.rect(s0.0, s0.1, s1.0, s1.1, pix::rgb(0x050505), 0.45 * a * (1.0 - glow));
        c.poly(&[p(bx, by - bh), p(bx + bw, by - bh), p(bx + bw, by), p(bx, by)], face, a);
        c.poly(&[p(bx, by - bh), p(bx + dz, by - bh - dz * 0.8), p(bx + bw + dz, by - bh - dz * 0.8), p(bx + bw, by - bh)], top, a);
        c.poly(&[p(bx + bw, by - bh), p(bx + bw + dz, by - bh - dz * 0.8), p(bx + bw + dz, by - dz * 0.8), p(bx + bw, by)], side, a);
        // The maker's mark: a small k pressed into the face.
        if s > 0.55 {
            let mk = lerp(face, pix::rgb(0x5A2A1C), 0.6);
            c.rect(p(bx + 3.6, 0.0).0, p(0.0, by - bh + 0.9).1, p(bx + 4.4, 0.0).0, p(0.0, by - 0.9).1, mk, a);
            c.poly(&[p(bx + 4.4, by - 2.2), p(bx + 6.6, by - bh + 0.9), p(bx + 7.4, by - bh + 0.9), p(bx + 4.9, by - 1.8)], mk, a);
            c.poly(&[p(bx + 4.8, by - 2.4), p(bx + 7.4, by - 0.9), p(bx + 6.5, by - 0.9), p(bx + 4.4, by - 1.9)], mk, a);
        }
    }

    // Flames: a noise field rising through the mouth, cut off by height, mapped
    // through the fire ramp. Smooth because it's computed per pixel per frame.
    if heat > 0.01 {
        let t = f.clock;
        c.poly_fn(
            &arch(mr - 0.4, 0.0),
            |px, py| {
                let (x, y) = d(px, py);
                let rise = (FLOOR - y) / (mr + FLOOR - my);
                let n = fbm(x * 0.32, y * 0.26 + t * 3.1, 3) * 0.75 + fbm(x * 0.7 - t * 0.4, y * 0.6 + t * 5.2, 4) * 0.25;
                let v = (n * 1.35 - rise * 1.05 + 0.18) * heat * flick;
                fire(v, chamber)
            },
            a,
        );
        // The mouth glows into the night; a pulse of light as it catches.
        let (gx, gy) = p(mx, FLOOR - 4.5);
        let catch = (-((f.t - 2.15) / 0.24).powi(2)).exp() * 0.45;
        c.glow(gx, gy, 15.0 * s, warm, (0.36 * heat * flick + catch) * a);
        c.glow(gx, gy, 5.5 * s, pix::rgb(0xFFD08A), (0.30 * heat * flick + catch) * a);
        // Heat haze over the chimney (only big enough to read as haze).
        let (hx, hy) = p(CX, 2.0);
        for k in 0..if s > 0.5 { 4 } else { 0 } {
            let life = 3.2;
            let age = (t + k as f32 * life / 4.0) % life;
            let fr = age / life;
            let (sx, sy) = (hx + ((t * 0.7 + k as f32).sin() * 2.0 + fr * 7.0) * s, hy - fr * 16.0 * s);
            c.glow(sx, sy, (3.0 + fr * 6.0) * s, pix::rgb(0x8A7A78), 0.05 * heat * (1.0 - fr) * a);
        }
    }

    // Embers: born at the chimney and the mouth, lifted and blown a little east.
    if heat > 0.02 {
        for i in 0..34 {
            let from_mouth = i % 3 == 0;
            let life = if from_mouth { 0.9 + hash(i, 1) * 0.7 } else { 1.8 + hash(i, 1) * 1.6 };
            let age = (f.clock + hash(i, 2) * life) % life;
            let fr = age / life;
            let (x0, y0) = if from_mouth { (mx + (hash(i, 3) - 0.5) * 10.0, my + 4.0) } else { (CX + (hash(i, 3) - 0.5) * 9.0, 3.0) };
            let lift = if from_mouth { 12.0 } else { 30.0 + hash(i, 4) * 18.0 };
            let x = x0 + (fr * 5.0 + (f.clock * 1.7 + i as f32).sin() * 1.6 * fr) * if from_mouth { 0.6 } else { 1.0 };
            let y = y0 - fr * lift - fr * fr * 4.0;
            let (px, py) = p(x, y);
            let b = heat * (1.0 - fr).powf(1.4) * (0.6 + 0.4 * (f.clock * 9.0 + i as f32 * 2.1).sin().abs()) * a;
            c.spark(Spark { x: px * 2.0, y: py * 2.0, color: lerp(pix::rgb(0xFFE0A0), pix::rgb(0xE8501C), fr), a: b });
        }
    }
    // Stars last, but only where nothing was painted: they stay behind the kiln.
    if f.stars > 0.0 && f.night {
        let (cols, rows) = (c.w as f32, c.h as f32 / 2.0);
        let n = ((cols * rows) / 55.0) as i32;
        for i in 0..n {
            let (sx, sy) = (hash(i, 11) * cols * 2.0, hash(i, 23) * rows * 4.0 * 0.62);
            let tw = 0.55 + 0.45 * (f.clock * (0.6 + hash(i, 5) * 1.8) + hash(i, 7) * std::f32::consts::TAU).sin();
            let b = (0.25 + hash(i, 3).powi(3) * 0.75) * tw * f.stars;
            let pi = ((sy / 2.0) as usize).min(c.h - 1) * c.w + ((sx / 2.0) as usize).min(c.w - 1);
            if c.cover[pi] > 0.05 {
                continue;
            }
            c.spark(Spark { x: sx, y: sy, color: lerp(pix::rgb(0xAFC4FF), pix::rgb(0xFFF4E0), hash(i, 9)), a: b });
        }
    }

}

/// Where the art sits at firing time `t`: centre stage first, then it glides
/// to the emblem box. Both given as (centre x, centre y, scale) in pixels.
pub fn place(t: f32, stage: (f32, f32, f32), emblem: Option<(f32, f32, f32)>) -> (f32, f32, f32, f32) {
    let k = ease((t - SETTLE_AT) / (DURATION - SETTLE_AT));
    let (cx, cy, s, alpha) = match emblem {
        Some(e) => (stage.0 + (e.0 - stage.0) * k, stage.1 + (e.1 - stage.1) * k, stage.2 + (e.2 - stage.2) * k, 1.0),
        // No room for an emblem: the art simply fades away in place.
        None => (stage.0, stage.1, stage.2, 1.0 - k),
    };
    let fade_in = ease(t / 0.7);
    (cx - W * 0.5 * s, cy - H * 0.5 * s, s, alpha * fade_in)
}

/// Shared kiln forging animation stage used by both `kiln update` CLI and the in-app update overlay.
#[allow(clippy::too_many_arguments)]
pub fn render_forge(
    buf: &mut ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    pal: &crate::theme::Pal,
    clock: f32,
    progress: f32,
    title: &str,
    detail: &str,
    hint: &str,
) {
    use ratatui::style::{Modifier, Style};
    use unicode_width::UnicodeWidthStr;

    if area.width < 12 || area.height < 6 {
        return;
    }
    let night = crate::scene::is_night(pal.ground);
    let ground = pix::of(pal.ground);
    let p = progress.clamp(0.0, 1.0);
    // Heat the kiln smoothly from brick glow to roaring forge fire with `progress`.
    let fire_t = 1.95 + p * 1.45;
    let kiln_h = area.height.saturating_sub(7).max(6);
    let (wp, hp) = (area.width as f32, kiln_h as f32 * 2.0);
    let s = (wp / W).min(hp / H) * 0.72;
    let ox = wp * 0.5 - W * 0.5 * s;
    let oy = hp * 0.50 - H * 0.5 * s;
    let mut c = Canvas::new(area.width, kiln_h);
    paint(
        &mut c,
        &Frame { t: fire_t, clock, ox, oy, s, night, alpha: 1.0, stars: 0.7, earth: 1.0 },
    );
    // Forge sparks swirling up around the kiln neck as progress climbs.
    let n = (10.0 + p * 26.0) as i32;
    let ring_r = (36.0 * s).max(8.0);
    for i in 0..n {
        let ang = clock * (1.2 + (i % 3) as f32 * 0.35) + i as f32 * std::f32::consts::TAU / n as f32;
        let lift = ((clock * 0.65 + hash(i, 19)) % 1.0) * 14.0 * s;
        let sx = wp * 0.5 + ang.cos() * (ring_r + lift * 0.3);
        let sy = hp * 0.52 + ang.sin() * ring_r * 0.35 - lift;
        if sy >= 0.0 && sy < hp {
            let glow = (0.35 + 0.65 * p) * (0.5 + 0.5 * (clock * 5.0 + i as f32).sin());
            let col = lerp(pix::rgb(0xFF9640), pix::rgb(0xFFE7B8), hash(i, 29));
            c.spark(Spark { x: sx * 2.0, y: sy * 2.0, color: col, a: glow });
        }
    }
    c.blit(buf, (area.x, area.y), ground, 1.0);

    // Status typography + gauge centered beneath the kiln.
    let cy = area.y + kiln_h;
    let base = Style::new().bg(pal.ground);
    let put_centered = |buf: &mut ratatui::buffer::Buffer, row: u16, text: &str, style: Style| {
        if row >= area.bottom() || text.is_empty() {
            return;
        }
        let max_w = area.width.saturating_sub(4) as usize;
        let tw = text.width().min(max_w);
        let x = area.x + area.width.saturating_sub(tw as u16) / 2;
        let shown: String = text.chars().take(max_w).collect();
        buf.set_string(x, row, shown, style);
    };
    put_centered(buf, cy, title, base.fg(pal.ink).add_modifier(Modifier::BOLD));
    if cy + 2 < area.bottom() {
        let gauge_w = area.width.saturating_sub(14).clamp(16, 40) as usize;
        let fill = ((p * gauge_w as f32).round() as usize).min(gauge_w);
        let pct = format!(" {:>3}%", (p * 100.0).round() as u32);
        let total = gauge_w + pct.len();
        let gx = area.x + area.width.saturating_sub(total as u16) / 2;
        buf.set_string(gx, cy + 2, "━".repeat(fill), base.fg(pal.beacon).add_modifier(Modifier::BOLD));
        buf.set_string(gx + fill as u16, cy + 2, "─".repeat(gauge_w - fill), base.fg(pal.wall));
        buf.set_string(gx + gauge_w as u16, cy + 2, pct, base.fg(pal.dim));
    }
    put_centered(buf, cy + 4, detail, base.fg(pal.dim));
    put_centered(buf, cy + 5, hint, base.fg(pal.dim));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiln_heats_after_the_brick_and_settles() {
        assert_eq!(heat(0.5), 0.0);
        assert!(heat(DURATION) > 0.99);
        let (_, _, s0, _) = place(0.5, (60.0, 30.0, 0.8), Some((60.0, 8.0, 0.2)));
        let (_, _, s1, _) = place(DURATION, (60.0, 30.0, 0.8), Some((60.0, 8.0, 0.2)));
        assert!((s0 - 0.8).abs() < 1e-4 && (s1 - 0.2).abs() < 1e-4);
    }

    #[test]
    fn paints_a_lit_kiln_with_embers() {
        let mut c = Canvas::new(120, 36);
        let f = Frame { t: DURATION, clock: 3.0, ox: 0.0, oy: 0.0, s: 1.0, night: true, alpha: 1.0, stars: 1.0, earth: 1.0 };
        paint(&mut c, &f);
        // The belly is solid; the mouth is hot (red channel dominant).
        assert!(c.cover[(40 * 120) + 60] > 0.99);
        let mouth = c.px[(58 * 120) + 60];
        assert!(mouth[0] > mouth[2] + 0.2, "{mouth:?}");
        assert!(!c.sparks.is_empty());
    }

    #[test]
    fn forge_renders_progress_and_title() {
        let pal = crate::theme::Pal::night();
        let area = ratatui::layout::Rect::new(0, 0, 70, 26);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        buf.set_style(area, ratatui::style::Style::new().bg(pal.ground));
        render_forge(&mut buf, area, &pal, 1.8, 0.72, "forging kiln v0.2.0", "downloading release", "Esc close");
        let text: String = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf.cell((x, y)).unwrap().symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("forging kiln v0.2.0"));
        assert!(text.contains("72%"));
        assert!(text.contains("Esc close"));
    }

    /// Renders the lit kiln for the README logo:
    /// Export RGBA frames and spark positions for `assets/logo.py`.
    #[test]
    #[ignore]
    fn logo() {
        let Ok(dir) = std::env::var("KILN_LOGO") else { return };
        let animated = std::env::var_os("KILN_LOGO_ANIMATED").is_some();
        let s = if animated { 5.0 } else { 10.0 };
        // Headroom over the chimney for the embers in flight.
        let top = 22.0;
        let clock = std::env::var("KILN_LOGO_CLOCK").ok().and_then(|c| c.parse().ok()).unwrap_or(2.1);
        let (cols, rows) = ((W * s) as u16, ((H + top) * s / 2.0) as u16);
        // Four seconds at 30 fps, with another 18 frames for the loop transition.
        let count = if animated { 138 } else { 1 };
        for (theme, night) in [("night", true), ("day", false)] {
            for i in 0..count {
                let name = if animated { format!("{theme}-{i:03}") } else { theme.into() };
                let mut c = Canvas::new(cols, rows);
                let f = Frame { t: DURATION, clock: clock + i as f32 / 30.0, ox: 0.0, oy: top * s, s, night, alpha: 1.0, stars: 0.0, earth: 1.0 };
                paint(&mut c, &f);
                let mut out = Vec::with_capacity(8 + c.w * c.h * 4);
                out.extend((c.w as u32).to_le_bytes());
                out.extend((c.h as u32).to_le_bytes());
                for (p, &a) in c.px.iter().zip(&c.cover) {
                    // Pixels blend over black: undo that so edges keep their colour.
                    let k = if a > 0.0 { 1.0 / a } else { 0.0 };
                    out.extend(p.iter().map(|v| ((v * k).clamp(0.0, 1.0) * 255.0).round() as u8));
                    out.push((a.clamp(0.0, 1.0) * 255.0).round() as u8);
                }
                std::fs::write(format!("{dir}/{name}.rgba"), out).unwrap();
                let sparks: String = c.sparks.iter().map(|p| format!("{} {} {} {} {} {}\n", p.x / 2.0, p.y / 2.0, p.color[0], p.color[1], p.color[2], p.a)).collect();
                std::fs::write(format!("{dir}/{name}.sparks"), sparks).unwrap();
            }
        }
    }
}
