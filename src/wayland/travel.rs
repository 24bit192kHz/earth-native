//! The solar system around the camera: where every body is for a camera
//! anywhere, the bodies in view that the body pass does not draw, and the
//! flight from one body to another when the body is switched.
//!
//! Flights are laid out in the J2000 frame (geocentric km), which does not
//! turn with the Earth: the drawn scene is Earth-fixed, so a distant planet
//! sweeps 44 000 km a second through it. Each frame the camera is turned
//! back into the scene frame with that second's rotation, so the stars stay
//! put while it travels, as they would.

use std::f64::consts::PI;
use std::time::Instant;

use super::{moon_orbit_camera, NativeApp, ViewMode, MOON_SCENE_RADIUS};
use crate::astronomy::{CelestialState, ASTRONOMICAL_UNIT_KM};
use crate::body::Body;
use crate::camera::{CameraPose, Vec3, SCENE_EARTH_RADIUS};
use crate::vulkan::{BodyPoint, Companion, DrawnBody, MAX_BODY_POINTS};

type V = [f64; 3];

fn add(a: V, b: V) -> V { [a[0] + b[0], a[1] + b[1], a[2] + b[2]] }
fn sub(a: V, b: V) -> V { [a[0] - b[0], a[1] - b[1], a[2] - b[2]] }
fn scale(a: V, k: f64) -> V { [a[0] * k, a[1] * k, a[2] * k] }
fn dot(a: V, b: V) -> f64 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
fn cross(a: V, b: V) -> V { [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]] }
fn length(a: V) -> f64 { dot(a, a).sqrt() }
fn unit(a: V) -> V { let l = length(a); if l > 0.0 { scale(a, 1.0 / l) } else { [1.0, 0.0, 0.0] } }
fn vec3(v: V) -> Vec3 { Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32) }
fn v(v: Vec3) -> V { [f64::from(v.x), f64::from(v.y), f64::from(v.z)] }

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn smootherstep(x: f64) -> f64 {
    let t = x.clamp(0.0, 1.0);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Spherical interpolation of unit vectors.
fn slerp(a: V, b: V, t: f64) -> V {
    let cosine = dot(a, b).clamp(-1.0, 1.0);
    let angle = cosine.acos();
    if angle < 1.0e-6 {
        return b;
    }
    let axis = if angle > PI - 1.0e-3 {
        let reference = if a[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
        unit(cross(a, reference))
    } else {
        unit(cross(a, b))
    };
    let theta = angle * t;
    // Rodrigues' rotation of a about the axis.
    add(add(scale(a, theta.cos()), scale(cross(axis, a), theta.sin())), scale(axis, dot(axis, a) * (1.0 - theta.cos())))
}

/// J2000 (geocentric, unmirrored) to the renderer's scene frame: Earth-
/// fixed, longitude-mirrored (Y negated).
pub(super) fn j2000_to_scene(celestial: &CelestialState, j: V) -> V {
    let m = celestial.eqj_to_world;
    let w = [0, 1, 2].map(|row| (0..3).map(|c| f64::from(m[row][c]) * j[c]).sum::<f64>());
    [w[0], -w[1], w[2]]
}

pub(super) fn scene_to_j2000(celestial: &CelestialState, s: V) -> V {
    let a = [s[0], -s[1], s[2]];
    let m = celestial.eqj_to_world;
    [0, 1, 2].map(|c| (0..3).map(|row| f64::from(m[row][c]) * a[row]).sum::<f64>())
}

fn asset_to_j2000(celestial: &CelestialState, a: V) -> V {
    let m = celestial.eqj_to_world;
    [0, 1, 2].map(|c| (0..3).map(|row| f64::from(m[row][c]) * a[row]).sum::<f64>())
}

/// A body's centre, km from the Earth's, J2000 axes (solar_system.rs).
/// A body with no known orbit (a small body without the ephemeris file)
/// is placed at the Earth's centre; `fly_to_body` refuses it first.
pub(super) fn body_j2000_km(celestial: &CelestialState, body: Body) -> V {
    crate::solar_system::j2000_km(celestial, body).unwrap_or([0.0; 3])
}

fn sun_j2000_km(celestial: &CelestialState) -> V {
    asset_to_j2000(celestial, celestial.sun_position_km)
}

fn radius_km(body: Body) -> f64 {
    body.equatorial_radius_km()
}

/// The body pass draws the Earth's scene for the Moon (it is traced there).
fn drawn_for(body: Body) -> Body {
    if body == Body::Moon { Body::Earth } else { body }
}

/// The camera's place (J2000 km from the Earth's centre) for a scene-frame
/// position around the drawn body (scene units: its radius is 0.78).
pub(super) fn camera_j2000_km(celestial: &CelestialState, drawn: Body, scene_position: Vec3) -> V {
    let per_unit = radius_km(drawn) / f64::from(SCENE_EARTH_RADIUS);
    add(body_j2000_km(celestial, drawn), scale(scene_to_j2000(celestial, v(scene_position)), per_unit))
}

/// The faintest body listed as a point of light (V magnitude): below the
/// catalogue's faintest stars (Hipparcos, ~9) no exposure shows it.
const FAINTEST_MAGNITUDE: f64 = 9.5;

/// The bodies in view that the body pass does not draw, as the camera at
/// `camera` (J2000 km) sees them: every body with a known orbit (planets,
/// moons, dwarf planets, asteroids; away from the Earth the Earth and the
/// Moon too), as bright as its geometric albedo and a Lambert sphere's
/// phase law make it, in sunlight-at-1-AU units. The Sun is drawn by the
/// star pass itself.
///
/// The drawn body itself is listed too while it is under a pixel across
/// (`pixel_angle`, radians): the body pass's sphere then falls between pixel
/// centres and would blink in and out; once resolved it draws over its point.
///
/// Only bodies within `view` (scene-frame forward, cosine of the half
/// diagonal plus a margin), brighter than magnitude 9.5 or wider than half
/// a pixel, are listed, brightest first: the star pass tests each one at
/// every pixel, so the frame does not pay for the ones out of sight.
pub(super) fn body_points(celestial: &CelestialState, drawn: Body, camera: V, pixel_angle: f64, view: (V, f64)) -> ([BodyPoint; MAX_BODY_POINTS], u32) {
    let in_view = |direction_scene: V, radius: f64| dot(direction_scene, view.0) >= (view.1.clamp(-1.0, 1.0).acos() + radius + 0.02).min(PI).cos();
    let sun = sun_j2000_km(celestial);
    let faintest_flux = 10f64.powf(-0.4 * (FAINTEST_MAGNITUDE + 26.74));
    let mut found: Vec<(f64, BodyPoint)> = Vec::new();
    for body in Body::all() {
        if body == Body::Sun || (drawn == Body::Earth && body == Body::Moon) {
            continue;
        }
        let Some(centre) = crate::solar_system::j2000_km(celestial, body) else { continue };
        let offset = sub(centre, camera);
        let distance = length(offset);
        let radius = radius_km(body);
        if distance <= radius * 1.01 || (body == drawn && radius / distance > pixel_angle) {
            continue;
        }
        let angular_radius = (radius / distance).asin();
        let direction = scale(offset, 1.0 / distance);
        let to_sun = sub(sun, centre);
        let sun_distance = length(to_sun);
        let sun_direction = scale(to_sun, 1.0 / sun_distance);
        let sun_au = sun_distance / ASTRONOMICAL_UNIT_KM;
        let phase = dot(sun_direction, scale(direction, -1.0)).clamp(-1.0, 1.0).acos();
        let phase_law = (phase.sin() + (PI - phase) * phase.cos()) / PI;
        let albedo = f64::from(body.geometric_albedo());
        // As Horizons gives it (photometry.rs: the planets' fitted phase
        // curves, the moons' V(1,0), the small bodies' H-G); else from the
        // albedo and the mean cross-section (the volume-equivalent radius:
        // Haumea's 1161 x 852 x 513 km, 798) with a Lambert sphere's law.
        let flux = {
            let pole = || crate::solar_system::state(celestial, body).map(|state| unit(asset_to_j2000(celestial, state.world_to_fixed[2].map(f64::from))));
            let (ring_tilt, pole_latitude) = match body {
                Body::Saturn => (pole().map_or(0.0, |p| dot(p, scale(direction, -1.0)).clamp(-1.0, 1.0).asin().to_degrees()), 0.0),
                Body::Uranus => (0.0, pole().map_or(0.0, |p| {
                    let observer = dot(p, scale(direction, -1.0)).clamp(-1.0, 1.0).asin().to_degrees();
                    let solar = dot(p, sun_direction).clamp(-1.0, 1.0).asin().to_degrees();
                    (observer.abs() + solar.abs()) / 2.0
                })),
                _ => (0.0, 0.0),
            };
            match crate::photometry::magnitude(body, sun_au, distance / ASTRONOMICAL_UNIT_KM, phase.to_degrees(), ring_tilt, pole_latitude) {
                Some(magnitude) => crate::photometry::flux(magnitude),
                None => {
                    let r = body.info().radii_km;
                    let mean_radius = (r[0] * r[1] * r[2]).cbrt();
                    albedo * phase_law * (mean_radius / distance).powi(2) / (sun_au * sun_au)
                }
            }
        };
        if flux < faintest_flux && angular_radius < 0.5 * pixel_angle {
            continue;
        }
        let d = j2000_to_scene(celestial, direction);
        if !in_view(d, angular_radius) {
            continue;
        }
        let lambert = (1.5 * albedo).min(1.0) / (sun_au * sun_au);
        let colour = body.colour();
        let s = j2000_to_scene(celestial, sun_direction);
        let scene_distance = distance / (radius_km(drawn) / f64::from(SCENE_EARTH_RADIUS));
        // Discs first (each resolved body is drawn), then the points by
        // brightness: a flux is always far below 1 sunlight unit.
        let priority = if angular_radius > 0.5 * pixel_angle { 1.0 + angular_radius } else { flux };
        found.push((priority, BodyPoint {
            direction_radius: [d[0] as f32, d[1] as f32, d[2] as f32, angular_radius as f32],
            sun_direction: [s[0] as f32, s[1] as f32, s[2] as f32, scene_distance as f32],
            radiance_flux: [
                (f64::from(colour[0]) * lambert) as f32,
                (f64::from(colour[1]) * lambert) as f32,
                (f64::from(colour[2]) * lambert) as f32,
                flux as f32,
            ],
        }));
    }
    // Discs, then the brightest points, as many as the block holds.
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut points = [BodyPoint::default(); MAX_BODY_POINTS];
    let count = found.len().min(MAX_BODY_POINTS);
    for (slot, (_, point)) in found.into_iter().take(count).enumerate() {
        points[slot] = point;
    }
    (points, count as u32)
}

fn scene_axes(celestial: &CelestialState, body: Body) -> [[f32; 3]; 3] {
    // Rows in the asset frame; the scene reads the mirrored Y (as
    // vulkan.rs ShaderFrame does for the drawn body).
    let rows = crate::solar_system::state(celestial, body).map_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], |state| state.world_to_fixed);
    rows.map(|row| [row[0], -row[1], row[2]])
}

