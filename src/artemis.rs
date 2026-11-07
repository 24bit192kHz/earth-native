//! Artemis II: Orion's flown path around the Moon (April 2-10, 2026).
//!
//! `assets/artemis2-orion.csv` holds JPL Horizons' state of target -1024
//! (NASA/JSC navigation, concatenated OEMs) relative to the Moon's centre in
//! the ICRF, every five minutes. Between samples the position is a cubic
//! Hermite of the two neighbouring states (positions and velocities): within
//! 2 m of Horizons near the Moon, where Orion passed 8 282 km from the
//! centre at 23:00 UTC on April 6.

use crate::astronomy::{CelestialState, EARTH_EQUATORIAL_RADIUS_KM};

const TRAJECTORY: &str = include_str!("../assets/artemis2-orion.csv");

/// The Earthset photograph (6:41 pm EDT, 22:41 UTC on 2026-04-06): Earth
/// sinking behind the Moon's limb, just before the far-side blackout.
pub const EARTHSET_UNIX: i64 = 1_775_515_260;

/// One Horizons sample: unix seconds, Moon-centred ICRF position (km) and
/// velocity (km/s).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    unix: f64,
    position: [f64; 3],
    velocity: [f64; 3],
}

fn samples() -> &'static [Sample] {
    static SAMPLES: std::sync::OnceLock<Vec<Sample>> = std::sync::OnceLock::new();
    SAMPLES.get_or_init(|| {
        TRAJECTORY
            .lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .filter_map(|line| {
                let values: Vec<f64> = line.split(',').map(|v| v.trim().parse::<f64>()).collect::<Result<_, _>>().ok()?;
                (values.len() == 7 && values.iter().all(|v| v.is_finite())).then(|| Sample {
                    unix: values[0],
                    position: [values[1], values[2], values[3]],
                    velocity: [values[4], values[5], values[6]],
                })
            })
            .collect()
    })
}

/// First and last instant of the flown path (unix seconds).
pub fn span() -> (f64, f64) {
    let samples = samples();
    match (samples.first(), samples.last()) {
        (Some(first), Some(last)) => (first.unix, last.unix),
        _ => (0.0, 0.0),
    }
}

/// Whether Orion's position is known at `unix` (seconds).
pub fn covers(unix: f64) -> bool {
    let (first, last) = span();
    unix >= first && unix <= last
}

/// Orion relative to the Moon's centre, ICRF km, at `unix` clamped to the span.
pub fn moon_relative_icrf_km(unix: f64) -> Option<[f64; 3]> {
    let samples = samples();
    let (first, last) = (samples.first()?, samples.last()?);
    let unix = unix.clamp(first.unix, last.unix);
    let index = samples.partition_point(|sample| sample.unix <= unix).clamp(1, samples.len() - 1);
    let (a, b) = (samples[index - 1], samples[index]);
    let h = b.unix - a.unix;
    if h <= 0.0 {
        return Some(a.position);
    }
    let s = (unix - a.unix) / h;
    let (s2, s3) = (s * s, s * s * s);
    let (h00, h10, h01, h11) = (2.0 * s3 - 3.0 * s2 + 1.0, s3 - 2.0 * s2 + s, -2.0 * s3 + 3.0 * s2, s3 - s2);
    Some([0, 1, 2].map(|c| h00 * a.position[c] + h10 * h * a.velocity[c] + h01 * b.position[c] + h11 * h * b.velocity[c]))
}

