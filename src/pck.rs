//! IAU rotation models and shapes from NAIF's generic planetary constants
//! kernel (assets/pck00011.tpc, the IAU WGCCRE 2015 report as corrected
//! by NAIF, public domain): pole right ascension and declination and prime
//! meridian angle as polynomials in time plus the nutation/precession
//! series of each system, and the triaxial radii, for every planet, major
//! moon and the best-known dwarf planets and asteroids. Parsed once, read
//! as published (no hand-copied numbers).

use std::{collections::HashMap, sync::OnceLock};

const KERNEL: &str = include_str!("../assets/pck00011.tpc");

fn kernel() -> &'static HashMap<String, Vec<f64>> {
    static VALUES: OnceLock<HashMap<String, Vec<f64>>> = OnceLock::new();
    VALUES.get_or_init(|| parse(KERNEL))
}

/// `NAME = ( v1 v2 ... )` assignments inside `\begindata` blocks; text
/// blocks (`\begintext`) are commentary and are skipped, as SPICE does.
pub(crate) fn parse(text: &str) -> HashMap<String, Vec<f64>> {
    let mut data = String::new();
    let mut in_data = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("\\begindata") {
            in_data = true;
        } else if trimmed.starts_with("\\begintext") {
            in_data = false;
        } else if in_data {
            data.push_str(line);
            data.push('\n');
        }
    }
    let mut values = HashMap::new();
    let mut rest = data.as_str();
    let number = |token: &str| token.replace(['D', 'd'], "E").parse::<f64>().ok();
    while let Some(equals) = rest.find('=') {
        let name = rest[..equals].split_whitespace().last().unwrap_or("").to_ascii_uppercase();
        let after = rest[equals + 1..].trim_start();
        if let Some(list) = after.strip_prefix('(') {
            // A vector: `NAME = ( v1 v2 ... )`.
            let Some(close) = list.find(')') else { break };
            let numbers: Option<Vec<f64>> = list[..close]
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|token| !token.is_empty())
                .map(number)
                .collect();
            if let (Some(numbers), false) = (numbers, name.is_empty()) {
                values.insert(name, numbers);
            }
            rest = &list[close + 1..];
        } else {
            // A scalar: `BODY4_MAX_PHASE_DEGREE = 2` (until 2026-11-08 it
            // swallowed the next assignment's parentheses: the Mars
            // system's nutation angles were lost, Phobos' and Deimos'
            // libration with them).
            let token = after.split_whitespace().next().unwrap_or("");
            if let (Some(value), false) = (number(token), name.is_empty()) {
                values.insert(name, vec![value]);
            }
            rest = &after[token.len().min(after.len())..];
        }
    }
    values
}

fn values(name: &str) -> Option<&'static [f64]> {
    kernel().get(name).map(Vec::as_slice)
}

/// Triaxial radii (km): a, b (equatorial, a toward the prime meridian for
/// the irregular moons) and c (polar).
pub fn radii_km(naif: i32) -> Option<[f64; 3]> {
    let r = values(&format!("BODY{naif}_RADII"))?;
    (r.len() == 3).then(|| [r[0], r[1], r[2]])
}

/// Pole right ascension and declination and prime meridian angle (radians,
/// J2000 / ICRF) at `tdb_days` since J2000.0 TDB, or `None` when the
/// kernel has no model for the body.
pub fn orientation(naif: i32, tdb_days: f64) -> Option<(f64, f64, f64)> {
    let ra = values(&format!("BODY{naif}_POLE_RA"))?;
    let dec = values(&format!("BODY{naif}_POLE_DEC"))?;
    let pm = values(&format!("BODY{naif}_PM"))?;
    let t = tdb_days / 36_525.0;
    let poly = |c: &[f64], x: f64| c.iter().rev().fold(0.0, |sum, &k| sum * x + k);
    let mut alpha = poly(ra, t);
    let mut delta = poly(dec, t);
    let mut w = poly(pm, tdb_days);
    // The system's nutation/precession angles belong to the barycentre
    // (BODY5 for Jupiter and its moons; BODY3 for the Moon); coefficient i
    // of a body multiplies the sine (RA, PM) or cosine (Dec) of angle i.
    let system = if naif >= 1_000 { 0 } else { naif / 100 };
    if let Some(angles) = (system > 0).then(|| values(&format!("BODY{system}_NUT_PREC_ANGLES"))).flatten() {
        let degree = values(&format!("BODY{system}_MAX_PHASE_DEGREE"))
            .and_then(|d| d.first().copied())
            .unwrap_or(1.0) as usize;
        let stride = degree + 1;
        let angle = |i: usize| -> Option<f64> {
            let terms = angles.get(i * stride..(i + 1) * stride)?;
            Some(poly(terms, t).to_radians())
        };
        let series = |name: &str, trig: fn(f64) -> f64| -> f64 {
            values(&format!("BODY{naif}_{name}")).map_or(0.0, |coefficients| {
                coefficients
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| **c != 0.0)
                    .filter_map(|(i, c)| angle(i).map(|theta| c * trig(theta)))
                    .sum()
            })
        };
        alpha += series("NUT_PREC_RA", f64::sin);
        delta += series("NUT_PREC_DEC", f64::cos);
        w += series("NUT_PREC_PM", f64::sin);
    }
    Some((alpha.to_radians(), delta.to_radians(), w.rem_euclid(360.0).to_radians()))
}