/// The drawn body's own parameters (earth.frag's generic path, ids 9 and
/// up) and the globe the star pass traces beside it (`Body::companion`),
/// for a camera at `camera` (J2000 km).
pub(super) fn scene_bodies(celestial: &CelestialState, drawn: Body, camera: V) -> (DrawnBody, Companion) {
    let info = drawn.info();
    let a = info.radii_km[0].max(info.radii_km[1]);
    // shape.w: Minnaert's k, -1 for McEwen's Lunar-Lambert, or -A on the
    // darkest terrain for the fitted icy law (look.y its A on the
    // brightest, colour.w its phase coefficient per degree).
    let (k, a_bright, phase_per_degree) = match info.photometry {
        crate::body::Photometry::Minnaert(k) => (k, 0.0, 0.0),
        crate::body::Photometry::LunarLambert => (-1.0, 0.0, 0.0),
        crate::body::Photometry::IcyLunarLambert { a_dark, a_bright, phase_per_degree, .. } => (-a_dark, a_bright, phase_per_degree),
    };
    // The planets' colour and level come from their reflectance per channel
    // (each with its own limb law), the rest from one albedo and a colour.
    let balanced = |body: Body| {
        let rgb = body.reflectance();
        let level = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
        (rgb.map(|c| c / level), level)
    };
    let limb = |body: Body| {
        let k = body.limb();
        [k[0], k[1], k[2], 0.0]
    };
    let (colour, albedo) = balanced(drawn);
    let mut params = DrawnBody {
        shape: [(info.radii_km[1].min(info.radii_km[0]) / a) as f32, (info.radii_km[2] / a) as f32, albedo, k],
        look: [0.0, a_bright, if drawn == Body::Sun { 1.0 } else { 0.0 }, 0.0],
        colour: [colour[0], colour[1], colour[2], phase_per_degree],
        haze: drawn.haze(),
        limb: limb(drawn),
        ..DrawnBody::default()
    };
    let per_unit = radius_km(drawn) / f64::from(SCENE_EARTH_RADIUS);
    let centre = body_j2000_km(celestial, drawn);
    let sun = sun_j2000_km(celestial);
    let to_sun = unit(sub(sun, centre));
    // Eclipsers: its planet, the planet's other big moons, or (for a
    // planet) its own big moons, when sunward of it and near enough the
    // Sun's line to shade it; the biggest shadows first.
    let mut shaders: Vec<(f64, [f32; 4])> = Vec::new();
    let candidates = Body::all().filter(|other| {
        *other != drawn
            && other.kind() != crate::body::Kind::Star
            && (Some(*other) == drawn.parent() || other.parent() == Some(drawn) || (other.parent().is_some() && other.parent() == drawn.parent()))
            && other.equatorial_radius_km() > 50.0
    });
    for other in candidates {
        let Some(position) = crate::solar_system::j2000_km(celestial, other) else { continue };
        let offset = sub(position, centre);
        let distance = length(offset);
        let along = dot(offset, to_sun);
        if along <= 0.0 {
            continue;
        }
        let miss = (distance * distance - along * along).max(0.0).sqrt();
        let reach = radius_km(drawn) + radius_km(other) + along * 0.0047; // + the Sun's half-width (0.27 deg at 1 AU)
        if miss > reach * 1.5 {
            continue;
        }
        let o = j2000_to_scene(celestial, scale(offset, 1.0 / per_unit));
        shaders.push((radius_km(other) / distance, [o[0] as f32, o[1] as f32, o[2] as f32, (radius_km(other) / per_unit) as f32]));
    }
    shaders.sort_by(|x, y| y.0.total_cmp(&x.0));
    for (slot, (_, occluder)) in shaders.into_iter().take(4).enumerate() {
        params.occluders[slot] = occluder;
    }
    // Planetshine: the planet's sunlit face lights the moon's night side
    // (and Charon's lights Pluto's: 0.03 % of its sunlight, as faint as
    // earthshine on the Moon relative to its day).
    let lamp = drawn.parent().or_else(|| (drawn == Body::Pluto).then(|| drawn.companion()).flatten());
    if let Some(parent) = lamp {
        let parent_centre = body_j2000_km(celestial, parent);
        let offset = sub(parent_centre, centre);
        let distance = length(offset);
        let parent_radius = radius_km(parent);
        if distance > parent_radius {
            let to_parent = scale(offset, 1.0 / distance);
            let parent_to_sun = unit(sub(sun, parent_centre));
            let sun_au = length(sub(sun, parent_centre)) / ASTRONOMICAL_UNIT_KM;
            let phase = dot(parent_to_sun, scale(to_parent, -1.0)).clamp(-1.0, 1.0).acos();
            let phase_law = (phase.sin() + (PI - phase) * phase.cos()) / PI;
            let irradiance = f64::from(parent.geometric_albedo()) * phase_law * (parent_radius / distance).powi(2) / (sun_au * sun_au);
            let d = j2000_to_scene(celestial, to_parent);
            let c = parent.colour();
            params.shine = [d[0] as f32, d[1] as f32, d[2] as f32, irradiance as f32];
            params.shine_colour = [c[0], c[1], c[2], (parent_radius / distance).asin() as f32];
        }
    }
    let mut companion = Companion::default();
    if let Some(other) = drawn.companion() {
        let other_info = other.info();
        let other_centre = body_j2000_km(celestial, other);
        let relative = j2000_to_scene(celestial, scale(sub(other_centre, camera), 1.0 / per_unit));
        let other_a = other_info.radii_km[0].max(other_info.radii_km[1]);
        let axes = scene_axes(celestial, other);
        let other_k = match other_info.photometry {
            crate::body::Photometry::Minnaert(k) => k,
            crate::body::Photometry::LunarLambert | crate::body::Photometry::IcyLunarLambert { .. } => -1.0,
        };
        let other_to_sun = sub(sun, other_centre);
        let sun_au = length(other_to_sun) / ASTRONOMICAL_UNIT_KM;
        let s = j2000_to_scene(celestial, unit(other_to_sun));
        let (c, other_albedo) = balanced(other);
        let flags = if other == Body::Saturn { 1.0 } else { 0.0 } + if other.kind() == crate::body::Kind::Planet { 2.0 } else { 0.0 };
        companion = Companion {
            centre_radius: [relative[0] as f32, relative[1] as f32, relative[2] as f32, (other_a / per_unit) as f32],
            axis_x: [axes[0][0], axes[0][1], axes[0][2], (other_info.radii_km[2] / other_a) as f32],
            axis_y: [axes[1][0], axes[1][1], axes[1][2], other_albedo],
            axis_z: [axes[2][0], axes[2][1], axes[2][2], other_k],
            sun: [s[0] as f32, s[1] as f32, s[2] as f32, (1.0 / (sun_au * sun_au)) as f32],
            colour: [c[0], c[1], c[2], flags],
            limb: limb(other),
        };
    }
    (params, companion)
}

