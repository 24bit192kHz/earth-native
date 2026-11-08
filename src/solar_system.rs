//! Where any body is and how it is turned, for any instant: the planets
//! and the Moon from `CelestialState` (Astronomy Engine), Pluto and
//! Jupiter's four big moons likewise, every other moon and the small
//! bodies from the Horizons ephemeris file (ephemeris.rs, or JPL's mean
//! elements without it), and every body's orientation from the IAU models
//! (pck.rs). All positions are geocentric km in the asset frame (Earth-
//! fixed, unmirrored), as `CelestialState::body_positions_km`.

use crate::astronomy::{CelestialState, EARTH_EQUATORIAL_RADIUS_KM};
use crate::body::{Body, ElementFrame, MeanElements};

type V = [f64; 3];

/// One body as the scene needs it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyState {
    /// Centre, km from the Earth's, asset frame.
    pub position_km: V,
    /// Unit direction from the body to the Sun, asset frame.
    pub sun_direction: [f32; 3],
    pub sun_distance_earth_radii: f32,
    /// Rows: the body's +X (prime meridian), +Y and +Z (north) axes in the
    /// asset frame (`fixed = M * asset`).
    pub world_to_fixed: [[f32; 3]; 3],
    /// From an exact source (Astronomy Engine, or the ephemeris file inside
    /// its window); false: extrapolated or mean elements.
    pub exact: bool,
}

/// J2000 (ICRF) vector to the asset frame.
pub fn j2000_to_asset(celestial: &CelestialState, j: V) -> V {
    let m = celestial.eqj_to_world;
    [0, 1, 2].map(|row| (0..3).map(|c| f64::from(m[row][c]) * j[c]).sum())
}

fn asset_to_j2000(celestial: &CelestialState, a: V) -> V {
    let m = celestial.eqj_to_world;
    [0, 1, 2].map(|c| (0..3).map(|row| f64::from(m[row][c]) * a[row]).sum())
}

fn add(a: V, b: V) -> V {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn length(a: V) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}

fn unit(a: V) -> V {
    let l = length(a);
    if l > 0.0 { a.map(|c| c / l) } else { [0.0, 0.0, 1.0] }
}

fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

const J2000_JD: f64 = 2_451_545.0;
const OBLIQUITY_J2000: f64 = 23.439_291_1;

/// JPL mean elements to a parent-centred J2000 vector (km). Approximate:
/// the published periods are rounded and the resonances are left out, so
/// close moons drift by tens of degrees over decades.
fn mean_element_position(elements: &MeanElements, parent: Body, tt_days: f64) -> V {
    let t = tt_days + J2000_JD - elements.epoch_jd;
    let n = 360.0 / elements.period_days;
    let w = elements.w_deg + elements.apsis_period_years.map_or(0.0, |p| 360.0 * t / (p * 365.25));
    let node = elements.node_deg - elements.node_period_years.map_or(0.0, |p| 360.0 * t / (p * 365.25));
    let m = (elements.m_deg + n * t).to_radians();
    let e = elements.e.clamp(0.0, 0.99);
    let mut eccentric = m;
    for _ in 0..30 {
        let delta = (eccentric - e * eccentric.sin() - m) / (1.0 - e * eccentric.cos());
        eccentric -= delta;
        if delta.abs() < 1e-13 {
            break;
        }
    }
    let x = elements.a_km * (eccentric.cos() - e);
    let y = elements.a_km * (1.0 - e * e).sqrt() * eccentric.sin();
    let rz = |v: V, angle: f64| {
        let (s, c) = angle.to_radians().sin_cos();
        [c * v[0] - s * v[1], s * v[0] + c * v[1], v[2]]
    };
    let rx = |v: V, angle: f64| {
        let (s, c) = angle.to_radians().sin_cos();
        [v[0], c * v[1] - s * v[2], s * v[1] + c * v[2]]
    };
    let in_plane = rz(rx(rz([x, y, 0.0], w), elements.i_deg), node);
    match elements.frame {
        ElementFrame::Ecliptic => rx(in_plane, OBLIQUITY_J2000),
        ElementFrame::Laplace(ra, dec) => rz(rx(in_plane, 90.0 - dec), ra + 90.0),
        ElementFrame::Equatorial => {
            let (ra, dec) = crate::pck::orientation(parent.naif(), elements.epoch_jd - J2000_JD)
                .map_or((0.0, 90.0), |(a, d, _)| (a.to_degrees(), d.to_degrees()));
            rz(rx(in_plane, 90.0 - dec), ra + 90.0)
        }
    }
}

/// A body's centre, geocentric km in the asset frame, and whether it is
/// exact (see `BodyState::exact`); None for a body with no orbit known.
pub fn position_km(celestial: &CelestialState, body: Body) -> Option<(V, bool)> {
    let index = body.index();
    if index < Body::PLANETARY {
        return Some((celestial.body_positions_km[index], true));
    }
    if body == Body::Sun {
        return Some((celestial.sun_position_km, true));
    }
    if body == Body::Pluto {
        return Some((celestial.pluto_position_km, true));
    }
    let naif = body.naif();
    if (501..=504).contains(&naif) {
        let jupiter = celestial.body_positions_km[Body::Jupiter.index()];
        let offset = celestial.jupiter_moons_j2000_km[(naif - 501) as usize];
        return Some((add(jupiter, j2000_to_asset(celestial, offset)), true));
    }
    if let Some(fix) = crate::ephemeris::installed().and_then(|file| file.fix(naif, celestial.tt_days + J2000_JD)) {
        let centre = match fix.centre {
            10 => celestial.sun_position_km,
            // The Pluto-Charon barycentre: Charon's share of the pair's
            // mass (GM 105.88 of 975.49 km^3/s^2, DE440 / PLU060) along
            // Pluto-Charon.
            9 => {
                let pluto = celestial.pluto_position_km;
                let charon = Body::parse("charon").and_then(|charon| position_km(celestial, charon)).map_or(pluto, |p| p.0);
                add(pluto, sub(charon, pluto).map(|c| c * (105.879_988_860_188_1 / 975.493_806_621_893_5)))
            }
            centre => position_km(celestial, Body::from_naif(centre)?)?.0,
        };
        return Some((add(centre, j2000_to_asset(celestial, fix.position_km)), fix.exact));
    }
    let parent = body.parent()?;
    let elements = body.info().elements.as_ref()?;
    let (parent_position, _) = position_km(celestial, parent)?;
    let offset = mean_element_position(elements, parent, celestial.tt_days);
    Some((add(parent_position, j2000_to_asset(celestial, offset)), false))
}