/// Rows: the body's +X (prime meridian), +Y (90 degrees east) and +Z
/// (north pole) axes in J2000 (ICRF) coordinates, so `fixed = M * j2000`.
pub fn j2000_to_fixed(naif: i32, tdb_days: f64) -> Option<[[f64; 3]; 3]> {
    let (alpha, delta, w) = orientation(naif, tdb_days)?;
    Some(axes(alpha, delta, w))
}

/// The body-fixed axes of a pole (alpha, delta) and prime meridian angle w:
/// x = node direction rotated by w in the equator, z = pole.
pub fn axes(alpha: f64, delta: f64, w: f64) -> [[f64; 3]; 3] {
    let (sa, ca) = alpha.sin_cos();
    let (sd, cd) = delta.sin_cos();
    let (sw, cw) = w.sin_cos();
    // The ascending node of the body's equator on the ICRF equator is at
    // RA alpha + 90 degrees: Q = (-sin a, cos a, 0); in the equator, 90
    // degrees on: P = pole x Q.
    let node = [-sa, ca, 0.0];
    let pole = [cd * ca, cd * sa, sd];
    let ahead = [-sd * ca, -sd * sa, cd];
    let x = [0, 1, 2].map(|i| cw * node[i] + sw * ahead[i]);
    let y = [0, 1, 2].map(|i| -sw * node[i] + cw * ahead[i]);
    [x, y, pole]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_parses_the_data_blocks_only() {
        // Radii of planets, moons and small bodies.
        assert_eq!(radii_km(599), Some([71_492.0, 71_492.0, 66_854.0]));
        assert_eq!(radii_km(401), Some([13.0, 11.4, 9.1]));
        assert!(radii_km(606).is_some_and(|r| (r[0] - 2_575.0).abs() < 1.0));
        // The Jupiter system's angles appear in a commentary block too:
        // only the \begindata copy may be read (pairs, 15+ angles).
        let angles = values("BODY5_NUT_PREC_ANGLES").unwrap();
        assert_eq!(angles.len() % 2, 0);
        assert!(angles.len() >= 30, "{}", angles.len());
        // Phobos's prime meridian has the quadratic (tidal) term.
        assert_eq!(values("BODY401_PM").unwrap().len(), 3);
        // A scalar assignment does not swallow the next vector: the Mars
        // system's angles are quadratic (degree 2: triples).
        assert_eq!(values("BODY4_MAX_PHASE_DEGREE"), Some([2.0].as_slice()));
        let mars_angles = values("BODY4_NUT_PREC_ANGLES").unwrap();
        assert_eq!(mars_angles.len() % 3, 0);
        assert!((mars_angles[0] - 190.72646643).abs() < 1e-9);
    }

    #[test]
    fn rotation_matches_the_published_models() {
        // Jupiter (IAU 2015, System III): W = 284.95 + 870.536 d, pole RA
        // 268.056595 - 0.006499 T + small terms; at J2000 the pole is at
        // (268.0566, 64.4953) to a few thousandths of a degree.
        let (alpha, delta, w) = orientation(599, 0.0).unwrap();
        assert!((alpha.to_degrees() - 268.0566).abs() < 0.01, "{}", alpha.to_degrees());
        assert!((delta.to_degrees() - 64.4953).abs() < 0.01, "{}", delta.to_degrees());
        assert!((w.to_degrees() - 284.95).abs() < 0.01, "{}", w.to_degrees());
        // Io is locked: W = 200.39 + 203.4889538 d + small terms.
        let (_, _, w0) = orientation(501, 0.0).unwrap();
        let (_, _, w1) = orientation(501, 1.0).unwrap();
        let rate = (w1 - w0).to_degrees().rem_euclid(360.0);
        assert!((rate - 203.4889538).abs() < 0.05, "{rate}");
        // Titan's model exists; Hyperion (chaotic) has none.
        assert!(orientation(606, 9_000.0).is_some());
        assert!(orientation(607, 9_000.0).is_none());
    }

    #[test]
    fn axes_are_orthonormal_and_right_handed() {
        let m = j2000_to_fixed(606, 9_800.0).unwrap();
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        for i in 0..3 {
            assert!((dot(m[i], m[i]) - 1.0).abs() < 1e-12);
            for j in 0..i {
                assert!(dot(m[i], m[j]).abs() < 1e-12);
            }
        }
        let cross = [
            m[0][1] * m[1][2] - m[0][2] * m[1][1],
            m[0][2] * m[1][0] - m[0][0] * m[1][2],
            m[0][0] * m[1][1] - m[0][1] * m[1][0],
        ];
        assert!(dot(cross, m[2]) > 0.999_999);
    }
}
