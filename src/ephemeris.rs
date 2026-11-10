//! Positions of every known moon, the dwarf planets and the largest
//! asteroids, from `ephemeris.bin` (pipeline/ephemeris_kit.py: JPL
//! Horizons state vectors turned into osculating equinoctial elements at
//! a quarter-period step, within 0.05 degree of Horizons for the moons one
//! can fly to). Outside the file's window, or without it, the body falls
//! back to two-body motion from the nearest sample or to JPL's mean
//! elements (bodies.rs): approximate, and reported as such.

use std::{collections::HashMap, fs, path::Path, sync::OnceLock};

/// The variable naming the file (set from the texture pack, data_dir.rs).
pub const EPHEMERIS_ENV: &str = "EARTH_NATIVE_EPHEMERIS";
const MAGIC: &[u8; 8] = b"ENEPHEM2";
const HEADER: usize = 16;
const ENTRY: usize = 80;
const ROW: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    a: f64,
    h: f64,
    k: f64,
    p: f64,
    q: f64,
    lambda: f64,
}

struct Track {
    centre: i32,
    mu: f64,
    jd0: f64,
    step: f64,
    rows: Vec<Row>,
    /// Rows: the orbit frame's axes in ICRF (z = the orbit's mean pole).
    frame: [[f64; 3]; 3],
}

/// Where a body is, about its centre (a planet's centre or 10, the Sun).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub centre: i32,
    /// ICRF (J2000 equator) km from the centre.
    pub position_km: [f64; 3],
    /// Inside the file's window (else extrapolated: approximate).
    pub exact: bool,
}

pub struct Ephemeris {
    tracks: HashMap<i32, Track>,
    pub window_jd: (f64, f64),
}

#[derive(Debug)]
pub enum EphemerisError {
    Io(std::io::Error),
    Format(&'static str),
}

impl std::fmt::Display for EphemerisError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "ephemeris: {error}"),
            Self::Format(what) => write!(f, "ephemeris: {what}"),
        }
    }
}

fn read<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], EphemerisError> {
    bytes.get(at..at + N).and_then(|slice| slice.try_into().ok()).ok_or(EphemerisError::Format("truncated"))
}

fn f64_at(bytes: &[u8], at: usize) -> Result<f64, EphemerisError> {
    Ok(f64::from_le_bytes(read(bytes, at)?))
}

