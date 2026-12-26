//! What the camera shows, and how it goes from one view to another.
//!
//! A view is live: it says at any moment where its camera is (aboard the
//! ISS, in a low orbit of another world, over a place, outside a globe). A
//! command that changes the view sets the new one up at once, and the
//! picture is taken there by a move (glide.rs) that begins in the view as it
//! was and ends in the new one as it is: `leave`, set up, `come_from`.

use std::time::{Instant, SystemTime};

use super::glide::{Drift, Eye, Glide, Moment};
use super::ground::Ground;
use super::low_orbit::{LowOrbit, Wish};
use super::space::*;
use super::travel::{
    arrival_direction, arrival_radii, body_j2000_km, camera_j2000_km, drawn_for, j2000_to_scene, planet_angles, planet_pose,
    radius_km, scene_to_j2000,
};
use super::{moon_orbit_camera, CachedProjection, NativeApp, ViewMode, ViewSample, MOON_SCENE_RADIUS};
use crate::astronomy::{celestial_state, CelestialState};
use crate::body::Body;
use crate::camera::{pov_pose, CameraPose, PovLook, Vec3, SCENE_EARTH_RADIUS};
use crate::orbit::unix_utc_timestamp;

/// A move in progress.
pub(super) struct Gliding {
    glide: Glide,
    start: Instant,
}

impl Gliding {
    pub fn seconds_left(&self, now: Instant) -> f64 {
        self.glide.seconds - now.saturating_duration_since(self.start).as_secs_f64()
    }

    /// The world it goes to.
    pub fn to(&self) -> Body {
        self.glide.worlds()[1]
    }

    pub fn worlds(&self) -> [Body; 2] {
        self.glide.worlds()
    }
}

/// A view that is being left.
pub(super) struct Left {
    eye: Eye,
    drift: Drift,
}

impl Left {
    /// The way the camera goes in to a world from here (J2000).
    fn toward(&self, celestial: &CelestialState, world: Body) -> V {
        if self.eye.body == world {
            return self.eye.forward;
        }
        unit(sub(body_j2000_km(celestial, world), add(body_j2000_km(celestial, self.eye.body), self.eye.offset)))
    }

    pub fn world(&self) -> Body {
        self.eye.body
    }
}

impl NativeApp {
    /// The body whose scene the view is drawn in.
    pub(super) fn scene_body(&self) -> Body {
        drawn_for(self.world)
    }

    // ----- the sky

    /// Brings the sky to a moment. Over the Earth it is worked out once a
    /// second (its scene turns with the ground, and the ISS is placed by its
    /// own clock); everywhere else it runs on between the seconds, or worlds
    /// that pass at tens of km/s would step.
    pub(super) fn follow_sky(&mut self, seconds: i64, microseconds: i32) {
        if (self.world == Body::Earth && self.glide.is_none()) || self.debug_mode {
            if self.sky.take().is_some() {
                self.last_astronomy_second = i64::MIN;
            }
            self.update_celestial_state(seconds);
            return;
        }
        match self.sky_at(seconds, microseconds) {
            Some(state) => {
                self.celestial_state = state;
                self.last_astronomy_error = None;
                self.last_astronomy_second = i64::MIN;
            }
            None => self.update_celestial_state(seconds),
        }
    }

    fn sky_at(&mut self, seconds: i64, microseconds: i32) -> Option<CelestialState> {
        let (first, second) = match self.sky.take() {
            Some(pair) if pair.0.unix_seconds == seconds => pair,
            Some(pair) if pair.1.unix_seconds == seconds => (pair.1, celestial_state(seconds + 1).ok()?),
            _ => (celestial_state(seconds).ok()?, celestial_state(seconds + 1).ok()?),
        };
        self.sky = Some((first, second));
        Some(first.between(&second, f64::from(microseconds) * 1.0e-6))
    }

    // ----- views