/// How far from a body (in its radii) a flight ends: the whole disc within
/// a 16:9 view's height (half-height 14.7 degrees at the 50 degree lens);
/// Saturn with its rings (2.27 radii); the Moon where Artemis II passed
/// (8 282 km from its centre).
fn arrival_radii(body: Body) -> f64 {
    match body {
        Body::Saturn => 11.0,
        Body::Moon => 8_282.0 / 1_737.4,
        Body::Earth => 5.5,
        // The Sun from 3.5 million km (5 of its radii): 23 degrees across,
        // Parker Solar Probe's closest passes are at 9.9 radii.
        _ => 5.0,
    }
}

/// A planet's own axes in J2000 (pole up, x on its equator), fixed against
/// the stars: the frame its orbit camera turns in, so its bands run level
/// and its north is up, as in spacecraft portraits.
pub(super) fn planet_axes(celestial: &CelestialState, body: Body) -> [V; 3] {
    let pole_asset = crate::solar_system::state(celestial, body)
        .map_or([0.0, 0.0, 1.0], |state| state.world_to_fixed[2].map(f64::from));
    let z = unit(asset_to_j2000(celestial, pole_asset));
    let reference = if z[2].abs() < 0.99 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let x = unit(cross(reference, z));
    // Left-handed like the Earth's mirrored scene, so the same yaw drags the
    // surface the same way on screen (a right-handed y turned every
    // non-Earth body the opposite way to the Earth).
    let y = cross(x, z);
    [x, y, z]
}

fn to_local(axes: &[V; 3], j: V) -> V {
    [dot(axes[0], j), dot(axes[1], j), dot(axes[2], j)]
}

fn from_local(axes: &[V; 3], l: V) -> V {
    add(add(scale(axes[0], l[0]), scale(axes[1], l[1])), scale(axes[2], l[2]))
}

const TABLE_STEPS: usize = 600;

/// A flight from the camera's place to a body, fixed in J2000 when it starts
/// (in its seconds the planets move a few hundred km).
pub(super) struct BodyFlight {
    pub to: Body,
    start: Instant,
    seconds: f64,
    /// Cubic Bezier, J2000 km from the Earth's centre.
    control: [V; 4],
    from: (V, f64),
    /// The scene the departure is drawn in (the Earth's for the Moon).
    from_drawn: Body,
    target: (V, f64),
    look_start: V,
    arrival_direction: V,
    /// Cumulative "zoom time" at TABLE_STEPS + 1 even steps of the curve,
    /// normalised to 1: the camera moves at a speed proportional to its
    /// distance from the nearer body, so leaving and approaching look like a
    /// steady exponential zoom (and the cruise between is quick).
    table: Vec<f64>,
}

