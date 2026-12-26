//! The view the ISS has, at every other world: a camera in a low circular
//! orbit, looking ahead along its path with the horizon near the top.
//!
//! The station flies at 6.6 % of the Earth's radius, 51.6 degrees to its
//! equator. The same shares of any other world's radius give the same
//! horizon and the same view, whether that is 4 000 km above Saturn's clouds,
//! inside its rings (where Cassini ended), or 224 km over Mars. Titan's air,
//! coarser maps and the small rubble moons keep it higher (`height_radii`).
//! The speed is the one gravity gives an orbit there: once round Jupiter
//! takes 3.5 hours.

use std::f64::consts::PI;
use std::sync::OnceLock;

use super::ground::Ground;
use super::space::*;
use super::travel::{feature_place, planet_axes, radius_km, sun_direction_j2000, surface_km};
use crate::astronomy::CelestialState;
use crate::body::Body;

/// Height over radius: the ISS's 420 km, for most.
fn height_radii(body: Body) -> f64 {
    let radius = radius_km(body);
    match body.name() {
        // Its haze stands hundreds of km high, and drags: Cassini never came
        // under 880 km.
        "titan" => 1_000.0 / radius,
        // A few km across, no two hills alike in height.
        _ if radius < 120.0 => 0.4,
        // Mapped more coarsely: from the ISS's height they would be a blur.
        // (Jupiter's 27 km to a pixel: at 7 900 km, among Juno's heights.)
        "jupiter" => 0.11,
        "io" | "mimas" | "iapetus" => 0.1,
        "ariel" | "umbriel" | "titania" | "oberon" | "miranda" => 0.25,
        _ => 420.0 / 6_378.137,
    }
}

const INCLINATION: f64 = 51.64;

/// JPL's gravitational parameters (km^3/s^2) of the Sun, the planets and
/// what else has been weighed (NAIF, gm_de440.tpc).
const KERNEL: &str = include_str!("../../assets/gm_de440.tpc");

/// A body's gravitational parameter; for one never weighed that of its
/// ellipsoid at 1.5 g/cm^3, as ice and rubble have.
fn gravity(body: Body) -> f64 {
    static KNOWN: OnceLock<std::collections::HashMap<String, Vec<f64>>> = OnceLock::new();
    let known = KNOWN.get_or_init(|| crate::pck::parse(KERNEL));
    let radii = body.info().radii_km;
    known.get(&format!("BODY{}_GM", body.naif())).and_then(|values| values.first().copied()).filter(|gm| *gm > 0.0)
        .unwrap_or(6.674_3e-20 * 1.5e12 * 4.0 / 3.0 * PI * radii[0] * radii[1] * radii[2])
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LowOrbit {
    pub body: Body,
    /// Unix time at `start`.
    epoch: f64,
    /// Where it was then, a unit vector from the body's centre (J2000).
    start: V,
    /// Its axis.
    normal: V,
    /// Radians a second.
    rate: f64,
}

/// What an orbit is chosen for, beside good light.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Wish {
    /// The direction the camera comes from the outside in (J2000).
    pub incoming: Option<V>,
    /// The place it should fly over, or over something better known near it
    /// (J2000 direction from the centre).
    pub over: Option<V>,
}

/// Something to see from an orbit, and how much rather one would see another.
struct Sight {
    at: At,
    after: f64,
}

enum At {
    /// A J2000 direction from the centre.
    Place(V),
    /// All the way round (radians).
    Latitude(f64),
}

impl At {
    /// How far from a direction it is (radians).
    fn off(&self, direction: V, pole: V) -> f64 {
        match *self {
            At::Place(at) => angle(direction, at),
            At::Latitude(latitude) => (dot(direction, pole).clamp(-1.0, 1.0).asin() - latitude).abs(),
        }
    }
}

/// The best-known places of a world. (The three outer giants have none that
/// a map shows; Saturn's sight is its rings over the horizon, which any
/// latitude but the equator's has.)
fn sights(celestial: &CelestialState, body: Body) -> Vec<Sight> {
    if matches!(body, Body::Saturn | Body::Uranus | Body::Neptune) {
        return Vec::new();
    }
    let ground = Ground::of(celestial, body);
    let known = crate::landmarks::best(body, 10).into_iter().take_while(|place| place.rank > 0).map(|place| Sight {
        at: if place.around { At::Latitude(place.lat.to_radians()) } else { At::Place(ground.direction_j2000(place.lat, place.lon)) },
        after: 0.3 * f64::from(place.rank - 1),
    }).collect::<Vec<_>>();
    if known.is_empty() { feature_place(celestial, body).map(|at| Sight { at: At::Place(at), after: 0.0 }).into_iter().collect() } else { known }
}