    /// The view set up, at a moment of the scene's time.
    fn live_view(&mut self, seconds: i64, microseconds: i32, cached: &CachedProjection) -> ViewSample {
        let sample = |pose: CameraPose, zoom: f32, to_moon: Option<Vec3>| ViewSample {
            pose,
            tan_half_fov_x: cached.params.tan_half_fov_x * zoom,
            tan_half_fov_y: cached.params.tan_half_fov_y * zoom,
            to_moon,
        };
        if self.debug_mode {
            return sample(self.camera.pose(), 1.0, None);
        }
        if let Some((pose, zoom, to_moon)) = self.space_pose(seconds, microseconds, cached) {
            return sample(pose, zoom, to_moon);
        }
        if let Some((pose, zoom)) = self.onboard_pose(seconds, microseconds, cached) {
            return sample(pose, zoom, None);
        }
        if self.pov_active() {
            if let Some((pose, zoom)) = self.window_pose(seconds as f64 + f64::from(microseconds) * 1.0e-6, cached) {
                let (pose, to_moon) = self.around_world(pose);
                return sample(pose, zoom, to_moon);
            }
        }
        match self.world {
            Body::Earth => sample(self.camera.pose(), 1.0, None),
            world => sample(planet_pose(&self.celestial_state, world, self.camera.pose()), 1.0, None),
        }
    }

    /// The view from a window over another world: in low orbit, or over a
    /// fixed place. The pose is about its centre, in units of which its
    /// equator's radius is 0.78, turned as the scene is.
    fn window_pose(&mut self, unix: f64, cached: &CachedProjection) -> Option<(CameraPose, f32)> {
        let celestial = self.celestial_state;
        let zoom = self.pov_zoom(cached);
        match self.view_mode {
            ViewMode::LowOrbit => {
                let orbit = self.low_orbit.filter(|orbit| orbit.body == self.world)?;
                let pitch = self.pov_pitch(orbit.height_km() * Ground::earthly(self.world), zoom, cached);
                let (offset, ahead) = orbit.at(&celestial, unix);
                let position = scale(j2000_to_scene(&celestial, offset), f64::from(SCENE_EARTH_RADIUS) / radius_km(self.world));
                Some((pov_pose(vec3(position), vec3(j2000_to_scene(&celestial, ahead)), self.pov_look.heading_degrees, pitch), zoom))
            }
            ViewMode::FixedPov { latitude, longitude, altitude_km } => {
                let ground = Ground::of(&celestial, self.world);
                let pitch = self.pov_pitch(f64::from(altitude_km) * Ground::earthly(self.world), zoom, cached);
                let position = ground.above(f64::from(latitude), f64::from(longitude), f64::from(altitude_km));
                let (_, north) = super::surface_frame(latitude, longitude);
                let pose = pov_pose(position, north, self.pov_look.heading_degrees, pitch);
                let turn = |a: Vec3| vec3(j2000_to_scene(&celestial, ground.to_j2000(v(a))));
                Some((CameraPose { position: turn(pose.position), forward: turn(pose.forward), right: turn(pose.right), up: turn(pose.up) }, zoom))
            }
            _ => None,
        }
    }

    /// A pose about the world's centre, in the scene that draws it, and the
    /// Moon's place from the camera when it is about that.
    fn around_world(&self, pose: CameraPose) -> (CameraPose, Option<Vec3>) {
        if self.world != Body::Moon {
            return (pose, None);
        }
        let (centre, _) = self.moon_frame();
        let from_centre = pose.position * (MOON_SCENE_RADIUS / SCENE_EARTH_RADIUS);
        (CameraPose { position: centre + from_centre, ..pose }, Some(from_centre * -1.0))
    }