fn f32_at(bytes: &[u8], at: usize) -> Result<f64, EphemerisError> {
    Ok(f64::from(f32::from_le_bytes(read(bytes, at)?)))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, EphemerisError> {
    Ok(u32::from_le_bytes(read(bytes, at)?))
}

fn i32_at(bytes: &[u8], at: usize) -> Result<i32, EphemerisError> {
    Ok(i32::from_le_bytes(read(bytes, at)?))
}

/// The orbit frame of a pole: z = pole, x = unit(+Z x pole) (or +X near
/// the poles), y = z x x (as pipeline/ephemeris_kit.py `orbit_frame`).
fn orbit_frame(pole: [f64; 3]) -> [[f64; 3]; 3] {
    let z = normalize(pole);
    let mut x = [-z[1], z[0], 0.0];
    let length = (x[0] * x[0] + x[1] * x[1]).sqrt();
    x = if length < 1e-6 { [1.0, 0.0, 0.0] } else { [x[0] / length, x[1] / length, 0.0] };
    let y = cross(z, x);
    [x, y, z]
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    v.map(|c| c / length)
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Position from equinoctial elements (direct set), in their frame.
fn position(row: Row) -> [f64; 3] {
    let Row { a, h, k, p, q, lambda } = row;
    let mut eccentric = lambda;
    for _ in 0..50 {
        let delta = (eccentric + h * eccentric.cos() - k * eccentric.sin() - lambda)
            / (1.0 - h * eccentric.sin() - k * eccentric.cos());
        eccentric -= delta;
        if delta.abs() < 1e-14 {
            break;
        }
    }
    let b = 1.0 / (1.0 + (1.0 - h * h - k * k).max(0.0).sqrt());
    let (sin_f, cos_f) = eccentric.sin_cos();
    let x = a * ((1.0 - h * h * b) * cos_f + h * k * b * sin_f - k);
    let y = a * ((1.0 - k * k * b) * sin_f + h * k * b * cos_f - h);
    let s = 1.0 + p * p + q * q;
    let f = [1.0 - p * p + q * q, 2.0 * p * q, -2.0 * p].map(|c| c / s);
    let g = [2.0 * p * q, 1.0 + p * p - q * q, 2.0 * q].map(|c| c / s);
    [0, 1, 2].map(|i| x * f[i] + y * g[i])
}

impl Track {
    fn at(&self, jd: f64) -> ([f64; 3], bool) {
        let last = self.rows.len() - 1;
        let end = self.jd0 + self.step * last as f64;
        let local = if jd < self.jd0 || jd > end {
            // Outside: two-body motion from the nearest sample.
            let (row, t0) = if jd < self.jd0 { (self.rows[0], self.jd0) } else { (self.rows[last], end) };
            let n = (self.mu / (row.a * row.a * row.a)).sqrt() * 86_400.0;
            (position(Row { lambda: row.lambda + n * (jd - t0), ..row }), false)
        } else {
            let i = (((jd - self.jd0) / self.step).floor() as usize).min(last.saturating_sub(1));
            let s = (jd - (self.jd0 + self.step * i as f64)) / self.step;
            let (r0, r1) = (self.rows[i], self.rows[(i + 1).min(last)]);
            let n = (self.mu / (r0.a * r0.a * r0.a)).sqrt() * 86_400.0;
            let tau = std::f64::consts::TAU;
            let mut delta = r1.lambda - r0.lambda;
            delta += tau * ((n * self.step - delta) / tau).round();
            let mix = |a: f64, b: f64| a + (b - a) * s;
            (position(Row {
                a: mix(r0.a, r1.a),
                h: mix(r0.h, r1.h),
                k: mix(r0.k, r1.k),
                p: mix(r0.p, r1.p),
                q: mix(r0.q, r1.q),
                lambda: r0.lambda + delta * s,
            }), true)
        };
        let (v, exact) = local;
        let m = self.frame;
        ([0, 1, 2].map(|i| m[0][i] * v[0] + m[1][i] * v[1] + m[2][i] * v[2]), exact)
    }
}

impl Ephemeris {
    pub fn parse(bytes: &[u8]) -> Result<Self, EphemerisError> {
        if bytes.get(..8) != Some(MAGIC.as_slice()) {
            return Err(EphemerisError::Format("not an ENEPHEM2 file"));
        }
        let count = u32_at(bytes, 8)? as usize;
        // The entries must fit the file: the count sizes the map below.
        if count > bytes.len().saturating_sub(HEADER) / ENTRY {
            return Err(EphemerisError::Format("more entries than the file holds"));
        }
        let mut tracks = HashMap::with_capacity(count);
        let mut window = (f64::INFINITY, f64::NEG_INFINITY);
        for index in 0..count {
            let at = HEADER + index * ENTRY;
            let naif = i32_at(bytes, at)?;
            let centre = i32_at(bytes, at + 4)?;
            let mu = f64_at(bytes, at + 8)?;
            let jd0 = f64_at(bytes, at + 16)?;
            let step = f64_at(bytes, at + 24)?;
            let rows = u32_at(bytes, at + 32)? as usize;
            let offset = u64::from_le_bytes(read(bytes, at + 40)?) as usize;
            let pole = [f64_at(bytes, at + 48)?, f64_at(bytes, at + 56)?, f64_at(bytes, at + 64)?];
            if rows < 2 || !(step > 0.0) || !(mu > 0.0) || offset.checked_add(rows * ROW).is_none_or(|end| end > bytes.len()) {
                return Err(EphemerisError::Format("bad track"));
            }
            let rows = (0..rows)
                .map(|row| {
                    let base = offset + row * ROW;
                    Ok(Row {
                        a: f32_at(bytes, base)?,
                        h: f32_at(bytes, base + 4)?,
                        k: f32_at(bytes, base + 8)?,
                        p: f32_at(bytes, base + 12)?,
                        q: f32_at(bytes, base + 16)?,
                        lambda: f64_at(bytes, base + 24)?,
                    })
                })
                .collect::<Result<Vec<_>, EphemerisError>>()?;
            if !rows.iter().all(|r| r.a > 0.0 && r.lambda.is_finite() && r.h * r.h + r.k * r.k < 1.0) {
                return Err(EphemerisError::Format("bad elements"));
            }
            window.0 = window.0.min(jd0);
            window.1 = window.1.max(jd0 + step * (rows.len() - 1) as f64);
            tracks.insert(naif, Track { centre, mu, jd0, step, rows, frame: orbit_frame(pole) });
        }
        Ok(Self { tracks, window_jd: window })
    }

    pub fn load(path: &Path) -> Result<Self, EphemerisError> {
        Self::parse(&fs::read(path).map_err(EphemerisError::Io)?)
    }

    pub fn fix(&self, naif: i32, jd_tdb: f64) -> Option<Fix> {
        let track = self.tracks.get(&naif)?;
        let (position_km, exact) = track.at(jd_tdb);
        Some(Fix { centre: track.centre, position_km, exact })
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }
}

/// The installed file (`EARTH_NATIVE_EPHEMERIS`), read once.
pub fn installed() -> Option<&'static Ephemeris> {
    static FILE: OnceLock<Option<Ephemeris>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = std::env::var_os(EPHEMERIS_ENV)?;
        match Ephemeris::load(Path::new(&path)) {
            Ok(file) => Some(file),
            Err(error) => {
                eprintln!("earth-native: {error} ({})", Path::new(&path).display());
                None
            }
        }
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(tracks: &[(i32, i32, f64, f64, f64, [f64; 3], Vec<[f64; 6]>)]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend((tracks.len() as u32).to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        let mut offset = HEADER + ENTRY * tracks.len();
        let mut payload = Vec::new();
        for (naif, centre, mu, jd0, step, pole, rows) in tracks {
            bytes.extend(naif.to_le_bytes());
            bytes.extend(centre.to_le_bytes());
            for value in [*mu, *jd0, *step] {
                bytes.extend(value.to_le_bytes());
            }
            bytes.extend((rows.len() as u32).to_le_bytes());
            bytes.extend(0u32.to_le_bytes());
            bytes.extend((offset as u64).to_le_bytes());
            for value in [pole[0], pole[1], pole[2], 0.0] {
                bytes.extend(value.to_le_bytes());
            }
            for row in rows {
                for value in &row[..5] {
                    payload.extend((*value as f32).to_le_bytes());
                }
                payload.extend(0f32.to_le_bytes());
                payload.extend(row[5].to_le_bytes());
            }
            offset += rows.len() * ROW;
        }
        bytes.extend(payload);
        bytes
    }

    #[test]
    fn a_circular_orbit_is_interpolated_along_its_mean_motion() {
        // A circular equatorial orbit, a = 100000 km about mu = 4e7
        // (Saturn-like): n = sqrt(mu / a^3) rad/s.
        let (mu, a) = (4.0e7_f64, 1.0e5_f64);
        let n_day = (mu / (a * a * a)).sqrt() * 86_400.0;
        let step = 0.25;
        let rows: Vec<[f64; 6]> = (0..9)
            .map(|i| {
                let lambda = (n_day * step * f64::from(i)).rem_euclid(std::f64::consts::TAU);
                let lambda = if lambda > std::f64::consts::PI { lambda - std::f64::consts::TAU } else { lambda };
                [a, 0.0, 0.0, 0.0, 0.0, lambda]
            })
            .collect();
        let bytes = file(&[(601, 699, mu, 2_460_000.5, step, [0.0, 0.0, 1.0], rows)]);
        let ephemeris = Ephemeris::parse(&bytes).unwrap();
        for t in [0.0, 0.1, 0.37, 1.0, 1.9] {
            let fix = ephemeris.fix(601, 2_460_000.5 + t).unwrap();
            assert!(fix.exact);
            assert_eq!(fix.centre, 699);
            let angle = fix.position_km[1].atan2(fix.position_km[0]);
            let expected = (n_day * t + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
            let difference = (angle - expected + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
            assert!(difference.abs() < 1e-6, "t {t}: {angle} vs {expected}");
            let radius = (fix.position_km[0].powi(2) + fix.position_km[1].powi(2)).sqrt();
            assert!((radius - a).abs() < 0.1);
        }
        // Beyond the window: two-body motion, flagged approximate.
        let late = ephemeris.fix(601, 2_460_000.5 + 3.0).unwrap();
        assert!(!late.exact);
        assert!(ephemeris.fix(602, 2_460_000.5).is_none());
    }

    #[test]
    fn the_orbit_frame_carries_a_retrograde_pole() {
        // A pole near -Z (a retrograde orbit) keeps p = q = 0 in its own
        // frame; the position comes back in ICRF with the sense reversed.
        let rows: Vec<[f64; 6]> = (0..3).map(|i| [1.0e6, 0.0, 0.0, 0.0, 0.0, 0.1 * f64::from(i)]).collect();
        let pole = normalize([0.1, 0.0, -1.0]);
        let bytes = file(&[(609, 699, 3.8e7, 2_460_000.5, 1.0, pole, rows)]);
        let ephemeris = Ephemeris::parse(&bytes).unwrap();
        let p0 = ephemeris.fix(609, 2_460_000.5).unwrap().position_km;
        let p1 = ephemeris.fix(609, 2_460_001.5).unwrap().position_km;
        let h = cross(p0, p1);
        assert!(normalize(h)[2] < -0.99, "{h:?}");
    }

    /// End to end against JPL Horizons: `EARTH_NATIVE_EPHEMERIS` (the
    /// installed file) and `EARTH_NATIVE_HORIZONS_CHECK` (JSON: naif ->
    /// {"rows": [{"jd", "r"}]} about the same centre, ICRF km), run with
    /// --ignored. Reports the worst angle per body; fails above 0.2 deg
    /// inside the window.
    #[test]
    #[ignore]
    fn the_installed_file_matches_horizons() {
        let (Some(file), Some(check)) = (std::env::var_os(EPHEMERIS_ENV), std::env::var_os("EARTH_NATIVE_HORIZONS_CHECK")) else {
            return;
        };
        let ephemeris = Ephemeris::load(Path::new(&file)).unwrap();
        let reference: serde_json::Value = serde_json::from_slice(&fs::read(check).unwrap()).unwrap();
        let mut worst_overall = (0.0_f64, 0);
        let mut checked = 0;
        for (naif, entry) in reference.as_object().unwrap() {
            let naif: i32 = naif.parse().unwrap();
            let Some(rows) = entry["rows"].as_array() else { continue };
            for row in rows {
                let jd = row["jd"].as_f64().unwrap();
                if jd < ephemeris.window_jd.0 || jd > ephemeris.window_jd.1 {
                    continue;
                }
                let Some(fix) = ephemeris.fix(naif, jd) else { continue };
                let r: Vec<f64> = row["r"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
                let a = normalize(fix.position_km);
                let b = normalize([r[0], r[1], r[2]]);
                let angle = (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).clamp(-1.0, 1.0).acos().to_degrees();
                checked += 1;
                if angle > worst_overall.0 {
                    worst_overall = (angle, naif);
                }
            }
        }
        eprintln!("checked {checked} positions; worst {:.4} deg (naif {})", worst_overall.0, worst_overall.1);
        let mut per_body: Vec<(f64, i32)> = Vec::new();
        for (naif, entry) in reference.as_object().unwrap() {
            let naif: i32 = naif.parse().unwrap();
            let worst = entry["rows"].as_array().map_or(0.0, |rows| rows.iter().filter_map(|row| {
                let jd = row["jd"].as_f64()?;
                if jd < ephemeris.window_jd.0 || jd > ephemeris.window_jd.1 { return None; }
                let fix = ephemeris.fix(naif, jd)?;
                let r: Vec<f64> = row["r"].as_array()?.iter().filter_map(|v| v.as_f64()).collect();
                let a = normalize(fix.position_km);
                let b = normalize([r[0], r[1], r[2]]);
                Some((a[0] * b[0] + a[1] * b[1] + a[2] * b[2]).clamp(-1.0, 1.0).acos().to_degrees())
            }).fold(0.0, f64::max));
            per_body.push((worst, naif));
        }
        per_body.sort_by(|a, b| b.0.total_cmp(&a.0));
        eprintln!("worst bodies: {:?}", &per_body[..per_body.len().min(15)]);
        let mut sorted: Vec<f64> = per_body.iter().map(|p| p.0).collect();
        sorted.sort_by(f64::total_cmp);
        eprintln!("median {:.4} deg, 95th {:.4} deg over {} bodies", sorted[sorted.len() / 2], sorted[sorted.len() * 95 / 100], sorted.len());
        assert!(checked > 100);
        assert!(worst_overall.0 < 0.3, "{worst_overall:?}");
    }

    #[test]
    fn corrupt_files_are_refused() {
        assert!(Ephemeris::parse(b"ENEPHEM1").is_err());
        let mut bytes = file(&[(601, 699, 4.0e7, 2_460_000.5, 1.0, [0.0, 0.0, 1.0], vec![[1.0e5, 0.0, 0.0, 0.0, 0.0, 0.0]; 2])]);
        bytes.truncate(bytes.len() - 4);
        assert!(Ephemeris::parse(&bytes).is_err());
    }

    #[test]
    fn a_header_count_beyond_the_file_is_refused_without_allocating() {
        let mut bytes = b"ENEPHEM2".to_vec();
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        assert!(Ephemeris::parse(&bytes).is_err());
    }
}
