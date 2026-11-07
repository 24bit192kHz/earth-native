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
use crate::vulkan::{BodyPoint, MAX_BODY_POINTS};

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

/// A body's centre, km from the Earth's, J2000 axes.
pub(super) fn body_j2000_km(celestial: &CelestialState, body: Body) -> V {
    asset_to_j2000(celestial, celestial.body_positions_km[body.id() as usize])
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

/// The bodies in view that the body pass does not draw, as the camera at
/// `camera` (J2000 km) sees them: every planet, and away from the Earth the
/// Earth and the Moon. Brightness from the bodies' geometric albedos (NASA
/// fact sheets) and a Lambert sphere's phase law, in sunlight-at-1-AU units.
///
/// The drawn body itself is listed too while it is under a pixel across
/// (`pixel_angle`, radians): the body pass's sphere then falls between pixel
/// centres and would blink in and out; once resolved it draws over its point.
///
/// Only bodies within `view` (scene-frame forward, cosine of the half
/// diagonal plus a margin) are listed: the star pass tests each one at every
/// pixel, so the frame does not pay for the ones out of sight.
pub(super) fn body_points(celestial: &CelestialState, drawn: Body, camera: V, pixel_angle: f64, view: (V, f64)) -> ([BodyPoint; MAX_BODY_POINTS], u32) {
    let mut points = [BodyPoint::default(); MAX_BODY_POINTS];
    let mut count = 0usize;
    let in_view = |direction_scene: V, radius: f64| dot(direction_scene, view.0) >= (view.1.clamp(-1.0, 1.0).acos() + radius + 0.02).min(PI).cos();
    let sun = sun_j2000_km(celestial);
    for body in Body::ALL {
        if (drawn == Body::Earth && body == Body::Moon) || count >= MAX_BODY_POINTS {
            continue;
        }
        let centre = body_j2000_km(celestial, body);
        let offset = sub(centre, camera);
        let distance = length(offset);
        let radius = radius_km(body);
        if distance <= radius * 1.01 || (body == drawn && radius / distance > pixel_angle) {
            continue;
        }
        let direction = scale(offset, 1.0 / distance);
        let to_sun = sub(sun, centre);
        let sun_distance = length(to_sun);
        let sun_direction = scale(to_sun, 1.0 / sun_distance);
        let sun_au = sun_distance / ASTRONOMICAL_UNIT_KM;
        let phase = dot(sun_direction, scale(direction, -1.0)).clamp(-1.0, 1.0).acos();
        let phase_law = (phase.sin() + (PI - phase) * phase.cos()) / PI;
        let albedo = f64::from(body.geometric_albedo());
        let flux = albedo * phase_law * (radius / distance).powi(2) / (sun_au * sun_au);
        let lambert = (1.5 * albedo).min(1.0) / (sun_au * sun_au);
        let colour = body.colour();
        let d = j2000_to_scene(celestial, direction);
        if !in_view(d, (radius / distance).asin()) {
            continue;
        }
        let s = j2000_to_scene(celestial, sun_direction);
        points[count] = BodyPoint {
            direction_radius: [d[0] as f32, d[1] as f32, d[2] as f32, (radius / distance).asin() as f32],
            sun_direction: [s[0] as f32, s[1] as f32, s[2] as f32, 0.0],
            radiance_flux: [
                (f64::from(colour[0]) * lambert) as f32,
                (f64::from(colour[1]) * lambert) as f32,
                (f64::from(colour[2]) * lambert) as f32,
                flux as f32,
            ],
        };
        count += 1;
    }
    // Jupiter's four big moons (NASA fact sheets: radius km, geometric
    // albedo, colour): Io sulphur-yellow, Europa ice-white, Ganymede and
    // Callisto darker and browner.
    let jupiter = body_j2000_km(celestial, Body::Jupiter);
    const MOONS: [(f64, f64, [f64; 3]); 4] = [
        (1_821.6, 0.63, [1.00, 0.92, 0.58]),
        (1_560.8, 0.67, [0.96, 0.92, 0.84]),
        (2_634.1, 0.43, [0.86, 0.82, 0.76]),
        (2_410.3, 0.22, [0.74, 0.68, 0.60]),
    ];
    for (slot, (radius, albedo, colour)) in MOONS.into_iter().enumerate() {
        if count >= MAX_BODY_POINTS {
            break;
        }
        let centre = add(jupiter, celestial.jupiter_moons_j2000_km[slot]);
        let offset = sub(centre, camera);
        let distance = length(offset);
        if distance <= radius * 1.01 {
            continue;
        }
        let direction = scale(offset, 1.0 / distance);
        let to_sun = sub(sun, centre);
        let sun_distance = length(to_sun);
        let sun_direction = scale(to_sun, 1.0 / sun_distance);
        let sun_au = sun_distance / ASTRONOMICAL_UNIT_KM;
        let phase = dot(sun_direction, scale(direction, -1.0)).clamp(-1.0, 1.0).acos();
        let phase_law = (phase.sin() + (PI - phase) * phase.cos()) / PI;
        let flux = albedo * phase_law * (radius / distance).powi(2) / (sun_au * sun_au);
        let luminance = 0.2126 * colour[0] + 0.7152 * colour[1] + 0.0722 * colour[2];
        let lambert = (1.5 * albedo).min(1.0) / (sun_au * sun_au) / luminance;
        let d = j2000_to_scene(celestial, direction);
        if !in_view(d, (radius / distance).asin()) {
            continue;
        }
        let s = j2000_to_scene(celestial, sun_direction);
        points[count] = BodyPoint {
            direction_radius: [d[0] as f32, d[1] as f32, d[2] as f32, (radius / distance).asin() as f32],
            sun_direction: [s[0] as f32, s[1] as f32, s[2] as f32, 0.0],
            radiance_flux: [(colour[0] * lambert) as f32, (colour[1] * lambert) as f32, (colour[2] * lambert) as f32, flux as f32],
        };
        count += 1;
    }
    (points, count as u32)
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
        _ => 5.0,
    }
}