impl LowOrbit {
    /// An orbit that at `unix` is where the view is at its best: the Sun up
    /// by about 40 degrees and off to one side, so that the ground has both
    /// colour and shape, still climbing, over the place wished for (else one
    /// the world is known for), and not looking back at where one came from.
    pub fn new(celestial: &CelestialState, body: Body, unix: f64, wish: Wish) -> Self {
        let [x, y, pole] = planet_axes(celestial, body);
        let sun = (body != Body::Sun).then(|| sun_direction_j2000(celestial, body));
        let mut sights = sights(celestial, body);
        if let Some(over) = wish.over {
            for sight in &mut sights {
                sight.after += (sight.at.off(over, pole).to_degrees() / 20.0).powi(2);
            }
            sights.push(Sight { at: At::Place(over), after: 2.0 });
        }
        let tilt = INCLINATION.to_radians();
        let mut best = (f64::MAX, pole, x);
        const STEPS: usize = 90;
        for node in 0..STEPS {
            let node = 2.0 * PI * node as f64 / STEPS as f64;
            let normal = unit(add(scale(pole, tilt.cos()), scale(add(scale(x, node.cos()), scale(y, node.sin())), tilt.sin())));
            let first = square_to(normal);
            for phase in 0..STEPS {
                let place = Turn::about(normal, 2.0 * PI * phase as f64 / STEPS as f64).apply(first);
                let ahead = cross(normal, place);
                let mut cost = 0.0;
                if let Some(sun) = sun {
                    let height = dot(place, sun).clamp(-1.0, 1.0).asin().to_degrees();
                    cost += ((height - 40.0) / 14.0).powi(2) + ((dot(ahead, sun) - 0.3) / 0.45).powi(2);
                }
                if let Some(incoming) = wish.incoming {
                    cost += ((-dot(ahead, incoming) - 0.2).max(0.0) / 0.3).powi(2);
                }
                // What the middle of the view shows is ~8 degrees ahead.
                let seen = add(scale(place, 8f64.to_radians().cos()), scale(ahead, 8f64.to_radians().sin()));
                cost += sights.iter().map(|sight| {
                    let off = sight.at.off(seen, pole);
                    (off.to_degrees() / 10.0).powi(2).min(8.0) + sight.after
                }).fold(f64::MAX, f64::min).min(10.0);
                if cost < best.0 {
                    best = (cost, normal, place);
                }
            }
        }
        let (_, normal, start) = best;
        let radius = radius_km(body) * (1.0 + height_radii(body));
        Self { body, epoch: unix, start, normal, rate: (gravity(body) / radius.powi(3)).sqrt() }
    }

    /// Where it is at `unix` (km from the body's centre) and the direction it
    /// flies in, J2000.
    pub fn at(&self, celestial: &CelestialState, unix: f64) -> (V, V) {
        let place = Turn::about(self.normal, (self.rate * (unix - self.epoch)) % (2.0 * PI)).apply(self.start);
        (scale(place, surface_km(celestial, self.body, place) + self.height_km()), cross(self.normal, place))
    }

    pub fn height_km(&self) -> f64 {
        height_radii(self.body) * radius_km(self.body)
    }

    /// Km/s against the stars.
    pub fn speed_km_s(&self) -> f64 {
        self.rate * (radius_km(self.body) + self.height_km())
    }

    pub fn period_s(&self) -> f64 {
        2.0 * PI / self.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbits_take_as_long_as_gravity_says() {
        let celestial = crate::astronomy::celestial_state(1_798_305_000).unwrap();
        let orbit = |name: &str| LowOrbit::new(&celestial, Body::parse(name).unwrap(), 0.0, Wish::default());
        // The ISS: 92.8 minutes, 7.66 km/s.
        let earth = orbit("earth");
        assert!((earth.period_s() / 60.0 - 92.8).abs() < 0.4, "{}", earth.period_s() / 60.0);
        assert!((earth.speed_km_s() - 7.66).abs() < 0.02);
        // Jupiter: 40 km/s at 7 864 km; the Moon a little under two hours.
        let jupiter = orbit("jupiter");
        assert!((jupiter.height_km() - 7_864.0).abs() < 2.0 && (jupiter.speed_km_s() - 39.95).abs() < 0.1, "{}", jupiter.speed_km_s());
        assert!((orbit("moon").period_s() / 60.0 - 119.2).abs() < 1.0, "{}", orbit("moon").period_s() / 60.0);
        // Never weighed, but it has one.
        assert!((1.0e3..1.0e5).contains(&orbit("himalia").period_s()));
    }

    #[test]
    fn every_low_orbit_is_over_lit_ground_and_clear_of_it() {
        let unix = 1_798_305_000;
        let celestial = crate::astronomy::celestial_state(unix).unwrap();
        for body in Body::tour().iter().copied().filter(|body| crate::solar_system::position_km(&celestial, *body).is_some()) {
            let orbit = LowOrbit::new(&celestial, body, unix as f64, Wish::default());
            let (offset, ahead) = orbit.at(&celestial, unix as f64);
            let height = dot(unit(offset), sun_direction_j2000(&celestial, body)).asin().to_degrees();
            assert!((8.0..70.0).contains(&height), "{}: the Sun at {height:.0} degrees", body.name());
            assert!(dot(unit(offset), ahead).abs() < 1.0e-9);
            // Half a turn later as high above the ground.
            for part in [0.0, 0.13, 0.25, 0.5] {
                let (offset, _) = orbit.at(&celestial, unix as f64 + part * orbit.period_s());
                let height = length(offset) - surface_km(&celestial, body, unit(offset));
                assert!((height / radius_km(body) - height_radii(body)).abs() < 1.0e-6);
            }
        }
    }

    #[test]
    fn an_orbit_goes_over_the_place_asked_for() {
        let unix = 1_798_305_000;
        let celestial = crate::astronomy::celestial_state(unix).unwrap();
        let sun = sun_direction_j2000(&celestial, Body::Mars);
        // Ground lit from 40 degrees up, 20 degrees from the equator.
        let [x, y, pole] = planet_axes(&celestial, Body::Mars);
        let over = (0..360).map(|i| f64::from(i).to_radians()).map(|a| unit(add(scale(pole, 0.35), add(scale(x, a.cos()), scale(y, a.sin())))))
            .min_by(|a, b| (dot(*a, sun) - 0.64).abs().total_cmp(&(dot(*b, sun) - 0.64).abs())).unwrap();
        let orbit = LowOrbit::new(&celestial, Body::Mars, unix as f64, Wish { over: Some(over), incoming: None });
        let (offset, _) = orbit.at(&celestial, unix as f64);
        assert!(angle(unit(offset), over).to_degrees() < 32.0, "{}", angle(unit(offset), over).to_degrees());
    }
}