    /// Where the camera is at a moment of the scene's time, and its lens:
    /// the view set up, or on the way to it.
    pub(super) fn view_at(&mut self, now: Instant, seconds: i64, microseconds: i32, cached: &CachedProjection) -> ViewSample {
        let live = self.live_view(seconds, microseconds, cached);
        if self.debug_mode {
            return live;
        }
        if let Some(mut gliding) = self.glide.take() {
            if gliding.seconds_left(now) > 0.0 {
                let celestial = self.celestial_state;
                let to = self.eye_of(&live, cached);
                let elapsed = now.saturating_duration_since(gliding.start).as_secs_f64();
                let moment = gliding.glide.at(elapsed, &celestial, &to);
                let drawn = gliding.glide.drawn(&celestial, moment.position);
                self.renderer.set_body_in_flight(drawn);
                self.renderer.set_flight_exposure(gliding.glide.stars(&celestial, moment.position).map(|share| share as f32));
                self.glide = Some(gliding);
                self.mark_interactive();
                return sample_of(&celestial, &moment, drawn, cached);
            }
            // There: from here on the view itself.
            self.renderer.set_flight_exposure(None);
            self.mark_interactive();
        }
        self.renderer.set_body_in_flight(self.scene_body());
        live
    }

    /// A view of the world it is about, against the stars.
    fn eye_of(&self, view: &ViewSample, cached: &CachedProjection) -> Eye {
        let celestial = &self.celestial_state;
        let drawn = self.scene_body();
        let offset = match view.to_moon {
            Some(to_moon) if self.world == Body::Moon =>
                scale(scene_to_j2000(celestial, v(to_moon)), -radius_km(drawn) / f64::from(SCENE_EARTH_RADIUS)),
            _ => sub(camera_j2000_km(celestial, drawn, view.pose.position), body_j2000_km(celestial, self.world)),
        };
        Eye {
            body: self.world,
            offset,
            forward: unit(scene_to_j2000(celestial, v(view.pose.forward))),
            up: unit(scene_to_j2000(celestial, v(view.pose.up))),
            lens: f64::from(view.tan_half_fov_x / cached.params.tan_half_fov_x.max(1.0e-6)).max(1.0e-6).ln(),
        }
    }

    // ----- moves

    /// The view as it is now and how it moves, for a move to begin in; None
    /// when nothing has been shown yet.
    pub(super) fn leave(&mut self) -> Option<Left> {
        if self.debug_mode || self.presented_view.is_none() {
            return None;
        }
        let cached = self.current_projection()?;
        let now = Instant::now();
        let (seconds, microseconds) = self.time.timestamp(now, unix_utc_timestamp(SystemTime::now())?);
        let celestial = self.sky_at(seconds, microseconds)?;
        self.celestial_state = celestial;
        self.last_astronomy_second = i64::MIN;
        let view = self.live_view(seconds, microseconds, &cached);
        let eye = self.eye_of(&view, &cached);
        if let Some(mut gliding) = self.glide.take().filter(|gliding| gliding.seconds_left(now) > 0.0) {
            const MOMENT: f64 = 1.0 / 60.0;
            let elapsed = now.saturating_duration_since(gliding.start).as_secs_f64();
            let [here, next] = [0.0, MOMENT].map(|later| gliding.glide.at(elapsed + later, &celestial, &eye));
            let world = gliding.glide.nearest(&celestial, here.position);
            let about = |moment: Moment| Eye {
                body: world,
                offset: sub(moment.position, body_j2000_km(&celestial, world)),
                forward: moment.forward,
                up: moment.up,
                lens: moment.lens,
            };
            let here = about(here);
            return Some(Left { eye: here, drift: Drift::between(&celestial, &here, &about(next), MOMENT) });
        }
        // The same view a second of the scene's time on.
        let rate = if self.time.is_live() { 1.0 } else if self.time.is_running() { self.time.rate } else { 0.0 };
        let drift = match self.sky.map(|(_, second)| second).filter(|_| rate.abs() > 1.0e-3) {
            Some(later) => {
                self.celestial_state = later;
                let view = self.live_view(seconds + 1, 0, &cached);
                let next = self.eye_of(&view, &cached);
                self.celestial_state = celestial;
                Drift::between(&celestial, &eye, &next, (1.0 - f64::from(microseconds) * 1.0e-6).max(1.0e-3) / rate)
            }
            None => Drift::default(),
        };
        Some(Left { eye, drift })
    }