/// A planet's own axes in J2000 (pole up, x on its equator), fixed against
/// the stars: the frame its orbit camera turns in, so its bands run level
/// and its north is up, as in spacecraft portraits.
pub(super) fn planet_axes(celestial: &CelestialState, body: Body) -> [V; 3] {
    let pole_asset = celestial.body_world_to_fixed[body.id() as usize][2].map(f64::from);
    let z = unit(asset_to_j2000(celestial, pole_asset));
    let reference = if z[2].abs() < 0.99 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
    let x = unit(cross(reference, z));
    let y = cross(z, x);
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
    // Arrive on the sunlit side: from the incoming direction if it is within
    // 35 degrees of the Sun's, else the Sun's direction turned 35 degrees
    // toward it, a gibbous view as approach photographs show.
    let to_sun = unit(sub(sun_j2000_km(celestial), centre));
    let incoming = unit(sub(camera, centre));
    let between = dot(to_sun, incoming).clamp(-1.0, 1.0).acos();
    let limit = 35f64.to_radians();
    let arrival_direction = if between <= limit { incoming } else { slerp(to_sun, incoming, limit / between) };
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
            Body::Moon => self.enter_moon_view(None),
            _ => {
                self.leave_artemis_time();
                self.renderer.set_body(body);
                if body == Body::Earth && matches!(self.view_mode, ViewMode::Moon | ViewMode::Artemis) {
                    self.view_mode = ViewMode::Globe;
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
                let (centre, [x, y, z]) = self.moon_frame();
                let end = scale(j2000_to_scene(&celestial, flight.control[3]), f64::from(SCENE_EARTH_RADIUS) / radius_km(Body::Earth));
                let local = sub(end, v(centre));
                let local = [dot(local, v(x)), dot(local, v(y)), dot(local, v(z))];
                let forward = unit(scale(local, -1.0));
                self.moon_camera = moon_orbit_camera();
                self.moon_camera.set_orbit_angles(forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].asin().to_degrees() as f32);
                self.moon_camera.set_distance_scale_immediate((length(local) / f64::from(MOON_SCENE_RADIUS)) as f32);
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
                // Planet views orbit in the planet's own axes (planet_pose).
                let forward = unit(to_local(&planet_axes(&celestial, body), forward_j2000));
                self.camera.set_base_orbit_direction(Vec3::X);
                self.camera.set_orbit_angles(forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].asin().to_degrees() as f32);
                self.camera.set_distance_scale_immediate(arrival_radii(body) as f32);
                self.view_mode = ViewMode::Globe;
                self.fixed_camera = true;
            }
        }
        self.mark_interactive();
        self.dirty = true;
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
        // Arrival on the sunlit side: within 35 degrees of the Sun's direction.
        let to_sun = unit(sub(sun_j2000_km(&celestial), jupiter));
        assert!(dot(flight.arrival_direction, to_sun) > 35f64.to_radians().cos() - 1.0e-9);
        // Monotone table.
        assert!(flight.table.windows(2).all(|w| w[1] >= w[0]));
        assert!((flight.table[TABLE_STEPS] - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn the_planets_are_in_the_sky_with_their_brightness() {
        let celestial = crate::astronomy::celestial_state(1_794_000_000).unwrap();
        let (points, count) = body_points(&celestial, Body::Earth, [6_800.0, 0.0, 0.0], 4.5e-4, ([1.0, 0.0, 0.0], -1.0));
        assert_eq!(count, 11, "seven planets and Jupiter's four moons from the Earth (the Moon is traced)");
        // Jupiter from the Earth: magnitude about -2.2 to -2.9.
        // Body order: Jupiter first (the Earth is drawn). 71 492 km at 5.41 AU.
        let jupiter = points[0];
        assert!((f64::from(jupiter.direction_radius[3]) - 8.83e-5).abs() < 0.05e-5, "{}", jupiter.direction_radius[3]);
        let magnitude = -26.74 - 2.5 * f64::from(jupiter.radiance_flux[3]).log10();
        assert!((-3.0..-1.9).contains(&magnitude), "Jupiter magnitude {magnitude}");
        // From Mars the Earth and the Moon are in the list too.
        let mars = body_j2000_km(&celestial, Body::Mars);
        let (_, from_mars) = body_points(&celestial, Body::Mars, add(mars, [20_000.0, 0.0, 0.0]), 4.5e-4, ([1.0, 0.0, 0.0], -1.0));
        assert_eq!(from_mars, 12);
        // The drawn body joins the list only while it is under a pixel.
        let (_, far_from_mars) = body_points(&celestial, Body::Mars, add(mars, [5.0e7, 0.0, 0.0]), 4.5e-4, ([1.0, 0.0, 0.0], -1.0));
        assert_eq!(far_from_mars, 13);
        // Ganymede from the Earth is about magnitude 4.6.
        let ganymede = points[9];
        let magnitude = -26.74 - 2.5 * f64::from(ganymede.radiance_flux[3]).log10();
        assert!((4.0..5.3).contains(&magnitude), "Ganymede magnitude {magnitude}");
    }
}
