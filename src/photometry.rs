//! How bright a whole body is as a point of light: the apparent V
//! magnitude JPL Horizons gives, from the same laws.
//!
//! The planets follow Mallama & Hilton (2018, "Computing apparent planetary
//! magnitudes for The Astronomical Almanac", Astronomy and Computing 25):
//! V(1, alpha) phase curves fitted to observations (Venus' clouds scatter
//! forward, Mercury's regolith darkens steeply), Saturn's with the rings'
//! opening and Uranus' with its pole's tilt. The moons follow their V(1,0)
//! (Horizons) and the airless lunar phase law (Allen), Titan a Lambert
//! sphere's (Horizons applies no phase term to most moons; real airless
//! surfaces do darken: Phobos at 38 degrees is a magnitude fainter than at
//! opposition), the Galilean moons, Pluto and Charon their measured linear
//! coefficients; the asteroids and dwarf planets the IAU H-G system.
//! V = V(1, alpha) + 5 log10(r Delta), r and Delta in AU.

use crate::body::{Body, Kind};

/// Mallama & Hilton (2018) V(1, alpha) for the planets and the Earth; the
/// Moon at +0.21 with Allen's lunar law. `ring_tilt` (Saturn: the rings'
/// opening to the observer, degrees) and `pole_latitude` (Uranus: the mean
/// of the sub-observer and sub-solar planetographic latitudes, degrees).
fn planet_v1(body: Body, alpha: f64, ring_tilt: f64, pole_latitude: f64) -> Option<f64> {
    let a = alpha;
    Some(match body {
        Body::Mercury => -0.613 + 6.3280e-2 * a - 1.6336e-3 * a.powi(2) + 3.3644e-5 * a.powi(3) - 3.4265e-7 * a.powi(4)
            + 1.6893e-9 * a.powi(5) - 3.0334e-12 * a.powi(6),
        Body::Venus if a < 163.7 => -4.384 - 1.044e-3 * a + 3.687e-4 * a.powi(2) - 2.814e-6 * a.powi(3) + 8.938e-9 * a.powi(4),
        Body::Venus => 236.05828 - 2.81914 * a + 8.39034e-3 * a.powi(2),
        Body::Earth => -3.99 - 1.060e-3 * a + 2.054e-4 * a.powi(2),
        Body::Mars if a <= 50.0 => -1.601 + 2.267e-2 * a - 1.302e-4 * a.powi(2),
        Body::Mars => -0.367 - 0.02573 * a + 3.445e-4 * a.powi(2),
        Body::Jupiter if a <= 12.0 => -9.395 - 3.7e-4 * a + 6.16e-4 * a.powi(2),
        Body::Jupiter => {
            let x = a / 180.0;
            -9.428 - 2.5 * (1.0 - 1.507 * x - 0.363 * x.powi(2) - 0.062 * x.powi(3) + 2.809 * x.powi(4) - 1.876 * x.powi(5)).max(1.0e-6).log10()
        }
        Body::Saturn if a <= 6.5 && ring_tilt.abs() <= 27.0 => {
            let s = ring_tilt.abs().to_radians().sin();
            -8.914 - 1.825 * s + 0.026 * a - 0.378 * s * (-2.25 * a).exp()
        }
        // Beyond the fit (Saturn seen from elsewhere): the globe alone.
        Body::Saturn => -8.95 - 3.7e-4 * a + 6.16e-4 * a.powi(2),
        Body::Uranus => -7.110 - 8.4e-4 * pole_latitude.abs() + 6.587e-3 * a + 1.045e-4 * a.powi(2),
        Body::Neptune => -7.00 + 7.944e-3 * a + 9.617e-5 * a.powi(2),
        Body::Moon => 0.21 + lunar_law(a),
        _ => return None,
    })
}

/// Allen's lunar phase law (magnitudes fainter than full): the airless
/// moons' opposition surge and darkening.
pub fn lunar_law(alpha: f64) -> f64 {
    0.026 * alpha + 4.0e-9 * alpha.powi(4)
}

/// A Lambert sphere's phase law in magnitudes.
fn lambert_law(alpha: f64) -> f64 {
    let a = alpha.to_radians();
    let law = (a.sin() + (std::f64::consts::PI - a) * a.cos()) / std::f64::consts::PI;
    -2.5 * law.max(1.0e-9).log10()
}

/// The IAU H-G phase function (Bowell et al. 1989), magnitudes.
pub fn hg_law(alpha: f64, g: f64) -> f64 {
    let t = (alpha.to_radians() / 2.0).tan();
    let phi1 = (-3.33 * t.powf(0.63)).exp();
    let phi2 = (-1.87 * t.powf(1.22)).exp();
    -2.5 * ((1.0 - g) * phi1 + g * phi2).max(1.0e-9).log10()
}