    /// Goes to the view just set up: from `left` in a move, else at once.
    /// The seconds it takes.
    pub(super) fn come_from(&mut self, left: Option<Left>) -> f64 {
        self.flight = None;
        self.globe_turn = None;
        self.glide = None;
        self.mark_interactive();
        if let Some(glide) = left.and_then(|left| self.plan_glide(&left)) {
            let seconds = glide.seconds;
            self.glide = Some(Gliding { glide, start: Instant::now() });
            return seconds;
        }
        self.renderer.set_flight_exposure(None);
        self.renderer.set_body(self.scene_body());
        self.renderer.snap_exposure();
        0.0
    }

    fn plan_glide(&mut self, left: &Left) -> Option<Glide> {
        let cached = self.current_projection()?;
        let (seconds, microseconds) = self.time.timestamp(Instant::now(), unix_utc_timestamp(SystemTime::now())?);
        let celestial = self.sky_at(seconds, microseconds)?;
        self.celestial_state = celestial;
        self.last_astronomy_second = i64::MIN;
        let view = self.live_view(seconds, microseconds, &cached);
        Some(Glide::new(&celestial, left.eye, left.drift, self.eye_of(&view, &cached)))
    }

    // ----- where to

    /// To `body`, whole, from wherever the camera is (at once before the
    /// first frame).
    pub(super) fn fly_to_body(&mut self, body: Body) -> String {
        let whole = matches!(self.view_mode, ViewMode::Globe | ViewMode::Moon) && self.world == body;
        if whole || (body == Body::Earth && self.world == body) {
            return format!("ok body {}", body.name());
        }
        if let Err(error) = self.known(body) {
            return error;
        }
        let left = self.leave();
        self.leave_artemis_time();
        self.set_whole(body, left.as_ref());
        let seconds = self.come_from(left);
        format!("ok body {} flight_seconds={seconds:.1}", body.name())
    }

    fn known(&self, body: Body) -> Result<(), String> {
        match crate::solar_system::position_km(&self.celestial_state, body) {
            Some(_) => Ok(()),
            None => Err(format!("error body {} has no known orbit (run pipeline/ephemeris_kit.py)", body.name())),
        }
    }

    /// Switch at once, to the view a flight would end in.
    pub(super) fn switch_body_now(&mut self, body: Body) -> String {
        if let Err(error) = self.known(body) {
            return error;
        }
        self.leave_artemis_time();
        self.set_whole(body, None);
        self.come_from(None);
        format!("ok body {}", body.name())
    }

    /// The whole globe of `body`, from the side a visit comes to.
    fn set_whole(&mut self, body: Body, left: Option<&Left>) {
        let celestial = self.celestial_state;
        let from = left.map_or_else(|| match body {
            Body::Earth => scene_to_j2000(&celestial, [1.0, 0.0, 0.0]),
            _ => unit(scale(body_j2000_km(&celestial, body), -1.0)),
        }, |left| scale(left.toward(&celestial, body), -1.0));
        let direction = arrival_direction(&celestial, body, from);
        self.set_globe(body, direction, arrival_radii(body));
    }