impl BodyFlight {
    fn point(&self, s: f64) -> V {
        let [p0, p1, p2, p3] = self.control;
        let u = 1.0 - s;
        add(add(scale(p0, u * u * u), scale(p1, 3.0 * u * u * s)), add(scale(p2, 3.0 * u * s * s), scale(p3, s * s * s)))
    }

    /// The curve parameter reached when a share `tau` of the zoom time is
    /// spent.
    fn parameter(&self, tau: f64) -> f64 {
        let index = self.table.partition_point(|&t| t < tau).clamp(1, TABLE_STEPS);
        let (t0, t1) = (self.table[index - 1], self.table[index]);
        let fraction = if t1 > t0 { (tau - t0) / (t1 - t0) } else { 0.0 };
        ((index - 1) as f64 + fraction.clamp(0.0, 1.0)) / TABLE_STEPS as f64
    }
}

/// The place a body is known by (latitude, east longitude in degrees, as on
/// its map), and how far from the Sun's direction the view may turn to face
/// it: Pluto's Sputnik Planitia, Jupiter's Great Red Spot, Valles Marineris,
/// the craters Herschel, Odysseus and Stickney, Enceladus's south polar
/// stripes, Dione's bright cliffs, Io's Pele. Charon and Triton face the side
/// their only visitor photographed sharply.
fn feature(body: Body) -> Option<(f64, f64, f64)> {
    let (lat, lon) = match body.name() {
        "pluto" => return Some((20.0, 177.5, 60.0)),
        "mercury" => (30.0, 160.0),
        "mars" => (-10.0, 290.0),
        "jupiter" => (-20.0, 127.0),
        "phobos" => (1.0, 311.0),
        "deimos" => (0.0, 280.0),
        "io" => (-12.0, 95.0),
        "europa" => (-10.0, 90.0),
        "ganymede" => (10.0, 215.0),
        "callisto" => (15.0, 304.0),
        "mimas" => (-1.4, 248.0),
        "enceladus" => (-55.0, 0.0),
        "tethys" => (33.0, 231.0),
        "dione" => (0.0, 90.0),
        "rhea" => (-14.0, 248.0),
        "iapetus" => (0.0, 0.0),
        "triton" => (-30.0, 350.0),
        "charon" => (37.0, 13.0),
        "ceres" => (20.0, 239.0),
        "vesta" => (-45.0, 300.0),
        _ => return None,
    };
    Some((lat, lon, 52.0))
}

/// Facing the feature as nearly as the light allows, as a J2000 unit
/// direction from the body's centre: over its latitude, turned about the
/// pole toward the Sun until it is within the limit. None while the feature
/// is on the night side.
fn feature_direction(celestial: &CelestialState, body: Body, to_sun: V) -> Option<V> {
    let (lat, lon, limit) = feature(body)?;
    let (lat, lon, limit) = (lat.to_radians(), lon.to_radians(), limit.to_radians());
    let state = crate::solar_system::state(celestial, body)?;
    let axis: [V; 3] = std::array::from_fn(|i| unit(asset_to_j2000(celestial, state.world_to_fixed[i].map(f64::from))));
    let sun = to_local(&axis, to_sun);
    let (sun_lat, sun_lon) = (sun[2].clamp(-1.0, 1.0).asin(), sun[1].atan2(sun[0]));
    let lat = lat.clamp(sun_lat - limit, sun_lat + limit).clamp(-1.4, 1.4);
    let turn = (lon - sun_lon + PI).rem_euclid(2.0 * PI) - PI;
    // The longitude off the Sun's at which that latitude is `limit` from it.
    let widest = ((limit.cos() - lat.sin() * sun_lat.sin()) / (lat.cos() * sun_lat.cos())).clamp(-1.0, 1.0).acos();
    if turn.abs() > widest.max(80f64.to_radians()) {
        return None;
    }
    let lon = sun_lon + turn.clamp(-widest, widest);
    Some(unit(from_local(&axis, [lat.cos() * lon.cos(), lat.cos() * lon.sin(), lat.sin()])))
}

/// The side of a body a visit arrives on, as a direction from its centre:
/// its feature while the Sun lights it, else the side one comes from, in both
/// cases turned toward the Sun until the globe is well lit, and away from it
/// until it shows a terminator: a globe with the Sun square behind the camera
/// is a flat disc. Saturn is met 20 degrees off its ring plane, on the side
/// the Sun shines on.
fn arrival_direction(celestial: &CelestialState, body: Body, incoming: V) -> V {
    let to_sun = unit(sub(sun_j2000_km(celestial), body_j2000_km(celestial, body)));
    if body == Body::Sun {
        return incoming;
    }
    let pole = planet_axes(celestial, body)[2];
    let mut direction = feature_direction(celestial, body, to_sun).unwrap_or_else(|| {
        let limit = 45f64.to_radians();
        let between = dot(to_sun, incoming).clamp(-1.0, 1.0).acos();
        if between <= limit { incoming } else { slerp(to_sun, incoming, limit / between) }
    });
    let least = 36f64.to_radians();
    if dot(to_sun, direction).clamp(-1.0, 1.0).acos() < least {
        // Around the pole, on the side it already leans to.
        let sideways = unit(cross(pole, to_sun));
        let side = if dot(direction, sideways) < 0.0 { -1.0 } else { 1.0 };
        let along = unit(sub(sideways, scale(to_sun, dot(sideways, to_sun))));
        direction = unit(add(scale(to_sun, least.cos()), scale(along, side * least.sin())));
    }
    if body == Body::Saturn {
        let level = unit(sub(direction, scale(pole, dot(direction, pole))));
        let height = 20f64.to_radians();
        let side = if dot(to_sun, pole) < 0.0 { -1.0 } else { 1.0 };
        direction = unit(add(scale(level, height.cos()), scale(pole, side * height.sin())));
    }
    direction
}

fn plan(
    celestial: &CelestialState,
    from: (V, f64),
    from_drawn: Body,
    to: Body,
    camera: V,
    look: V,
    now: Instant,
) -> BodyFlight {
    let centre = body_j2000_km(celestial, to);
    let radius = radius_km(to);
    let arrival_direction = arrival_direction(celestial, to, unit(sub(camera, centre)));
    let end = add(centre, scale(arrival_direction, radius * arrival_radii(to)));
    let span = length(sub(end, camera));
    let away = unit(sub(camera, from.0));
    let control = [camera, add(camera, scale(away, span / 3.0)), add(end, scale(arrival_direction, span / 3.0)), end];
    let mut flight = BodyFlight {
        to,
        start: now,
        seconds: 6.0,
        control,
        from,
        from_drawn,
        target: (centre, radius),
        look_start: unit(look),
        arrival_direction,
        table: Vec::with_capacity(TABLE_STEPS + 1),
    };
    flight.table.push(0.0);
    let mut previous = flight.point(0.0);
    let mut total = 0.0;
    for step in 1..=TABLE_STEPS {
        let point = flight.point(step as f64 / TABLE_STEPS as f64);
        let middle = scale(add(point, previous), 0.5);
        let near_from = (length(sub(middle, from.0)) - 0.95 * from.1).max(0.02 * from.1);
        let near_to = (length(sub(middle, centre)) - 0.95 * radius).max(0.02 * radius);
        total += length(sub(point, previous)) / near_from.min(near_to);
        flight.table.push(total);
        previous = point;
    }
    for t in &mut flight.table {
        *t /= total.max(1.0e-9);
    }
    // ~22 e-folds (the ISS to Jupiter) take 9 s, the Earth to the Moon ~6.
    flight.seconds = (2.0 + 0.32 * total).clamp(4.0, 10.0);
    flight
}