/// Linear phase coefficients (magnitudes per degree) where they are
/// measured, as Horizons uses them: the Galilean moons (to 12 degrees,
/// beyond which the lunar law's growth is added), and Pluto and Charon
/// (V(1,0) -1.01 and 0.84; Buie et al. 1997, fitted to Horizons within
/// 0.01).
fn linear_phase(body: Body) -> Option<(f64, Option<f64>)> {
    Some(match body.name() {
        "io" => (0.0354, None),
        "europa" => (0.0180, None),
        "ganymede" => (0.0253, None),
        "callisto" => (0.0490, None),
        "pluto" => (0.041, Some(-1.01)),
        "charon" => (0.038, Some(0.84)),
        _ => return None,
    })
}

/// V(1, alpha) for any body, or None where no magnitude law is known (then
/// the caller uses its albedo and size).
pub fn v1(body: Body, alpha: f64, ring_tilt: f64, pole_latitude: f64) -> Option<f64> {
    if let Some(v) = planet_v1(body, alpha, ring_tilt, pole_latitude) {
        return Some(v);
    }
    if let Some((beta, v10)) = linear_phase(body) {
        let h = v10.or(body.info().v10)?;
        let linear = beta * alpha.min(12.0);
        return Some(h + linear + (lunar_law(alpha) - lunar_law(alpha.min(12.0))));
    }
    let h = body.info().v10?;
    Some(match body.kind() {
        Kind::Moon if body.name() == "titan" => h + lambert_law(alpha),
        Kind::Moon => h + lunar_law(alpha),
        Kind::DwarfPlanet | Kind::Asteroid => h + hg_law(alpha, 0.15),
        _ => return None,
    })
}

/// Apparent V magnitude at `r_au` from the Sun and `delta_au` from the
/// observer.
pub fn magnitude(body: Body, r_au: f64, delta_au: f64, alpha: f64, ring_tilt: f64, pole_latitude: f64) -> Option<f64> {
    v1(body, alpha, ring_tilt, pole_latitude).map(|v| v + 5.0 * (r_au * delta_au).log10())
}

/// A V magnitude as irradiance in sunlight-at-1-AU units (the Sun at
/// -26.74).
pub fn flux(magnitude: f64) -> f64 {
    10f64.powf(-0.4 * (magnitude + 26.74))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// JPL Horizons APmag (which uses the same laws), 2024-01-01 and
    /// 2024-03-02 00:00 UT: (body, APmag, phase, r, Delta).
    #[test]
    fn the_planets_match_horizons() {
        let rows = [
            (Body::Mercury, 0.508, 117.4013, 0.342463082893, 0.77754542055822),
            (Body::Mercury, -1.727, 7.6600, 0.367386705671, 1.35397480061039),
            (Body::Venus, -4.039, 56.1348, 0.720452810377, 1.18190732715254),
            (Body::Venus, -3.892, 33.9032, 0.727617169150, 1.50809262652727),
            (Body::Mars, 1.418, 8.4221, 1.480677649313, 2.42380675354670),
            (Body::Mars, 1.208, 19.3743, 1.412692753887, 2.20596785966463),
            (Body::Jupiter, -2.589, 10.2482, 4.984892933682, 4.48150367162417),
            (Body::Jupiter, -2.173, 9.8487, 4.997410154978, 5.42537380195626),
            (Body::Neptune, 7.775, 1.8209, 29.90376049873, 30.1425626828419),
            (Body::Neptune, 7.825, 0.4938, 29.90221450714, 30.8587323385314),
        ];
        for (body, apmag, alpha, r, delta) in rows {
            let v = magnitude(body, r, delta, alpha, 0.0, 0.0).unwrap();
            // Mars leaves out its rotation and season terms (0.07).
            let tolerance = if body == Body::Mars { 0.08 } else { 0.02 };
            assert!((v - apmag).abs() < tolerance, "{}: {v} vs {apmag}", body.name());
        }
        // Saturn with its rings 11.2 degrees open; Uranus' pole 62.7 degrees.
        let saturn = magnitude(Body::Saturn, 9.737841934008, 10.2947006895469, 4.6407, 11.233422, 0.0).unwrap();
        assert!((saturn - 0.955).abs() < 0.12, "{saturn}");
        let uranus = magnitude(Body::Uranus, 19.61344308842, 18.9754148355181, 2.2174, 0.0, (61.667973 + 63.746867) / 2.0).unwrap();
        assert!((uranus - 5.691).abs() < 0.03, "{uranus}");
    }

    #[test]
    fn the_phase_laws_start_at_zero_and_darken() {
        for law in [lunar_law, lambert_law, |a| hg_law(a, 0.15)] {
            assert!(law(0.0).abs() < 1e-9);
            assert!(law(30.0) > law(10.0));
        }
        assert!(flux(-26.74) == 1.0);
    }
}