    /// The orbit camera over the point of `body` in `direction` (J2000) from
    /// its centre, `radii` from it.
    pub(super) fn set_globe(&mut self, body: Body, direction: V, radii: f64) {
        let celestial = self.celestial_state;
        self.world = body;
        self.low_orbit = None;
        self.view_before_globe = None;
        if body == Body::Moon {
            // Its camera counts from the Earth's direction (moon_frame).
            let (_, [x, y, z]) = self.moon_frame();
            let towards = j2000_to_scene(&celestial, scale(direction, -1.0));
            let forward = [dot(towards, v(x)), dot(towards, v(y)), dot(towards, v(z))];
            self.moon_camera = moon_orbit_camera();
            self.moon_camera.set_orbit_angles(forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].clamp(-1.0, 1.0).asin().to_degrees() as f32);
            self.moon_camera.set_distance_scale_immediate(radii as f32);
            self.fixed_camera = false;
            self.view_mode = ViewMode::Moon;
            return;
        }
        let (yaw, pitch) = if body == Body::Earth {
            let forward = unit(j2000_to_scene(&celestial, scale(direction, -1.0)));
            (forward[1].atan2(forward[0]).to_degrees() as f32, forward[2].asin().to_degrees() as f32)
        } else {
            planet_angles(&celestial, body, direction)
        };
        self.camera.set_base_orbit_direction(Vec3::X);
        self.camera.set_orbit_angles(yaw, pitch);
        self.camera.set_distance_scale_immediate(radii as f32);
        self.view_mode = ViewMode::Globe;
        self.fixed_camera = true;
    }

    /// The view the ISS has, at `world`: aboard the ISS at the Earth, else
    /// in a low orbit (over `over`, a J2000 direction, if that is lit).
    pub(super) fn set_orbit_view(&mut self, world: Body, left: Option<&Left>, over: Option<V>) {
        self.world = world;
        self.fixed_camera = false;
        self.view_before_globe = None;
        self.pov_look = PovLook::default();
        if world == Body::Earth {
            self.low_orbit = None;
            self.view_mode = ViewMode::Onboard;
            return;
        }
        let celestial = self.celestial_state;
        let incoming = left.map(|left| left.toward(&celestial, world));
        self.low_orbit = Some(LowOrbit::new(&celestial, world, self.scene_unix(), Wish { incoming, over }));
        self.view_mode = ViewMode::LowOrbit;
    }

    /// The point of the world the camera looks at, as a J2000 direction.
    pub(super) fn view_centre_j2000(&self) -> Option<V> {
        let focus = self.cached_projection.as_ref()?.focus;
        let (latitude, longitude) = self.pick_global(focus)?;
        Some(Ground::of(&self.celestial_state, self.world).direction_j2000(latitude, longitude))
    }

    /// Down to a low orbit of the world the view is of, or of `body`.
    pub(super) fn go_to_orbit(&mut self, body: Option<Body>, instant: bool) -> String {
        let world = body.unwrap_or(self.world);
        if let Err(error) = self.known(world) {
            return error;
        }
        let over = self.view_centre_j2000().filter(|_| world == self.world && self.glide.is_none());
        let left = if instant { None } else { self.leave() };
        self.leave_artemis_time();
        self.set_orbit_view(world, left.as_ref(), over);
        let seconds = self.come_from(left);
        format!("ok camera=live view={} body={} flight_seconds={seconds:.1}", if world == Body::Earth { "iss" } else { "orbit" }, world.name())
    }
}

/// A moment of a move, in the scene of `drawn`.
fn sample_of(celestial: &CelestialState, moment: &Moment, drawn: Body, cached: &CachedProjection) -> ViewSample {
    let per_km = f64::from(SCENE_EARTH_RADIUS) / radius_km(drawn);
    let place = |from: V| vec3(scale(j2000_to_scene(celestial, from), per_km));
    let forward = vec3(j2000_to_scene(celestial, moment.forward)).normalized();
    let right = vec3(j2000_to_scene(celestial, moment.up)).cross(forward).normalized();
    let zoom = moment.lens.exp() as f32;
    ViewSample {
        pose: CameraPose { position: place(sub(moment.position, body_j2000_km(celestial, drawn))), forward, right, up: forward.cross(right).normalized() },
        tan_half_fov_x: cached.params.tan_half_fov_x * zoom,
        tan_half_fov_y: cached.params.tan_half_fov_y * zoom,
        to_moon: (drawn == Body::Earth).then(|| place(sub(body_j2000_km(celestial, Body::Moon), moment.position))),
    }
}