impl NativeApp {
    /// Fly to `body` from wherever the camera is (an instant switch before
    /// the first frame).
    pub(super) fn fly_to_body(&mut self, body: Body) -> String {
        let celestial = self.celestial_state;
        let drawn = self.renderer.body();
        let same = match body {
            Body::Moon => self.view_mode == ViewMode::Moon && drawn == Body::Earth,
            Body::Earth => drawn == Body::Earth && !matches!(self.view_mode, ViewMode::Moon | ViewMode::Artemis),
            _ => drawn == body,
        };
        if same && self.body_flight.is_none() {
            return format!("ok body {}", body.name());
        }
        if crate::solar_system::position_km(&celestial, body).is_none() {
            return format!("error body {} has no known orbit (run pipeline/ephemeris_kit.py)", body.name());
        }
        let Some(pose) = self.last_pose else {
            return self.switch_body_now(body);
        };
        let camera = camera_j2000_km(&celestial, drawn, pose.position);
        // Leave the nearer of the drawn body and (from the Earth) the Moon.
        let mut from_body = drawn;
        if drawn == Body::Earth {
            let to_moon = length(sub(camera, body_j2000_km(&celestial, Body::Moon))) / radius_km(Body::Moon);
            let to_earth = length(camera) / radius_km(Body::Earth);
            if to_moon < to_earth {
                from_body = Body::Moon;
            }
        }
        let from = (body_j2000_km(&celestial, from_body), radius_km(from_body));
        let look = scene_to_j2000(&celestial, v(pose.forward));
        self.leave_artemis_time();
        self.flight = None;
        self.globe_turn = None;
        let flight = plan(&celestial, from, drawn, body, camera, look, Instant::now());
        let seconds = flight.seconds;
        self.body_flight = Some(flight);
        self.renderer.set_deep_space(true);
        self.mark_interactive();
        self.dirty = true;
        format!("ok body {} flight_seconds={seconds:.1}", body.name())
    }

    /// Switch at once, to the view a flight would end in.
    pub(super) fn switch_body_now(&mut self, body: Body) -> String {
        self.body_flight = None;
        self.renderer.set_deep_space(false);
        match body {
            Body::Moon => {
                self.enter_moon_view(None);
                let celestial = self.celestial_state;
                let from_earth = unit(scale(body_j2000_km(&celestial, body), -1.0));
                let direction = arrival_direction(&celestial, body, from_earth);
                self.pose_at_moon(scale(direction, radius_km(body) * arrival_radii(body)));
            }
            _ => {
                self.leave_artemis_time();
                self.renderer.set_body(body);
                if body == Body::Earth && matches!(self.view_mode, ViewMode::Moon | ViewMode::Artemis) {
                    self.view_mode = ViewMode::Globe;
                }
                if body != Body::Earth {
                    let celestial = self.celestial_state;
                    let from_earth = unit(scale(body_j2000_km(&celestial, body), -1.0));
                    self.pose_at(body, arrival_direction(&celestial, body, from_earth));
                }
            }
        }
        self.dirty = true;
        format!("ok body {}", body.name())
    }

    /// This frame's pose of a flight in progress (scene frame of the body it
    /// draws, which it switches to as the camera nears it), or None.
    pub(super) fn advance_body_flight(&mut self, now: Instant) -> Option<CameraPose> {
        let flight = self.body_flight.as_ref()?;
        let celestial = self.celestial_state;
        let elapsed = now.saturating_duration_since(flight.start).as_secs_f64() / flight.seconds;
        if elapsed >= 1.0 {
            let flight = self.body_flight.take()?;
            self.arrive(&flight);
            return None;
        }
        let tau = smootherstep(elapsed);
        let position = flight.point(flight.parameter(tau));
        let (target_centre, target_radius) = flight.target;
        // Look at where we left, then turn to the target over the first half.
        let forward = unit(slerp(flight.look_start, unit(sub(target_centre, position)), smoothstep(0.04, 0.5, tau)));
        let from_share = length(sub(position, flight.from.0)) / flight.from.1;
        let to_share = length(sub(position, target_centre)) / target_radius;
        // The nearer body (in its radii) is the drawn one; the other is a
        // point or a disc in the star pass. They trade places mid-cruise,
        // where both are a pixel or less.
        let drawn = if to_share < from_share { drawn_for(flight.to) } else { flight.from_drawn };
        if drawn != self.renderer.body() {
            self.renderer.set_body_in_flight(drawn);
        }
        let per_unit = radius_km(drawn) / f64::from(SCENE_EARTH_RADIUS);
        let scene_position = scale(j2000_to_scene(&celestial, sub(position, body_j2000_km(&celestial, drawn))), 1.0 / per_unit);
        let forward_scene = unit(j2000_to_scene(&celestial, forward));
        let mut right = cross([0.0, 0.0, 1.0], forward_scene);
        if length(right) < 1.0e-9 {
            right = [0.0, 1.0, 0.0];
        }
        let right = unit(right);
        let up = unit(cross(forward_scene, right));
        self.mark_interactive();
        Some(CameraPose { position: vec3(scene_position), forward: vec3(forward_scene), right: vec3(right), up: vec3(up) })
    }

