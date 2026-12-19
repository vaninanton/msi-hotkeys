//! The program's glyph: a fan in its housing, three swept blades round a hub,
//! in one colour on transparent like the system's own notification-area icons.
//!
//! `tools/make-icon.ps1` draws the same shape for the exe icon; the two must be
//! changed together.

use std::f64::consts::TAU;

/// How much of the pixel at `(x, y)` the glyph covers, 0 to 255, at `size`
/// pixels square. Sampled 4×4 per pixel, which is the anti-aliasing.
pub fn coverage(size: u32, x: u32, y: u32) -> u8 {
    const GRID: u32 = 4;

    let scale = f64::from(size) / 2.0;
    let mut hits = 0;
    for sy in 0..GRID {
        for sx in 0..GRID {
            let u = (f64::from(x) + (f64::from(sx) + 0.5) / f64::from(GRID)) / scale - 1.0;
            let v = (f64::from(y) + (f64::from(sy) + 0.5) / f64::from(GRID)) / scale - 1.0;
            if inside(u, v) {
                hits += 1;
            }
        }
    }
    (hits * 255 / (GRID * GRID)) as u8
}

/// The shape on the square from -1 to 1: a rim, a hub, and three blades between.
fn inside(u: f64, v: f64) -> bool {
    let radius = u.hypot(v);
    if (0.83..=0.99).contains(&radius) || radius < 0.22 {
        return true;
    }
    if radius > 0.72 {
        return false;
    }
    // Each blade is a wedge that twists with the radius and widens towards the
    // tip, so the three read as a fan rather than a pie.
    let twisted = 1.6f64.mul_add(radius, v.atan2(u));
    let phase = twisted.rem_euclid(TAU / 3.0);
    phase < 1.0f64.mul_add(radius, 0.15)
}

/// The whole glyph as RGBA in one colour.
pub fn rgba(size: u32, colour: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            out.extend_from_slice(&colour);
            out.push(coverage(size, x, y));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hub_is_solid_and_the_corners_clear() {
        assert_eq!(coverage(32, 15, 15), 255);
        assert_eq!(coverage(32, 0, 0), 0);
        // The rim, at the middle of the top edge.
        assert!(coverage(32, 15, 1) > 128);
        assert_eq!(coverage(32, 31, 31), 0);
    }
}