/// Orion's place in the renderer's scene (Earth-fixed, longitude-mirrored,
/// Earth radius `scene_earth_radius`) at `unix`, with the Moon and frame of
/// `celestial` (computed for the same moment, to the second).
pub fn scene_position(celestial: &CelestialState, unix: f64, scene_earth_radius: f64) -> Option<[f64; 3]> {
    let relative = moon_relative_icrf_km(unix)?;
    let m = celestial.eqj_to_world;
    let relative_world = [0, 1, 2].map(|row| (0..3).map(|c| f64::from(m[row][c]) * relative[c]).sum::<f64>());
    let moon_km = f64::from(celestial.moon_distance_earth_radii) * EARTH_EQUATORIAL_RADIUS_KM;
    let world_km = [0, 1, 2].map(|c| f64::from(celestial.moon_direction[c]) * moon_km + relative_world[c]);
    let scale = scene_earth_radius / EARTH_EQUATORIAL_RADIUS_KM;
    Some([world_km[0] * scale, -world_km[1] * scale, world_km[2] * scale])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trajectory_loads_and_spans_the_mission() {
        let samples = samples();
        assert_eq!(samples.len(), 2567);
        let (first, last) = span();
        assert_eq!(first, 1_775_095_200.0); // 2026-04-02 02:00 UTC
        assert_eq!(last, 1_775_865_000.0); // 2026-04-10 23:50 UTC
        assert!(covers(EARTHSET_UNIX as f64));
        assert!(!covers(first - 1.0));
    }

    #[test]
    fn closest_approach_is_8282_km_from_the_moon_centre() {
        let distance = |unix: f64| {
            let p = moon_relative_icrf_km(unix).unwrap();
            (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt()
        };
        let closest = 1_775_516_400.0; // 2026-04-06 23:00 UTC
        assert!((distance(closest) - 8282.1).abs() < 0.5, "{}", distance(closest));
        assert!(distance(closest - 600.0) > distance(closest));
        assert!(distance(closest + 600.0) > distance(closest));
        // Halfway between samples the cubic stays on the curve (Horizons:
        // 8 282 km at the sample, ~8.3e3 km a few minutes either side).
        assert!((distance(closest + 150.0) - 8282.0).abs() < 20.0);
    }

    #[test]
    fn interpolation_reproduces_samples() {
        let samples = samples();
        for sample in [samples[0], samples[1000], samples[samples.len() - 1]] {
            let p = moon_relative_icrf_km(sample.unix).unwrap();
            for c in 0..3 {
                assert!((p[c] - sample.position[c]).abs() < 1.0e-6);
            }
        }
    }

    #[test]
    fn astronomy_engine_moon_matches_horizons_at_closest_approach() {
        // Horizons geocentric Moon (Orion geocentric minus Orion
        // Moon-centred), ICRF km, 2026-04-06 23:00 UTC.
        let horizons = [-129_334.663, -335_970.199, -185_272.405];
        let state = crate::astronomy::celestial_state(1_775_516_400).unwrap();
        let km = f64::from(state.moon_distance_earth_radii) * EARTH_EQUATORIAL_RADIUS_KM;
        let world = state.moon_direction.map(|v| f64::from(v) * km);
        let m = state.eqj_to_world;
        // J2000 = transpose(eqj_to_world) * world.
        let j2000 = [0, 1, 2].map(|c| (0..3).map(|row| f64::from(m[row][c]) * world[row]).sum::<f64>());
        let error = ((j2000[0] - horizons[0]).powi(2) + (j2000[1] - horizons[1]).powi(2) + (j2000[2] - horizons[2]).powi(2)).sqrt();
        // Light time (1.3 s at ~1 km/s) and the engine's lunar theory:
        // tens of km at most, against 8 282 km to Orion.
        assert!(error < 60.0, "Moon differs from Horizons by {error} km");
    }

    #[test]
    fn orion_is_on_the_far_side_at_earthset() {
        let state = crate::astronomy::celestial_state(EARTHSET_UNIX).unwrap();
        let orion = scene_position(&state, EARTHSET_UNIX as f64, 1.0).unwrap();
        let moon = state.moon_direction;
        let moon_scene = [moon[0], -moon[1], moon[2]].map(f64::from);
        let distance = f64::from(state.moon_distance_earth_radii);
        let to_orion = [0, 1, 2].map(|c| orion[c] - moon_scene[c] * distance);
        // Beyond the Moon as seen from Earth: Orion's offset points away
        // from the Earth (Earth sinks behind the limb).
        let away = (0..3).map(|c| to_orion[c] * moon_scene[c]).sum::<f64>();
        assert!(away > 0.0, "{away}");
        let orion_distance = (orion[0] * orion[0] + orion[1] * orion[1] + orion[2] * orion[2]).sqrt();
        assert!(orion_distance > distance, "{orion_distance} vs {distance}");
    }
}