    /// The flight's end: the target's own view, posed where the flight ends.
    fn arrive(&mut self, flight: &BodyFlight) {
        let celestial = self.celestial_state;
        self.renderer.set_deep_space(false);
        let forward_j2000 = scale(flight.arrival_direction, -1.0);
        match flight.to {
            Body::Moon => {
                self.renderer.set_body_in_flight(Body::Earth);
                self.pose_at_moon(sub(flight.control[3], body_j2000_km(&celestial, Body::Moon)));
                self.fixed_camera = false;
                self.view_mode = ViewMode::Moon;
            }
            Body::Earth => {
                self.renderer.set_body_in_flight(Body::Earth);
                let forward = unit(j2000_to_scene(&celestial, forward_j2000));
                self.camera.set_base_orbit_direction(Vec3::X);
                self.camera.set_orbit_angles(forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].asin().to_degrees() as f32);
                self.camera.set_distance_scale_immediate(arrival_radii(Body::Earth) as f32);
                self.view_mode = ViewMode::Globe;
                self.fixed_camera = true;
            }
            body => {
                self.renderer.set_body_in_flight(body);
                self.pose_at(body, flight.arrival_direction);
            }
        }
        self.mark_interactive();
        self.dirty = true;
    }

    /// The Moon's orbit camera at `offset` (J2000, km) from its centre.
    fn pose_at_moon(&mut self, offset: V) {
        let (_, [x, y, z]) = self.moon_frame();
        let local = scale(j2000_to_scene(&self.celestial_state, offset), f64::from(SCENE_EARTH_RADIUS) / radius_km(Body::Earth));
        let local = [dot(local, v(x)), dot(local, v(y)), dot(local, v(z))];
        let forward = unit(scale(local, -1.0));
        self.moon_camera = moon_orbit_camera();
        self.moon_camera.set_orbit_angles(forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].asin().to_degrees() as f32);
        self.moon_camera.set_distance_scale_immediate((length(local) / f64::from(MOON_SCENE_RADIUS)) as f32);
    }

    /// The orbit camera over the point of `body` in `direction` (J2000) from
    /// its centre, as far out as a visit ends. The orbit angles count from
    /// the body's own axes (planet_pose), not the Earth view's ISS-tracking
    /// base.
    fn pose_at(&mut self, body: Body, direction: V) {
        let forward = unit(to_local(&planet_axes(&self.celestial_state, body), scale(direction, -1.0)));
        self.camera.set_base_orbit_direction(Vec3::X);
        self.camera.set_orbit_angles(forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].asin().to_degrees() as f32);
        self.camera.set_distance_scale_immediate(arrival_radii(body) as f32);
        self.view_mode = ViewMode::Globe;
        self.fixed_camera = true;
    }

    /// The orbit camera around a planet holds still against the stars: its
    /// pose is in the planet's own axes (pole up, fixed in J2000), turned
    /// into the (Earth-fixed) scene each frame. Fixed in the scene it went
    /// round the planet once a sidereal day, the terminator sweeping 15
    /// degrees an hour, with the Earth's pole for up.
    pub(super) fn planet_pose(&self, pose: CameraPose) -> CameraPose {
        let celestial = &self.celestial_state;
        let axes = planet_axes(celestial, self.renderer.body());
        let turn = |vector: Vec3| vec3(j2000_to_scene(celestial, from_local(&axes, v(vector))));
        let up_axis = vec3(j2000_to_scene(celestial, axes[2]));
        let forward = turn(pose.forward);
        let mut right = up_axis.cross(forward);
        if right.length_squared() < 1.0e-12 {
            right = turn(pose.right);
        }
        let right = right.normalized();
        CameraPose { position: turn(pose.position), forward, right, up: forward.cross(right).normalized() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dragging right must carry the surface under the pointer to the right
    /// on every body, as on the Earth.
    #[test]
    fn a_drag_moves_every_body_the_same_way_as_the_earth() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        let screen_x_after_drag = |to_scene: &dyn Fn(CameraPose) -> CameraPose| {
            let mut camera = crate::camera::OrbitCamera::default();
            camera.set_orbit_angles(20.0, 10.0);
            let before = to_scene(camera.pose());
            // A surface point at the middle of the screen, on the near side.
            let point = before.position + before.forward * (before.position.length() * 0.7);
            camera.orbit_mouse(40.0, 0.0);
            let after = to_scene(camera.pose());
            (point - after.position).dot(after.right)
        };
        let earth = screen_x_after_drag(&|pose| pose);
        assert!(earth > 0.0, "{earth}");
        for name in ["jupiter", "pluto", "europa", "uranus", "venus"] {
            let body = Body::parse(name).unwrap();
            let axes = planet_axes(&celestial, body);
            let turn = |vector: Vec3| vec3(j2000_to_scene(&celestial, from_local(&axes, v(vector))));
            let x = screen_x_after_drag(&|pose: CameraPose| {
                let up_axis = vec3(j2000_to_scene(&celestial, axes[2]));
                let forward = turn(pose.forward);
                let right = up_axis.cross(forward).normalized();
                CameraPose { position: turn(pose.position), forward, right, up: forward.cross(right).normalized() }
            });
            assert!(x > 0.0, "{name}: {x} (the Earth: {earth})");
        }
    }

    #[test]
    fn scene_and_j2000_round_trip() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        let a = [0.3, -0.5, 0.81];
        let back = scene_to_j2000(&celestial, j2000_to_scene(&celestial, a));
        for c in 0..3 {
            assert!((back[c] - a[c]).abs() < 1.0e-6);
        }
    }

    #[test]
    fn a_flight_leaves_and_arrives_where_it_should_and_speeds_through_the_cruise() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        let earth = (body_j2000_km(&celestial, Body::Earth), radius_km(Body::Earth));
        let camera = [6_378.0 + 420.0, 0.0, 0.0];
        let flight = plan(&celestial, earth, Body::Earth, Body::Jupiter, camera, [-1.0, 0.0, 0.0], Instant::now());
        let jupiter = body_j2000_km(&celestial, Body::Jupiter);
        let end = flight.point(1.0);
        let end_radii = length(sub(end, jupiter)) / radius_km(Body::Jupiter);
        assert!((end_radii - 5.0).abs() < 1.0e-6, "{end_radii}");
        assert_eq!(flight.point(0.0), camera);
        // Half the zoom time is spent within ~1 AU of either end; the
        // cruise between them is crossed in a sliver of it.
        let middle = flight.point(flight.parameter(0.5));
        let from_earth = length(middle) / ASTRONOMICAL_UNIT_KM;
        assert!(from_earth > 0.05 && from_earth < 5.5, "{from_earth}");
        assert!((4.0..=10.0).contains(&flight.seconds), "{}", flight.seconds);
        // Monotone table.
        assert!(flight.table.windows(2).all(|w| w[1] >= w[0]));
        assert!((flight.table[TABLE_STEPS] - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn every_visit_arrives_on_a_lit_side_with_a_terminator_and_saturn_over_its_rings() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        for body in Body::all().filter(|body| !matches!(*body, Body::Earth | Body::Moon | Body::Sun)) {
            if crate::solar_system::position_km(&celestial, body).is_none() {
                continue;
            }
            let centre = body_j2000_km(&celestial, body);
            let to_sun = unit(sub(sun_j2000_km(&celestial), centre));
            // From the Earth, and from the night side.
            for incoming in [unit(scale(centre, -1.0)), unit(add(scale(to_sun, -1.0), [0.01, 0.02, 0.03]))] {
                let arrival = arrival_direction(&celestial, body, incoming);
                assert!((length(arrival) - 1.0).abs() < 1.0e-9);
                let phase = dot(arrival, to_sun).clamp(-1.0, 1.0).acos().to_degrees();
                assert!((10.0..=61.0).contains(&phase), "{}: {phase}", body.name());
            }
            if body == Body::Saturn {
                let pole = planet_axes(&celestial, body)[2];
                let arrival = arrival_direction(&celestial, body, to_sun);
                assert!((dot(arrival, pole).abs().asin().to_degrees() - 20.0).abs() < 1.0e-6);
                assert!(dot(arrival, pole) * dot(to_sun, pole) > 0.0);
            }
        }
    }

    /// End to end against JPL Horizons as seen from the Earth's centre at
    /// unix 1794000000: each body's brightness (the renderer's point flux
    /// as a V magnitude against Horizons' APmag) and the sub-observer point
    /// (its IAU orientation at the light-delayed instant against ObsSub-LON
    /// and -LAT). EARTH_NATIVE_HORIZONS_OBSERVER (JSON name -> Horizons
    /// row) and EARTH_NATIVE_EPHEMERIS, with --ignored --nocapture.
    #[test]
    #[ignore]
    fn the_bodies_match_horizons_from_the_earth() {
        let Ok(path) = std::env::var("EARTH_NATIVE_HORIZONS_OBSERVER") else { return };
        let reference: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let unix = 1_794_000_000;
        let celestial = crate::astronomy::celestial_state(unix).unwrap();
        let mut magnitude_errors = Vec::new();
        let mut longitude_errors = Vec::new();
        for (name, row) in reference.as_object().unwrap() {
            let body = Body::parse(name).unwrap();
            let number = |key: &str| row.get(key).and_then(|v| v.as_str()).and_then(|v| v.parse::<f64>().ok());
            // Brightness: the listed point toward the body from the geocentre.
            let centre = body_j2000_km(&celestial, body);
            let (points, count) = body_points(&celestial, Body::Earth, [0.0; 3], 1.0e-9, (unit(centre), -1.0));
            let want = j2000_to_scene(&celestial, unit(centre));
            // f32 directions resolve ~0.03 degree, closer than Jupiter's
            // inner moons sit to it: match the angular size too.
            let alignment = |p: &&BodyPoint| dot(want, [f64::from(p.direction_radius[0]), f64::from(p.direction_radius[1]), f64::from(p.direction_radius[2])]);
            let size = (body.equatorial_radius_km() / length(centre)).asin();
            let point = points[..count as usize]
                .iter()
                .filter(|p| alignment(p) > 1.0 - 1.0e-6)
                .min_by(|a, b| {
                    let miss = |p: &&BodyPoint| (f64::from(p.direction_radius[3]) / size - 1.0).abs();
                    miss(a).total_cmp(&miss(b))
                });
            let magnitude = point.map(|p| -26.74 - 2.5 * f64::from(p.radiance_flux[3]).log10());
            // The sub-Earth point, with the body's orientation when the light left it.
            let light_time = (length(centre) / 299_792.458).round() as i64;
            let earlier = crate::astronomy::celestial_state(unix - light_time).unwrap();
            let sub = crate::solar_system::state(&earlier, body).map(|state| {
                let to_earth = j2000_to_scene(&earlier, unit(scale(body_j2000_km(&earlier, body), -1.0)));
                let to_earth = [to_earth[0], -to_earth[1], to_earth[2]]; // scene -> asset
                let m = state.world_to_fixed.map(|r| r.map(f64::from));
                let local = [dot(m[0], to_earth), dot(m[1], to_earth), dot(m[2], to_earth)];
                (local[1].atan2(local[0]).to_degrees().rem_euclid(360.0), local[2].asin().to_degrees())
            });
            let reference_magnitude = number("APmag");
            let (lon, lat) = (number("ObsSub-LON"), number("ObsSub-LAT"));
            let mut line = format!("{name:10}");
            if let (Some(m), Some(r)) = (magnitude, reference_magnitude) {
                line += &format!(" V {m:6.2} vs {r:6.2} ({:+.2})", m - r);
                magnitude_errors.push((m - r).abs());
            } else {
                line += &format!(" V {magnitude:?} vs {reference_magnitude:?}");
            }
            if let (Some((east, latitude)), Some(lon), Some(lat)) = (sub, lon, lat) {
                // Horizons: planetographic, west longitude for prograde
                // rotators, east for retrograde ones: take the nearer.
                let west = (360.0 - east).rem_euclid(360.0);
                let d = |a: f64, b: f64| ((a - b + 540.0).rem_euclid(360.0) - 180.0).abs();
                let off = d(west, lon).min(d(east, lon));
                line += &format!(" sub-lon {:7.2} vs {lon:7.2} ({off:.2}) lat {latitude:6.2} vs {lat:6.2}", if d(west, lon) < d(east, lon) { west } else { east });
                longitude_errors.push(off);
            }
            eprintln!("{line}");
        }
        magnitude_errors.sort_by(f64::total_cmp);
        longitude_errors.sort_by(f64::total_cmp);
        eprintln!("magnitude |error| median {:.2} max {:.2} over {}; sub-longitude median {:.2} max {:.2} deg over {}",
            magnitude_errors[magnitude_errors.len() / 2], magnitude_errors.last().unwrap(), magnitude_errors.len(),
            longitude_errors[longitude_errors.len() / 2], longitude_errors.last().unwrap(), longitude_errors.len());
    }

    /// Orbit angles (yaw, pitch degrees, in `planet_axes`) that put a moon's
    /// planet straight behind it: EARTH_NATIVE_VIEW_BODY, _UNIX, _OFFSET
    /// (degrees to swing off the line), run with --ignored --nocapture.
    #[test]
    #[ignore]
    fn print_planet_behind_moon_angles() {
        let (Ok(name), Ok(unix)) = (std::env::var("EARTH_NATIVE_VIEW_BODY"), std::env::var("EARTH_NATIVE_VIEW_UNIX")) else { return };
        let offset: f64 = std::env::var("EARTH_NATIVE_VIEW_OFFSET").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        let celestial = crate::astronomy::celestial_state(unix.parse().unwrap()).unwrap();
        let body = Body::parse(&name).unwrap();
        let axes = planet_axes(&celestial, body);
        let Some(parent) = body.companion() else {
            // A planet: the camera on the Sun's side looking at it.
            let to_sun = to_local(&axes, unit(sub(sun_j2000_km(&celestial), body_j2000_km(&celestial, body))));
            let forward = scale(to_sun, -1.0);
            println!("SUNSIDE {name} {:.2} {:.2}", forward[1].atan2(forward[0]).to_degrees() + offset, forward[2].asin().to_degrees());
            return;
        };
        // The camera sits opposite the planet, looking at the moon.
        let away = unit(sub(body_j2000_km(&celestial, body), body_j2000_km(&celestial, parent)));
        let local = to_local(&axes, away);
        let yaw = local[1].atan2(local[0]).to_degrees() + offset;
        let pitch = local[2].asin().to_degrees();
        let to_sun = to_local(&axes, unit(sub(sun_j2000_km(&celestial), body_j2000_km(&celestial, body))));
        println!("ANGLES {name} {yaw:.2} {pitch:.2} sun_local {:.3} {:.3} {:.3}", to_sun[0], to_sun[1], to_sun[2]);
    }

    /// Times in the two days after EARTH_NATIVE_VIEW_UNIX when the moon is
    /// in its planet's shadow (Sun-moon-planet angle ~180 degrees) and when
    /// its shadow falls on the planet (~0), with --ignored --nocapture.
    #[test]
    #[ignore]
    fn print_eclipse_times() {
        let (Ok(name), Ok(unix)) = (std::env::var("EARTH_NATIVE_VIEW_BODY"), std::env::var("EARTH_NATIVE_VIEW_UNIX")) else { return };
        let start: i64 = unix.parse().unwrap();
        let body = Body::parse(&name).unwrap();
        let parent = body.companion().unwrap();
        let (mut shadow, mut transit) = ((f64::MAX, 0), (f64::MAX, 0));
        for minute in 0..(2 * 24 * 60) {
            let t = start + minute * 60;
            let c = crate::astronomy::celestial_state(t).unwrap();
            let moon = body_j2000_km(&c, body);
            let to_sun = unit(sub(sun_j2000_km(&c), moon));
            let to_parent = unit(sub(body_j2000_km(&c, parent), moon));
            let angle = dot(to_sun, to_parent).clamp(-1.0, 1.0).acos().to_degrees();
            // The planet in the Sun's direction: the moon in its shadow; the
            // planet opposite the Sun: the moon's shadow on the planet.
            if angle < shadow.0 { shadow = (angle, t); }
            if 180.0 - angle < transit.0 { transit = (180.0 - angle, t); }
        }
        println!("ECLIPSE {name} in_shadow_unix {} (off {:.3} deg) shadow_on_planet_unix {} (off {:.3} deg)", shadow.1, shadow.0, transit.1, transit.0);
    }

    #[test]
    fn io_shades_jupiter_and_jupiter_lights_io() {
        // 2026-11-08 20:12 UTC: Io's shadow on Jupiter's disc (Sun, Io and
        // Jupiter in line within 0.2 degree, print_eclipse_times).
        let celestial = crate::astronomy::celestial_state(1_794_120_720).unwrap();
        let jupiter = body_j2000_km(&celestial, Body::Jupiter);
        let (params, companion) = scene_bodies(&celestial, Body::Jupiter, add(jupiter, [0.0, 0.0, 400_000.0]));
        assert!(params.occluders[0][3] > 0.0, "{:?}", params.occluders);
        // Io's own radius (1821.6 km) in Jupiter's scene units: the biggest
        // shadow is Io's.
        let per_unit = radius_km(Body::Jupiter) / f64::from(SCENE_EARTH_RADIUS);
        assert!((f64::from(params.occluders[0][3]) * per_unit - 1_829.4).abs() < 10.0, "{:?}", params.occluders[0]);
        // A day and a quarter earlier Io was in Jupiter's shadow: then
        // Jupiter is Io's occluder.
        let earlier = crate::astronomy::celestial_state(1_794_043_980).unwrap();
        let io_body = Body::parse("io").unwrap();
        let (in_shadow, _) = scene_bodies(&earlier, io_body, add(body_j2000_km(&earlier, io_body), [9_000.0, 0.0, 0.0]));
        assert!(in_shadow.occluders[0][3] > 0.0);
        assert_eq!(companion, Companion::default(), "a planet has no companion");
        // From Io: Jupiter is its companion, its planetshine on.
        let io = Body::parse("io").unwrap();
        let (io_params, io_companion) = scene_bodies(&celestial, io, add(body_j2000_km(&celestial, io), [9_000.0, 0.0, 0.0]));
        assert!(io_companion.centre_radius[3] > 0.0);
        assert!(io_params.shine[3] > 0.0);
    }

    /// The listed point nearest a body's direction from `camera`.
    fn point_for(celestial: &CelestialState, points: &[BodyPoint], camera: V, body: Body) -> BodyPoint {
        let want = j2000_to_scene(celestial, unit(sub(body_j2000_km(celestial, body), camera)));
        *points
            .iter()
            .max_by(|a, b| {
                let da = dot(want, [f64::from(a.direction_radius[0]), f64::from(a.direction_radius[1]), f64::from(a.direction_radius[2])]);
                let db = dot(want, [f64::from(b.direction_radius[0]), f64::from(b.direction_radius[1]), f64::from(b.direction_radius[2])]);
                da.total_cmp(&db)
            })
            .unwrap()
    }

    #[test]
    fn the_planets_are_in_the_sky_with_their_brightness() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        let camera = [6_800.0, 0.0, 0.0];
        let (points, count) = body_points(&celestial, Body::Earth, camera, 4.5e-4, ([1.0, 0.0, 0.0], -1.0));
        let points = &points[..count as usize];
        // Seven planets, Jupiter's four moons, and what else is brighter
        // than magnitude 9.5 (Titan, Vesta, Ceres...).
        assert!(count >= 11, "{count}");
        // Brightest first.
        assert!(points.windows(2).all(|w| w[0].radiance_flux[3] >= w[1].radiance_flux[3] || w[0].direction_radius[3] > 0.0));
        // Jupiter from the Earth: Horizons -2.035, 71 492 km at 5.41 AU.
        let jupiter = point_for(&celestial, points, camera, Body::Jupiter);
        assert!((f64::from(jupiter.direction_radius[3]) - 8.83e-5).abs() < 0.05e-5, "{}", jupiter.direction_radius[3]);
        let magnitude = -26.74 - 2.5 * f64::from(jupiter.radiance_flux[3]).log10();
        assert!((magnitude + 2.035).abs() < 0.05, "Jupiter magnitude {magnitude}");
        // Ganymede from the Earth: Horizons gives 5.476 that night.
        let ganymede = point_for(&celestial, points, camera, Body::parse("ganymede").unwrap());
        let magnitude = -26.74 - 2.5 * f64::from(ganymede.radiance_flux[3]).log10();
        assert!((magnitude - 5.476).abs() < 0.05, "Ganymede magnitude {magnitude}");
        // Titan, about magnitude 8.4, is listed.
        let titan = point_for(&celestial, points, camera, Body::parse("titan").unwrap());
        let magnitude = -26.74 - 2.5 * f64::from(titan.radiance_flux[3]).log10();
        assert!((7.8..9.0).contains(&magnitude), "Titan magnitude {magnitude}");
        // From Mars the Earth and the Moon are in the list too.
        let mars = body_j2000_km(&celestial, Body::Mars);
        let near_mars = add(mars, [20_000.0, 0.0, 0.0]);
        let (from_mars, count) = body_points(&celestial, Body::Mars, near_mars, 4.5e-4, ([1.0, 0.0, 0.0], -1.0));
        let earth = point_for(&celestial, &from_mars[..count as usize], near_mars, Body::Earth);
        assert!(earth.radiance_flux[3] > 0.0);
        // The drawn body joins the list only while it is under a pixel.
        let far = add(mars, [5.0e7, 0.0, 0.0]);
        let (from_far, far_count) = body_points(&celestial, Body::Mars, far, 4.5e-4, ([1.0, 0.0, 0.0], -1.0));
        let mars_point = point_for(&celestial, &from_far[..far_count as usize], far, Body::Mars);
        assert!(mars_point.direction_radius[3] < 4.5e-4);
}
}