/// The body's axes in the asset frame: the IAU model where there is one;
/// else a moon is taken as locked to its planet (prime meridian facing it,
/// pole along the planet's) and a small body as upright on the ecliptic.
pub fn world_to_fixed(celestial: &CelestialState, body: Body, position: V) -> [[f32; 3]; 3] {
    let index = body.index();
    if index < Body::PLANETARY {
        return celestial.body_world_to_fixed[index];
    }
    let rows: [V; 3] = if let Some(m) = crate::pck::j2000_to_fixed(body.naif(), celestial.tt_days) {
        m.map(|row| j2000_to_asset(celestial, row))
    } else if let Some(parent) = body.parent() {
        let parent_pole = world_to_fixed(celestial, parent, [0.0; 3])[2].map(f64::from);
        let parent_position = position_km(celestial, parent).map_or([0.0; 3], |p| p.0);
        let to_parent = sub(parent_position, position);
        let z = unit(parent_pole);
        let along = unit(sub(to_parent, z.map(|c| c * (to_parent[0] * z[0] + to_parent[1] * z[1] + to_parent[2] * z[2]))));
        [along, cross(z, along), z]
    } else {
        let (s, c) = OBLIQUITY_J2000.to_radians().sin_cos();
        let z = unit(j2000_to_asset(celestial, [0.0, -s, c]));
        let x = unit(cross(j2000_to_asset(celestial, [0.0, 0.0, 1.0]), z));
        [x, cross(z, x), z]
    };
    rows.map(|row| row.map(|c| c as f32))
}

/// Everything about `body` the scene needs, or None if its orbit is unknown.
pub fn state(celestial: &CelestialState, body: Body) -> Option<BodyState> {
    let index = body.index();
    if index < Body::PLANETARY {
        return Some(BodyState {
            position_km: celestial.body_positions_km[index],
            sun_direction: celestial.body_sun_directions[index],
            sun_distance_earth_radii: celestial.body_sun_distances_earth_radii[index],
            world_to_fixed: celestial.body_world_to_fixed[index],
            exact: true,
        });
    }
    let (position, exact) = position_km(celestial, body)?;
    let to_sun = sub(celestial.sun_position_km, position);
    let distance = length(to_sun);
    let sun_direction = if body == Body::Sun { [0.0, 0.0, 1.0] } else { unit(to_sun) };
    Some(BodyState {
        position_km: position,
        sun_direction: sun_direction.map(|c| c as f32),
        sun_distance_earth_radii: (distance / EARTH_EQUATORIAL_RADIUS_KM) as f32,
        world_to_fixed: world_to_fixed(celestial, body, position),
        exact,
    })
}

/// A body's centre in J2000 axes (km from the Earth's).
pub fn j2000_km(celestial: &CelestialState, body: Body) -> Option<V> {
    position_km(celestial, body).map(|(p, _)| asset_to_j2000(celestial, p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_moons_follow_their_planets() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        // Io within its orbit's radius of Jupiter; Titan of Saturn.
        let io = Body::parse("io").unwrap();
        let (io_position, exact) = position_km(&celestial, io).unwrap();
        assert!(exact);
        let from_jupiter = length(sub(io_position, celestial.body_positions_km[Body::Jupiter.index()]));
        assert!((from_jupiter - 421_700.0).abs() < 5_000.0, "{from_jupiter}");
        let titan = Body::parse("titan").unwrap();
        let (titan_position, _) = position_km(&celestial, titan).unwrap();
        let from_saturn = length(sub(titan_position, celestial.body_positions_km[Body::Saturn.index()]));
        // Mean elements (no file in tests) still put it on its orbit.
        assert!((from_saturn - 1_221_870.0).abs() < 80_000.0, "{from_saturn}");
        // Pluto 30+ AU away.
        let pluto = state(&celestial, Body::Pluto).unwrap();
        assert!(length(pluto.position_km) / crate::astronomy::ASTRONOMICAL_UNIT_KM > 30.0);
    }

    #[test]
    fn rotation_models_come_from_the_kernel() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        let europa = Body::parse("europa").unwrap();
        let s = state(&celestial, europa).unwrap();
        // Europa is locked: its prime meridian (+X) faces Jupiter within a
        // degree or two (the IAU model's W is set so).
        let to_jupiter = unit(sub(celestial.body_positions_km[Body::Jupiter.index()], s.position_km));
        let x = s.world_to_fixed[0].map(f64::from);
        let facing = x[0] * to_jupiter[0] + x[1] * to_jupiter[1] + x[2] * to_jupiter[2];
        assert!(facing > 2f64.to_radians().cos(), "{}", facing.acos().to_degrees());
    }
}
