use std::{
    collections::BTreeMap,
    env,
    time::{Duration, Instant, SystemTime},
};

#[cfg(unix)]
use wayland_client::{
    protocol::{wl_compositor::WlCompositor, wl_display::WlDisplay, wl_output::WlOutput, wl_surface::WlSurface},
    QueueHandle,
};
#[cfg(unix)]
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1::ZxdgOutputV1,
};
#[cfg(unix)]
use wayland_protocols_wlr::{
    layer_shell::v1::client::{zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1},
    output_power_management::v1::client::{
        zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1, zwlr_output_power_v1::ZwlrOutputPowerV1,
    },
};

use crate::{
    astronomy::{
        celestial_state, CelestialState, ASTRONOMICAL_UNIT_KM, EARTH_EQUATORIAL_RADIUS_KM,
        MOON_RADIUS_KM, SUN_RADIUS_KM,
    },
    camera::{
        horizon_dip_degrees, pov_pose, CameraPose, DesktopLayout, GlobalProjection,
        LogicalRect as CameraRect, OrbitCamera, OutputGeometry, OutputTransform, PixelSize,
        PovLook, ProjectionParameters, Vec2, Vec3, POV_MAX_FOV_DEGREES, POV_MIN_FOV_DEGREES,
        SCENE_EARTH_RADIUS,
    },
    debug_scenes::{self, DebugScene},
    ipc,
    body::Body,
    orbit::{unix_utc_timestamp, IssTracker},
    vulkan::{FrameUniforms, LogicalRect, OutputView, Renderer, RendererResult},
};

#[cfg(windows)]
pub mod win32;
#[cfg(target_family = "wasm")]
pub mod web;
#[cfg(unix)]
pub mod x11;
mod control;
mod glide;
mod ground;
#[cfg_attr(not(unix), path = "wayland/hypr_ipc_none.rs")]
mod hypr_ipc;
mod layer_fade;
mod low_orbit;
mod moves;
mod pace;
#[cfg(unix)]
mod shell;
mod smooth;
mod space;
mod travel;
mod visibility;

/// Calls `changed` (from another thread) whenever Hyprland reports that a
/// workspace, a window or a fullscreen state changed, until it returns
/// false. False when there is nothing to watch: another compositor, or
/// EARTH_NATIVE_DRAW_HIDDEN set (every frame is then drawn whole anyway).
pub fn watch_compositor_events(changed: impl Fn() -> bool + Send + 'static) -> bool {
    std::env::var_os("EARTH_NATIVE_DRAW_HIDDEN").is_none() && hypr_ipc::watch_events(changed)
}

// The idle cadence's ceiling (IDLE_MIN_INTERVAL), as a rate: only the tests name it.
#[cfg(test)]
const IDLE_FRAME_RATE: u32 = 15;
// Riding the ISS the ground moves continuously (~16-39 px/s on a 3440 px
// monitor); 20 fps steps it by ~1-2 px, a third less GPU work than 30.
const ONBOARD_FRAME_RATE: u32 = 12;
// The globe's own motion is gated below; this cadence only animates
// lightning flashes and aurora drift (was 15 fps).
const WEATHER_ANIMATION_FRAME_RATE: u32 = 8;
/// Control-mode look-around from the window, at the default 78 degree lens
/// (scaled with the field of view so zoomed-in views turn finer).
const POV_DRAG_DEGREES_PER_PIXEL: f32 = 0.05;
const POV_KEY_DEGREES_PER_SECOND: f32 = 30.0;
/// Control-mode WASD flight over the Earth: ground speed in altitudes per
/// second (~420 km/s from the ISS), Shift for FLY_BOOST times that. It moves
/// only while a key is held.
const FLY_ALTITUDES_PER_SECOND: f64 = 1.0;
const FLY_BOOST: f32 = 4.0;
/// WASD on the globe orbits this many times faster than the arrow keys.
const FLY_ORBIT_AXIS: f32 = 2.5;
const INTERACTIVE_FRAME_RATE: u32 = 30;
const DEBUG_FRAME_RATE: u32 = 10;
/// A move of the camera has this much of the GPU's time while it lasts.
const GLIDE_GPU_SHARE: f32 = 0.9;
/// In a low orbit of another world the ground moves on by at most this much
/// a frame (px), at up to this rate, in at most this much of the GPU's time.
const LOW_ORBIT_STEP_PX: f32 = 0.67;
const LOW_ORBIT_MAX_FRAME_RATE: f32 = 40.0;
const LOW_ORBIT_GPU_SHARE: f32 = 0.35;
const INTERACTIVE_GRACE: Duration = Duration::from_secs(2);
// Motion-adaptive idle (knob 5): skip presents while the accumulated
// projected drift since the last present stays sub-pixel. Structural changes
// keep using `dirty`; only continuous motion (camera easing, ISS tracking,
// the 1 Hz celestial refresh) is gated by this crossing.
const IDLE_MOTION_THRESHOLD_PX: f32 = 0.5;
const IDLE_MIN_INTERVAL: Duration = Duration::from_millis(66);
const IDLE_MAX_INTERVAL: Duration = Duration::from_secs(1);
const LIVE_INITIAL_DISTANCE_SCALE: f32 = 7.3;
const LIVE_FOCUS_Y_OFFSET_FRACTION: f32 = 0.01;
// Motion-adaptive cadence: while the picture moves (the globe following the
// ISS, a long lens from the window, a zoom easing in) every mode presents
// often enough that the image steps at most MOTION_STEP_PX a frame, up to
// MOTION_MAX_FRAME_RATE and within MOTION_GPU_SHARE of the GPU's time. The
// mode rates above are the floors. Zoomed to 500 km on the globe the ground
// crosses the 3440 px monitor at ~95 px/s, which the 8 fps weather cadence
// stepped 12 px a frame. Rates come from a ladder that divides 60, 120 and
// 240 Hz refreshes, so frames hold for an even number of refreshes.
const MOTION_STEP_PX: f32 = 2.0;
const MOTION_MAX_FRAME_RATE: u32 = 60;
const MOTION_GPU_SHARE: f32 = 0.5;
const MOTION_FRAME_RATES: [u32; 8] = [10, 12, 15, 20, 24, 30, 40, 60];

fn frame_interval(frame_rate: u32) -> Duration {
    Duration::from_nanos(1_000_000_000 / u64::from(frame_rate))
}

/// The whole frames per second an interval amounts to (0 for none).
fn frame_rate_of(interval: Duration) -> u32 {
    let seconds = interval.as_secs_f64();
    if seconds > 0.0 { (1.0 / seconds).round() as u32 } else { 0 }
}

/// The ladder rate that steps `rate_px_per_s` by at most MOTION_STEP_PX a
/// frame (the fastest rung `max_frame_rate` allows when none does), or 0
/// when the picture is that slow at the lowest rung.
fn motion_frame_rate(rate_px_per_s: f32, max_frame_rate: f32) -> u32 {
    if !(rate_px_per_s.is_finite() && rate_px_per_s > 0.0) {
        return 0;
    }
    let needed = rate_px_per_s / MOTION_STEP_PX;
    if needed <= MOTION_FRAME_RATES[0] as f32 {
        return 0;
    }
    let allowed = max_frame_rate.min(MOTION_MAX_FRAME_RATE as f32);
    let affordable = MOTION_FRAME_RATES
        .iter()
        .copied()
        .take_while(|&rate| rate as f32 <= allowed)
        .last()
        .unwrap_or(0);
    MOTION_FRAME_RATES
        .iter()
        .copied()
        .find(|&rate| rate as f32 >= needed)
        .unwrap_or(affordable)
        .min(affordable)
}

/// The rung to draw at now, `current` while it is still about right: a speed
/// that swings around a rung's edge flipped the cadence between two rungs
/// every few seconds, and a cadence that keeps changing shows more than
/// either of them.
fn held_motion_frame_rate(current: u32, rate_px_per_s: f32, max_frame_rate: f32) -> u32 {
    let rung = |factor: f32| motion_frame_rate(rate_px_per_s * factor, max_frame_rate);
    if (rung(0.88)..=rung(1.12)).contains(&current) { current } else { rung(1.0) }
}

/// What a frame shows: the camera and its projection tangents.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ViewSample {
    pose: CameraPose,
    tan_half_fov_x: f32,
    tan_half_fov_y: f32,
    /// From the camera to the Moon's centre (scene units) where that is
    /// known better than from its place about the Earth: near the Moon.
    to_moon: Option<Vec3>,
}

/// Where the point view `a` shows at canvas NDC `ndc` (y up) appears in view
/// `b`, in NDC: a ground point stays put on the Earth, so the camera's
/// travel counts (parallax), a sky point is at infinity. None when it falls
/// behind view `b`'s camera.
fn reprojected_ndc(a: &ViewSample, b: &ViewSample, ndc: Vec2) -> Option<Vec2> {
    let ray = (a.pose.forward
        + a.pose.right * (ndc.x * a.tan_half_fov_x)
        + a.pose.up * (ndc.y * a.tan_half_fov_y))
        .normalized();
    let origin = a.pose.position;
    let half_b = origin.dot(ray);
    let c = origin.length_squared() - SCENE_EARTH_RADIUS * SCENE_EARTH_RADIUS;
    let discriminant = half_b * half_b - c;
    let offset = if c > 0.0 && discriminant >= 0.0 && half_b < 0.0 {
        origin + ray * (-half_b - discriminant.sqrt()) - b.pose.position
    } else {
        ray
    };
    let depth = offset.dot(b.pose.forward);
    if depth <= 1.0e-6 {
        return None;
    }
    Some(Vec2::new(
        offset.dot(b.pose.right) / (depth * b.tan_half_fov_x),
        offset.dot(b.pose.up) / (depth * b.tan_half_fov_y),
    ))
}

/// The largest step (physical px) on one output from view `a` to view `b`,
/// over a 3x3 grid.
fn output_motion_px(output: &OutputState, a: &ViewSample, b: &ViewSample, cached: &CachedProjection) -> f32 {
    let size = cached.bounds.size;
    if a == b || !(size.x > 0.0 && size.y > 0.0) {
        return 0.0;
    }
    let Some(rect) = output.logical_rect() else { return 0.0 };
    let half = size * (0.5 * output.scale_factor() as f32);
    let mut motion = 0.0_f32;
    for fy in [0.02, 0.5, 0.98] {
        for fx in [0.02, 0.5, 0.98] {
            let x = rect.origin.x + fx * rect.size.x;
            let y = rect.origin.y + fy * rect.size.y;
            let ndc = Vec2::new(
                2.0 * (x - cached.focus.x) / size.x,
                2.0 * (cached.focus.y - y) / size.y,
            );
            let step = match reprojected_ndc(a, b, ndc) {
                Some(moved) => ((moved.x - ndc.x) * half.x).hypot((moved.y - ndc.y) * half.y),
                None => 2.0 * half.x.max(half.y),
            };
            motion = motion.max(step);
        }
    }
    motion
}

/// Rolling count of actually-rendered frames over the last whole second.
/// `status` already reports the *target* frame rate; a compositor/GPU stall
/// (slow fence waits, starved swapchain acquires) only shows up as the
/// measured cadence falling behind that target.
#[derive(Debug)]
struct FrameCadence {
    frames: u32,
    measured_per_second: u32,
    window_started: Instant,
}

impl FrameCadence {
    fn new(started: Instant) -> Self {
        Self {
            frames: 0,
            measured_per_second: 0,
            window_started: started,
        }
    }

    fn record_render(&mut self, now: Instant) {
        let elapsed = now.duration_since(self.window_started);
        if elapsed >= Duration::from_secs(1) {
            self.measured_per_second = (self.frames as f64 / elapsed.as_secs_f64()).round() as u32;
            self.frames = 0;
            self.window_started = now;
        }
        self.frames += 1;
    }

    /// Frames a second as last measured, or as counted since when nothing
    /// was drawn for two seconds (every output covered: the last measure
    /// would stand for ever).
    fn per_second(&self, now: Instant) -> u32 {
        let elapsed = now.saturating_duration_since(self.window_started);
        if elapsed >= Duration::from_secs(2) {
            (self.frames as f64 / elapsed.as_secs_f64()).round() as u32
        } else {
            self.measured_per_second
        }
    }
}

const MEAN_SUN_DISTANCE_EARTH_RADII: f64 = ASTRONOMICAL_UNIT_KM / EARTH_EQUATORIAL_RADIUS_KM;
const MEAN_MOON_DISTANCE_EARTH_RADII: f64 = 384_400.0 / EARTH_EQUATORIAL_RADIUS_KM;
const IDENTITY_MATRIX_3: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

#[derive(Default)]
struct OutputState {
    #[cfg(unix)]
    output: Option<WlOutput>,
    #[cfg(unix)]
    xdg_output: Option<ZxdgOutputV1>,
    name: Option<String>,
    mode: PixelSize,
    /// Seconds between two of its refreshes, once known.
    refresh: Option<f64>,
    scale: i32,
    transform: OutputTransform,
    logical_position: Option<Vec2>,
    logical_size: Option<Vec2>,
}

impl OutputState {
    fn scale_factor(&self) -> i32 {
        self.scale.max(1)
    }

    fn fallback_geometry(&self) -> Option<OutputGeometry> {
        if self.mode.is_empty() {
            return None;
        }
        Some(OutputGeometry::new(
            self.logical_position.unwrap_or(Vec2::ZERO),
            self.mode,
            self.scale_factor() as f32,
            self.transform,
        ))
    }

    fn logical_rect(&self) -> Option<CameraRect> {
        if let (Some(position), Some(size)) = (self.logical_position, self.logical_size) {
            return CameraRect::new(position, size).ok();
        }
        self.fallback_geometry()?.logical_rect().ok()
    }
}

struct LayerState {
    #[cfg(unix)]
    surface: WlSurface,
    #[cfg(unix)]
    layer_surface: ZwlrLayerSurfaceV1,
    configured_width: u32,
    configured_height: u32,
}

#[derive(Default)]
struct PointerState {
    output_id: Option<u32>,
    last_position: Option<(f64, f64)>,
    dragging: bool,
}

/// The live view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewMode {
    /// A camera aboard the ISS (SGP4 position and flight direction), the
    /// default: the Earth as the Earth Observation photographs show it.
    Onboard,
    /// The whole globe from far away, centred under the ISS.
    Globe,
    /// A fixed onboard-style viewpoint over a place of the world
    /// (`NativeApp::world`) one is at.
    FixedPov { latitude: f32, longitude: f32, altitude_km: f32 },
    /// The view the ISS has, at another world: from a low orbit of it.
    LowOrbit,
    /// Orbiting the Moon (drag, zoom), in a frame that keeps the Earth where
    /// it is: by default on the far side 8 282 km from its centre, the Earth
    /// setting behind its limb, as Artemis II saw it.
    Moon,
    /// Aboard Orion on Artemis II's flown path (April 2-10, 2026), looking
    /// at the Moon; drag looks around, zoom changes the lens.
    Artemis,
}

/// The Moon's radius in scene units (Earth 0.78).
const MOON_SCENE_RADIUS: f32 = SCENE_EARTH_RADIUS * (1_737.4 / 6_378.137);
/// The Moon camera's default: Orion's closest approach, 8 282 km from the
/// centre (4.77 lunar radii), on the far side, the Earth just past the limb.
const MOON_VIEW_DISTANCE_RADII: f32 = 8_282.0 / 1_737.4;
const MOON_VIEW_YAW_DEGREES: f32 = 13.0;
const MOON_VIEW_PITCH_DEGREES: f32 = 4.0;

fn moon_orbit_camera() -> OrbitCamera {
    let mut camera = OrbitCamera::new(MOON_SCENE_RADIUS);
    camera.set_orbit_angles(MOON_VIEW_YAW_DEGREES, MOON_VIEW_PITCH_DEGREES);
    camera.set_distance_scale_immediate(MOON_VIEW_DISTANCE_RADII);
    camera
}

/// The crew's Nikon D5 with the 80-400 mm zoom spans 25 degrees down to
/// 5.2 across: the Orion view's lens reaches 2 degrees.
const ARTEMIS_MIN_FOV_DEGREES: f32 = 2.0;

/// Orion's window lens: ~50 mm on full frame looks across ~40 degrees.
fn artemis_default_look() -> PovLook {
    PovLook { heading_degrees: 0.0, pitch_degrees: Some(0.0), fov_degrees: 46.0 }
}

/// Cached [`GlobalProjection::parameters`] output plus the resolved focus point.
/// Both derive from the desktop bounds, the focus-output name, and the debug
/// flag, so they are recomputed only when those inputs change instead of once
/// per frame. Tan/aspect math lives in [`GlobalProjection::new`]; this only
/// memoizes its result.
#[derive(Clone, Debug, PartialEq)]
struct CachedProjection {
    bounds: CameraRect,
    params: ProjectionParameters,
    focus: Vec2,
    /// Logical size of the monitor the view is centred on.
    focus_size: Vec2,
    focus_output_name: String,
    debug_mode: bool,
}

pub struct NativeApp {
    // Rust drops fields in declaration order. Vulkan must release every
    // VkSurfaceKHR while its wl_surface and wl_display proxies are still live.
    renderer: Renderer,
    // Xorg frontend (None under Wayland). Declared after the renderer so the
    // Vulkan surfaces go before their X windows and connection.
    #[cfg(unix)]
    x11: Option<x11::X11Parts>,
    #[cfg(windows)]
    win32: Option<win32::Win32Parts>,
    #[cfg(target_family = "wasm")]
    web: web::WebParts,
    // Wayland frontend (None under Xorg).
    #[cfg(unix)]
    display: Option<WlDisplay>,
    #[cfg(unix)]
    queue_handle: Option<QueueHandle<Self>>,
    #[cfg(unix)]
    compositor: Option<WlCompositor>,
    #[cfg(unix)]
    layer_shell: Option<ZwlrLayerShellV1>,
    #[cfg(unix)]
    xdg_output_manager: Option<ZxdgOutputManagerV1>,
    #[cfg(unix)]
    output_power_manager: Option<ZwlrOutputPowerManagerV1>,
    #[cfg(unix)]
    output_powers: BTreeMap<u32, ZwlrOutputPowerV1>,
    outputs: BTreeMap<u32, OutputState>,
    layers: BTreeMap<u32, LayerState>,
    layer_fade: layer_fade::LayerFadeWatch,
    /// Which parts of each output opaque windows cover (visibility.rs).
    visibility: visibility::Visibility,
    /// Bits a channel of each monitor by name, as last read.
    colour_depths: Vec<(String, u32)>,
    /// The frames made between rendered ones, and when each output's next
    /// frame is due (smooth.rs).
    smooth: smooth::Smooth,
    /// A window uncovered the wallpaper: draw before the frame timer fires.
    render_wake: bool,
    /// More of the wallpaper may show than the last frame drew. (`dirty`
    /// says that the picture itself changed.)
    uncovered: bool,
    /// Hyprland reported a change: when (until the next frame is drawn),
    /// when its window list was last read for one, and when to read it
    /// again after a burst of events.
    wake_asked: Option<Instant>,
    compositor_polled: Option<Instant>,
    compositor_repoll: Option<Instant>,
    /// How long the last such frame took to come, and how many events came.
    last_wake_ms: f32,
    compositor_events: u64,
    /// Counts the times the control panel was found stranded invisible
    /// (layer_fade.rs); the panel maps afresh when it changes.
    panel_remap: u32,
    /// Every output has been wholly covered since then.
    covered_since: Option<Instant>,
    camera: OrbitCamera,
    /// The Moon view's orbit (`ViewMode::Moon`), in lunar radii.
    moon_camera: OrbitCamera,
    /// Look offsets from the Moon (or the Earth) and lens aboard Orion
    /// (`ViewMode::Artemis`).
    artemis_look: PovLook,
    artemis_at_earth: bool,
    /// Entering the Artemis view moved the clock to the flyby: leaving it
    /// returns to live time.
    artemis_moved_time: bool,
    fixed_camera: bool,
    /// The world the view is of. (The renderer draws its scene: the Earth's
    /// for the Moon too, and during a flight that of the nearer world.)
    world: Body,
    /// What the live view shows; `camera` over IPC switches it.
    view_mode: ViewMode,
    /// The orbit of `ViewMode::LowOrbit`.
    low_orbit: Option<low_orbit::LowOrbit>,
    /// The close view C left for the wide one, which C returns to.
    view_before_globe: Option<ViewMode>,
    pov_look: PovLook,
    /// Pitch the "auto" framing last chose, so looking around starts there.
    pov_auto_pitch: f32,
    /// Last onboard state, for status.
    iss_state: Option<crate::orbit::IssState>,
    iss: IssTracker,
    desktop: Option<DesktopLayout>,
    pointer: PointerState,
    controlled_output: Option<u32>,
    keyboard_yaw: f32,
    keyboard_pitch: f32,
    /// Held WASD keys (W, A, S, D) and Shift, for control-mode flight.
    fly_keys: [bool; 4],
    shift_held: bool,
    ctrl_held: bool,
    interactive_until: Instant,
    last_tick: Instant,
    last_render_ms: f32,
    frame_cadence: FrameCadence,
    /// The scene's clock: live, paused or running at a rate (control.rs).
    time: control::TimeControl,
    /// A camera flight or a globe turn in progress (control.rs).
    flight: Option<control::Flight>,
    globe_turn: Option<control::GlobeTurn>,
    /// The move to the view set up, while it lasts (moves.rs).
    glide: Option<moves::Gliding>,
    /// The sky at the second going on and the next, where it is followed
    /// between them (`follow_sky`).
    sky: Option<(CelestialState, CelestialState)>,
    /// Place names for search, fly-to and "what is here" (places.rs).
    gazetteer: Option<crate::places::Gazetteer>,
    /// The gazetteer while it loads on its own thread (0.3 s at start).
    gazetteer_loading: Option<std::sync::mpsc::Receiver<crate::places::Gazetteer>>,
    weather_sample: Option<control::WeatherSample>,
    /// Typical-day clouds for dates far from now (control.rs).
    climate: control::ClimateClouds,
    control_cache: control::ControlCache,
    /// Panels listening on the socket (`{"cmd":"subscribe"}`).
    subscribers: Vec<control::Subscriber>,
    active_unix_seconds: i64,
    last_astronomy_second: i64,
    last_astronomy_error: Option<String>,
    celestial_state: CelestialState,
    dirty: bool,
    // Output events only mark the desktop layout stale; the recompute and the
    // renderer viewport updates are applied once at the top of render_frame,
    // so a hotplug burst no longer repeats the layout/projection work per event.
    layout_dirty: bool,
    // Last presented view plus the motion gate (knob 5). `prev_*` is the
    // previous timer sample for the drift-rate estimate (which also sets the
    // motion-adaptive cadence); `presented_*` is the last actually presented
    // frame the skip threshold measures against. `idle_interval` arms the
    // event-loop timer to the predicted threshold crossing so wakeups also
    // drop with presents.
    // Both views as over the world's own ground (ground.rs).
    presented_view: Option<ViewSample>,
    presented_sun: [f32; 3],
    presented_moon: [f32; 3],
    prev_view: Option<ViewSample>,
    prev_sun: [f32; 3],
    prev_moon: [f32; 3],
    prev_sample_at: Option<Instant>,
    motion_rate_px_per_s: f32,
    /// The rung of MOTION_FRAME_RATES that rate asks for (0: none).
    motion_rung: u32,
    renderer_clean: bool,
    idle_interval: Duration,
    stopping: bool,
    // Memoized GlobalProjection parameters + focus point, keyed on the desktop
    // bounds, focus_output_name, and debug_mode. Recomputed only when one of
    // those inputs changes; render_frame reads the cache when clean.
    cached_projection: Option<CachedProjection>,
    celestial_sun: Option<[f32; 3]>,
    celestial_moon: Option<[f32; 3]>,
    celestial_sun_distance_earth_radii: Option<f32>,
    celestial_moon_distance_earth_radii: Option<f32>,
    focus_output_name: String,
    debug_mode: bool,
    debug_scene_index: usize,
    debug_scene_started: Instant,
    debug_scene: DebugScene,
    /// 1 Hz memoized solar-system point list so ISS/Globe steady-state avoids
    /// iterating all 484 ephemeris/Kepler bodies on every 20-30 Hz frame.
    cached_body_points: Option<CachedBodyPoints>,
}

struct CachedBodyPoints {
    unix_seconds: i64,
    body: crate::body::Body,
    forward: [f32; 3],
    pixel_angle: f32,
    points: [crate::vulkan::BodyPoint; crate::vulkan::MAX_BODY_POINTS],
    count: u32,
}

fn sun_overhead_env() -> bool {
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| std::env::var_os("EARTH_NATIVE_SUN_OVERHEAD").is_some())
}

impl NativeApp {
    #[cfg(unix)]
    pub fn new_wayland(display: WlDisplay, queue_handle: QueueHandle<Self>, renderer: Renderer, debug_mode: bool) -> RendererResult<Self> {
        let mut app = Self::new(renderer, debug_mode)?;
        app.display = Some(display);
        app.queue_handle = Some(queue_handle);
        Ok(app)
    }

    /// An app without windows yet: `attach` of a frontend (x11.rs, win32.rs)
    /// makes them.
    pub fn new(renderer: Renderer, debug_mode: bool) -> RendererResult<Self> {
        let now = Instant::now();
        let (unix_seconds, _) = unix_utc_timestamp(SystemTime::now())
            .ok_or("system time is outside the supported Unix timestamp range")?;
        let initial_celestial_state = celestial_state(unix_seconds)?;
        let mut app = Self {
            renderer,
            #[cfg(unix)]
            x11: None,
            #[cfg(windows)]
            win32: None,
            #[cfg(target_family = "wasm")]
            web: web::WebParts::default(),
            #[cfg(unix)]
            display: None,
            #[cfg(unix)]
            queue_handle: None,
            #[cfg(unix)]
            compositor: None,
            #[cfg(unix)]
            layer_shell: None,
            #[cfg(unix)]
            xdg_output_manager: None,
            #[cfg(unix)]
            output_power_manager: None,
            #[cfg(unix)]
            output_powers: BTreeMap::new(),
            outputs: BTreeMap::new(),
            layers: BTreeMap::new(),
            layer_fade: layer_fade::LayerFadeWatch::new(now),
            visibility: visibility::Visibility::new(now),
            colour_depths: Vec::new(),
            smooth: smooth::Smooth::new(),
            render_wake: false,
            uncovered: false,
            wake_asked: None,
            compositor_polled: None,
            compositor_repoll: None,
            last_wake_ms: 0.0,
            compositor_events: 0,
            panel_remap: 0,
            covered_since: None,
            camera: OrbitCamera::new(SCENE_EARTH_RADIUS),
            moon_camera: moon_orbit_camera(),
            artemis_look: artemis_default_look(),
            artemis_at_earth: false,
            artemis_moved_time: false,
            fixed_camera: false,
            world: Body::Earth,
            view_mode: ViewMode::Onboard,
            low_orbit: None,
            view_before_globe: None,
            pov_look: PovLook::default(),
            pov_auto_pitch: 0.0,
            iss_state: None,
            iss: IssTracker::new(),
            desktop: None,
            pointer: PointerState::default(),
            presented_view: None,
            presented_sun: [0.0; 3],
            presented_moon: [0.0; 3],
            prev_view: None,
            prev_sun: [0.0; 3],
            prev_moon: [0.0; 3],
            prev_sample_at: None,
            motion_rate_px_per_s: 0.0,
            motion_rung: 0,
            renderer_clean: true,
            idle_interval: IDLE_MIN_INTERVAL,
            controlled_output: None,
            keyboard_yaw: 0.0,
            keyboard_pitch: 0.0,
            fly_keys: [false; 4],
            shift_held: false,
            ctrl_held: false,
            interactive_until: now,
            last_tick: now,
            last_render_ms: 0.0,
            frame_cadence: FrameCadence::new(now),
            time: control::TimeControl::live(),
            flight: None,
            globe_turn: None,
            glide: None,
            sky: None,
            gazetteer: None,
            gazetteer_loading: Some(control::load_gazetteer_in_background()),
            weather_sample: None,
            climate: control::ClimateClouds::load(),
            control_cache: control::ControlCache::default(),
            subscribers: Vec::new(),
            active_unix_seconds: unix_seconds,
            last_astronomy_second: unix_seconds,
            last_astronomy_error: None,
            celestial_state: initial_celestial_state,
            dirty: true,
            layout_dirty: false,
            cached_projection: None,
            stopping: false,
            celestial_sun: None,
            celestial_moon: None,
            celestial_sun_distance_earth_radii: None,
            celestial_moon_distance_earth_radii: None,
            // Empty selects the largest monitor (see `focus_point`).
            focus_output_name: env::var("EARTH_NATIVE_FOCUS_OUTPUT").unwrap_or_default(),
            debug_mode,
            debug_scene_index: 0,
            debug_scene_started: now,
            debug_scene: debug_scenes::scene(0),
            cached_body_points: None,
        };
        app.camera
            .set_distance_scale_immediate(LIVE_INITIAL_DISTANCE_SCALE);
        app.init_cloud_look();
        if debug_mode {
            app.apply_debug_scene();
        }
        Ok(app)
    }

    pub fn request_stop(&mut self) {
        self.stopping = true;
    }

    pub fn stopping(&self) -> bool {
        self.stopping
    }

    /// Must run before calloop drops its Wayland connection.
    pub fn shutdown_renderer(&mut self) {
        self.renderer.destroy_outputs();
    }

    /// Every output awake is wholly covered: how long until one is due its
    /// refresh (None: something shows, the usual cadence applies).
    fn covered_idle(&self) -> Option<Duration> {
        if self.debug_mode || self.is_interactive(Instant::now()) {
            return None;
        }
        #[cfg(windows)]
        if let Some(win32) = self.win32.as_ref() {
            return win32.idle();
        }
        self.visibility.idle_for(Instant::now(),
            self.layers.keys().copied().filter(|id| !self.renderer.output_suspended(*id)))
    }

    fn window_count(&self) -> usize {
        #[cfg(unix)]
        return self.x11.as_ref().map_or(self.layers.len(), x11::X11Parts::window_count);
        #[cfg(not(unix))]
        self.outputs.len()
    }

    /// Whether the compositor says when frames appear and what covers them.
    fn on_wayland(&self) -> bool {
        #[cfg(unix)]
        return self.display.is_some();
        #[cfg(not(unix))]
        false
    }

    /// Looks after the wallpaper's own windows; the time until this wants to
    /// run again.
    #[cfg(windows)]
    pub fn visibility_tick(&mut self) -> Duration {
        self.win32_check_windows();
        Duration::from_secs(1)
    }

    /// Wallpaper Engine pauses the page when nothing of it shows.
    #[cfg(target_family = "wasm")]
    pub fn visibility_tick(&mut self) -> Duration {
        Duration::from_secs(1)
    }

    /// Hyprland reported that a workspace, a window or a fullscreen state
    /// changed (wayland/hypr_ipc.rs): the wallpaper may have come into view.
    /// Draw whole frames from now and read the window list again, at once.
    pub fn compositor_changed(&mut self) {
        let now = Instant::now();
        self.compositor_events += 1;
        self.wake_asked.get_or_insert(now);
        self.visibility.nudge(now);
        self.layer_fade.arm_now(now);
        // One switch sends several events: read the list for the first,
        // and once more when the burst is over.
        if self.compositor_polled.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(30)) {
            self.compositor_polled = Some(now);
            let _ = self.visibility_tick();
        } else {
            self.compositor_repoll = Some(now + Duration::from_millis(40));
        }
        self.uncovered = true;
        self.render_wake = true;
    }

    /// A probe showed through since the last frame: main.rs draws at once.
    pub fn take_render_wake(&mut self) -> bool {
        std::mem::take(&mut self.render_wake)
    }

    pub fn next_frame_interval(&self) -> Duration {
        let now = Instant::now();
        let mode = if self.renderer.all_outputs_suspended() {
            return IDLE_MAX_INTERVAL;
        } else if let Some(wait) = self.covered_idle() {
            return wait.clamp(Duration::from_millis(5), visibility::REFRESH);
        } else if self.debug_mode {
            return frame_interval(DEBUG_FRAME_RATE);
        } else if self.glide.is_some() {
            return frame_interval(motion_frame_rate(f32::MAX, self.affordable_rate(GLIDE_GPU_SHARE)).max(INTERACTIVE_FRAME_RATE));
        } else if self.is_interactive(now) {
            // (Before `smooth`: what is steered is drawn in full, and under
            // cover it draws nothing, so its schedule would stand still.)
            frame_interval(INTERACTIVE_FRAME_RATE)
        } else if let Some(wait) = self.smooth.wait(now) {
            return wait;
        } else if self.riding() {
            frame_interval(ONBOARD_FRAME_RATE)
        } else if self.time.is_running() {
            frame_interval(INTERACTIVE_FRAME_RATE)
        } else if self.time.is_live() && self.renderer.has_weather_animation() {
            frame_interval(WEATHER_ANIMATION_FRAME_RATE)
        } else {
            self.idle_interval
        };
        // A typical-day cloud frame on its way: look again soon to show it.
        let mode = if self.climate.busy() { mode.min(Duration::from_millis(100)) } else { mode };
        match self.motion_rung {
            0 => mode,
            rate => mode.min(frame_interval(rate)),
        }
    }

    /// What `status` reports as `fps`: the frame timer's own cadence.
    fn current_frame_rate(&self) -> u32 {
        if self.renderer.all_outputs_suspended() {
            // The timer still ticks once a second to notice a wake-up; no
            // frame is drawn.
            return 0;
        }
        self.smooth.target_rate().unwrap_or_else(|| frame_rate_of(self.next_frame_interval()))
    }

    /// Frames a second seen on the screen: on the output that gets the most,
    /// as the compositor reports them, or as drawn where it does not say.
    fn measured_frame_rate(&self) -> u32 {
        if self.renderer.all_outputs_suspended() {
            return 0;
        }
        self.smooth.seen_rate(Instant::now())
            .map_or_else(|| self.frame_cadence.per_second(Instant::now()), |rate| rate.round() as u32)
    }

    /// The cadence the picture's own motion asks for (0: the mode's rate
    /// suffices), within MOTION_GPU_SHARE of the last frame's GPU time.
    fn motion_frame_rate(&self) -> u32 {
        if self.view_mode == ViewMode::LowOrbit {
            // As smooth as the ground goes by: finer steps than elsewhere.
            let affordable = self.affordable_rate(LOW_ORBIT_GPU_SHARE).min(LOW_ORBIT_MAX_FRAME_RATE);
            return held_motion_frame_rate(self.motion_rung, self.motion_rate_px_per_s * (MOTION_STEP_PX / LOW_ORBIT_STEP_PX), affordable);
        }
        held_motion_frame_rate(self.motion_rung, self.motion_rate_px_per_s, self.affordable_rate(MOTION_GPU_SHARE))
    }

    /// The frames a second that take `share` of the GPU's time.
    fn affordable_rate(&self, share: f32) -> f32 {
        let gpu_ms = self.renderer.last_gpu_ms();
        if gpu_ms > 0.0 { share * 1000.0 / gpu_ms } else { f32::INFINITY }
    }

    fn riding_iss(&self) -> bool {
        !self.debug_mode && !self.fixed_camera && self.view_mode == ViewMode::Onboard && self.world == Body::Earth
    }

    /// Aboard something that flies on by itself, here or at another world.
    fn riding(&self) -> bool {
        self.riding_iss() || (self.view_mode == ViewMode::LowOrbit && self.pov_active())
    }

    /// Looking out of a window: turning looks around, WASD flies.
    fn pov_active(&self) -> bool {
        !self.debug_mode && !self.fixed_camera && self.pov_active_view()
    }

    /// The pose over the Earth for this instant (aboard the ISS or over a
    /// place), or None in every other view.
    fn onboard_pose(&mut self, seconds: i64, microseconds: i32, projection: &CachedProjection) -> Option<(CameraPose, f32)> {
        if !self.pov_active() || self.world != Body::Earth {
            return None;
        }
        let (position, reference, altitude_km) = match self.view_mode {
            ViewMode::Onboard => {
                let state = self.iss.onboard_state(seconds, microseconds)?;
                self.iss_state = Some(state);
                (state.position, state.velocity, state.altitude_km)
            }
            ViewMode::FixedPov { latitude, longitude, altitude_km } => {
                let direction = crate::orbit::scene_direction(f64::from(latitude).to_radians(), f64::from(longitude).to_radians());
                let radius = f64::from(SCENE_EARTH_RADIUS) * (1.0 + f64::from(altitude_km) / EARTH_EQUATORIAL_RADIUS_KM);
                let position = Vec3::new((direction[0] * radius) as f32, (direction[1] * radius) as f32, (direction[2] * radius) as f32);
                // North in the mirrored frame.
                let north = Vec3::new(
                    (-f64::from(latitude).to_radians().sin() * f64::from(longitude).to_radians().cos()) as f32,
                    (f64::from(latitude).to_radians().sin() * f64::from(longitude).to_radians().sin()) as f32,
                    f64::from(latitude).to_radians().cos() as f32,
                );
                (position, north, f64::from(altitude_km))
            }
            ViewMode::Globe | ViewMode::LowOrbit | ViewMode::Moon | ViewMode::Artemis => return None,
        };
        let zoom = self.pov_zoom(projection);
        let pitch = self.pov_pitch(altitude_km, zoom, projection);
        Some((pov_pose(position, reference, self.pov_look.heading_degrees, pitch), zoom))
    }

    /// How far down the window view looks; framing the horizon by itself
    /// ("auto"), from `altitude_km` over the Earth (or as high for its size).
    fn pov_pitch(&mut self, altitude_km: f64, zoom: f32, projection: &CachedProjection) -> f32 {
        match self.pov_look.pitch_degrees {
            Some(pitch) => pitch,
            None => {
                // Horizon ~20 % below the top of the focus monitor.
                let tan_half_y = projection.params.tan_half_fov_y * zoom * projection.focus_size.y / projection.bounds.size.y;
                self.pov_auto_pitch = horizon_dip_degrees(altitude_km) + (0.6 * tan_half_y).atan().to_degrees();
                self.pov_auto_pitch
            }
        }
    }

    /// The Moon's centre (scene units) and the frame the Moon view orbits
    /// in: x toward the Earth, z the Earth's north seen across, y = z x x.
    /// The Earth then stays put in the view while the Moon goes round it
    /// (and the stars turn by the Earth's rotation, as the frame does).
    fn moon_frame(&self) -> (Vec3, [Vec3; 3]) {
        let m = self.celestial_moon.unwrap_or(self.celestial_state.moon_direction);
        let distance = self.celestial_state.moon_distance_earth_radii.max(1.0) * SCENE_EARTH_RADIUS;
        let centre = Vec3::new(m[0], -m[1], m[2]).normalized() * distance;
        let x = (Vec3::ZERO - centre).normalized();
        let mut z = Vec3::Z - x * x.z;
        if z.length_squared() < 1.0e-12 {
            z = Vec3::Y - x * x.y;
        }
        let z = z.normalized();
        (centre, [x, z.cross(x), z])
    }

    /// The pose of the Moon and Artemis views (and the Moon's place from the
    /// camera), None in every other view.
    fn space_pose(&mut self, seconds: i64, microseconds: i32, projection: &CachedProjection) -> Option<(CameraPose, f32, Option<Vec3>)> {
        if self.debug_mode || self.fixed_camera {
            return None;
        }
        match self.view_mode {
            ViewMode::Moon => {
                let (centre, [x, y, z]) = self.moon_frame();
                let local = self.moon_camera.pose();
                let to_world = |v: Vec3| x * v.x + y * v.y + z * v.z;
                let from_centre = to_world(local.position);
                Some((CameraPose {
                    position: centre + from_centre,
                    forward: to_world(local.forward),
                    right: to_world(local.right),
                    up: to_world(local.up),
                }, 1.0, Some(from_centre * -1.0)))
            }
            ViewMode::Artemis => {
                let unix = seconds as f64 + f64::from(microseconds) * 1.0e-6;
                let p = crate::artemis::scene_position(&self.celestial_state, unix, f64::from(SCENE_EARTH_RADIUS))?;
                let position = Vec3::new(p[0] as f32, p[1] as f32, p[2] as f32);
                let (centre, [_, _, north]) = self.moon_frame();
                let target = if self.artemis_at_earth { Vec3::ZERO } else { centre };
                let toward_moon = (target - position).normalized();
                let mut level_right = north.cross(toward_moon);
                if level_right.length_squared() < 1.0e-12 {
                    level_right = Vec3::Y;
                }
                let level_right = level_right.normalized();
                let level_up = toward_moon.cross(level_right).normalized();
                let heading = self.artemis_look.heading_degrees.to_radians();
                let pitch = self.artemis_look.pitch_degrees.unwrap_or(0.0).to_radians();
                let facing = (toward_moon * heading.cos() + level_right * heading.sin()).normalized();
                let forward = (facing * pitch.cos() + level_up * pitch.sin()).normalized();
                let mut right = level_up.cross(forward);
                if right.length_squared() < 1.0e-12 {
                    right = level_right;
                }
                let right = right.normalized();
                let up = forward.cross(right).normalized();
                let focus_fraction = (projection.focus_size.x / projection.bounds.size.x).max(1.0e-3);
                let wanted = (self.artemis_look.fov_degrees.clamp(ARTEMIS_MIN_FOV_DEGREES, POV_MAX_FOV_DEGREES).to_radians() * 0.5).tan();
                let zoom = wanted / (projection.params.tan_half_fov_x * focus_fraction).max(1.0e-6);
                Some((CameraPose { position, forward, right, up }, zoom, None))
            }
            _ => None,
        }
    }

    /// Switch to the Moon view; `pose` is (yaw, pitch, distance in lunar
    /// radii; at once), None for the Artemis closest-approach default.
    fn enter_moon_view(&mut self, pose: Option<[f32; 3]>, instant: bool) {
        let left = if instant || pose.is_some() { None } else { self.leave() };
        self.leave_artemis_time();
        self.world = Body::Moon;
        self.low_orbit = None;
        self.view_before_globe = None;
        self.fixed_camera = false;
        self.view_mode = ViewMode::Moon;
        self.moon_camera = moon_orbit_camera();
        if let Some([yaw, pitch, distance]) = pose {
            self.moon_camera.set_orbit_angles(yaw, pitch);
            self.moon_camera.set_distance_scale_immediate(distance);
        }
        self.come_from(left);
    }

    /// Switch to the Artemis view. Outside the flown span the clock jumps to
    /// the Earthset photograph (22:41 UTC, 6 April 2026) and runs from there.
    fn enter_artemis_view(&mut self, at_earth: bool, look: Option<PovLook>) -> String {
        let now = Instant::now();
        let wall = unix_utc_timestamp(SystemTime::now()).unwrap_or((0, 0));
        let (seconds, microseconds) = self.time.timestamp(now, wall);
        let scene = seconds as f64 + f64::from(microseconds) * 1.0e-6;
        if !crate::artemis::covers(scene) {
            self.time.jump_to(crate::artemis::EARTHSET_UNIX as f64, now);
            self.active_unix_seconds = crate::artemis::EARTHSET_UNIX;
            self.update_celestial_state(crate::artemis::EARTHSET_UNIX);
            self.artemis_moved_time = true;
        }
        self.world = Body::Moon;
        self.low_orbit = None;
        self.view_before_globe = None;
        self.fixed_camera = false;
        self.view_mode = ViewMode::Artemis;
        self.artemis_look = look.unwrap_or_else(artemis_default_look);
        self.artemis_at_earth = at_earth;
        // Another day than the one on screen: a cut.
        self.come_from(None);
        "ok camera=artemis".into()
    }

    /// Leaving the Artemis view after it moved the clock: back to live time.
    fn leave_artemis_time(&mut self) {
        if self.view_mode == ViewMode::Artemis && self.artemis_moved_time {
            self.restore_live_time();
        }
        self.artemis_moved_time = false;
    }

    /// Factor on the projection tangents that gives the onboard lens its
    /// horizontal field of view across the focus monitor.
    fn pov_zoom(&self, projection: &CachedProjection) -> f32 {
        let focus_fraction = (projection.focus_size.x / projection.bounds.size.x).max(1.0e-3);
        let wanted = (self.pov_look.fov_degrees.clamp(POV_MIN_FOV_DEGREES, POV_MAX_FOV_DEGREES).to_radians() * 0.5).tan();
        wanted / (projection.params.tan_half_fov_x * focus_fraction).max(1.0e-6)
    }

    fn focus_rect(&self, bounds: CameraRect) -> CameraRect {
        let named = self
            .outputs
            .values()
            .find(|output| output.name.as_deref() == Some(self.focus_output_name.as_str()))
            .and_then(OutputState::logical_rect);
        let largest = || {
            self.outputs
                .values()
                .filter_map(OutputState::logical_rect)
                .max_by(|a, b| (a.size.x * a.size.y).total_cmp(&(b.size.x * b.size.y)))
        };
        named.or_else(largest).unwrap_or(bounds)
    }

    fn focus_point(&self, bounds: CameraRect) -> Vec2 {
        // The named focus output, else the largest monitor, else the desktop.
        let named = self
            .outputs
            .values()
            .find(|output| output.name.as_deref() == Some(self.focus_output_name.as_str()))
            .and_then(OutputState::logical_rect);
        let largest = || {
            self.outputs
                .values()
                .filter_map(OutputState::logical_rect)
                .max_by(|a, b| (a.size.x * a.size.y).total_cmp(&(b.size.x * b.size.y)))
        };
        let focus_rect = named.or_else(largest).unwrap_or(bounds);
        let mut focus = focus_rect.center();
        if !self.debug_mode {
            focus.y += focus_rect.size.y * LIVE_FOCUS_Y_OFFSET_FRACTION;
        }
        focus
    }

    /// Recompute the cached projection parameters and focus point from the
    /// current desktop bounds, focus-output selection, and debug flag. Runs
    /// only when one of those inputs changes; the per-frame path reads the
    /// cache. The tan/aspect math is unchanged: it still flows through
    /// [`GlobalProjection::new`].
    fn refresh_projection_cache(&mut self) {
        let Some(desktop) = self.desktop else {
            self.cached_projection = None;
            return;
        };
        let bounds = desktop.bounds;
        let params = GlobalProjection::new(desktop).parameters();
        let focus = self.focus_point(bounds);
        let focus_size = self.focus_rect(bounds).size;
        self.cached_projection = Some(CachedProjection {
            bounds,
            params,
            focus,
            focus_size,
            focus_output_name: self.focus_output_name.clone(),
            debug_mode: self.debug_mode,
        });
    }

    pub fn render_frame(&mut self) -> RendererResult<()> {
        let now = Instant::now();
        self.smooth.look_again(now);
        if self.renderer.all_outputs_suspended() {
            // Leave streaming, metering and animation asleep together.
            // The Wayland source still dispatches power and IPC events.
            self.last_tick = now;
            self.smooth.rest();
            return Ok(());
        }
        let Some(seen) = self.visible_parts(now) else {
            self.smooth.rest();
            return Ok(());
        };
        let (seconds, microseconds) = self.advance(now)?;
        let Some(cached) = self.current_projection() else {
            return Ok(());
        };
        if self.smooth_applies(now) {
            return self.render_smooth(now, &seen, &cached);
        }
        self.leave_smooth()?;
        self.render_directly(now, &seen, seconds, microseconds, &cached)
    }

    /// What of each output shows between opaque windows (visibility.rs), or
    /// None when nothing does anywhere.
    fn visible_parts(&mut self, now: Instant) -> Option<Vec<(u32, visibility::Seen)>> {
        if self.compositor_repoll.is_some_and(|due| now >= due) {
            self.compositor_repoll = None;
            self.visibility.nudge(now);
            let _ = self.visibility_tick();
        }
        #[cfg(unix)]
        self.restore_stranded_layers(now);
        if self.layout_dirty {
            self.update_desktop_layout();
            self.layout_dirty = false;
        }
        // A monitor that sleeps beside one that does not shows nothing. A
        // debug run and a waiting readback always get the whole frame.
        let mut outputs: Vec<(u32, visibility::Seen)> = Vec::with_capacity(self.layers.len());
        for id in self.layers.keys() {
            let (seen, changed) = if self.renderer.output_suspended(*id) {
                (visibility::Seen::NOTHING, false)
            } else if self.debug_mode || self.renderer.capture_pending(*id) || continuous_rendering() {
                (visibility::Seen::WHOLE, false)
            } else {
                self.visibility.seen(*id, now)
            };
            self.uncovered |= changed;
            outputs.push((*id, seen));
        }
        #[cfg(windows)]
        if !self.debug_mode && !continuous_rendering() {
            outputs = self.win32.as_mut().map(|win32| win32.seen(now)).unwrap_or_default();
            for (id, seen) in &mut outputs {
                if self.renderer.capture_pending(*id) {
                    *seen = visibility::Seen::WHOLE;
                }
            }
        }
        #[cfg(target_family = "wasm")]
        outputs.extend(self.outputs.keys().map(|id| (*id, visibility::Seen::WHOLE)));
        if !outputs.is_empty() && outputs.iter().all(|(_, seen)| seen.to_draw() == OutputView::Hidden) {
            // Nothing shows anywhere: like outputs asleep, leave streaming,
            // metering and animation alone until something does.
            for (id, _) in outputs {
                self.renderer.set_output_view(id, OutputView::Hidden);
            }
            self.covered_since.get_or_insert(now);
            self.last_tick = now;
            return None;
        }
        if self.covered_since.take().is_some_and(|since| now.duration_since(since) > Duration::from_secs(5)) {
            // Back after a while under cover: meter afresh, as after sleep.
            self.renderer.snap_exposure();
            self.dirty = true;
        }
        Some(outputs)
    }

    /// Moves the clock and everything that moves by itself (camera easing,
    /// flights, held keys) on to now: the scene's time, in seconds and
    /// microseconds.
    fn advance(&mut self, now: Instant) -> RendererResult<(i64, i32)> {
        let wall_timestamp = unix_utc_timestamp(SystemTime::now())
            .ok_or("system time is outside the supported Unix timestamp range")?;
        let (active_seconds, active_microseconds) = if self.debug_mode {
            (1_710_936_000, 0) // 2024-03-20 12:00 UTC, repeatable weather animation.
        } else {
            self.time.timestamp(now, wall_timestamp)
        };
        self.active_unix_seconds = active_seconds;
        let elapsed = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;
        if self.debug_mode {
            self.advance_debug_scene(now);
        }
        // Camera easing mutates the pose every tick while settling, but at
        // idle that drift is usually sub-pixel: the motion gate below decides
        // whether it needs a present. Structural `dirty` is untouched.
        self.camera.tick(elapsed.as_secs_f32());
        self.moon_camera.tick(elapsed.as_secs_f32());
        self.advance_camera_moves(now);
        self.sync_climate_clouds(now);
        self.fly(elapsed.as_secs_f32());
        if self.pov_active() && (self.keyboard_yaw != 0.0 || self.keyboard_pitch != 0.0) {
            let degrees = POV_KEY_DEGREES_PER_SECOND * self.pov_scale() * elapsed.as_secs_f32().min(0.1);
            self.turn_pov(self.keyboard_yaw * degrees, -self.keyboard_pitch * degrees);
        }
        if self.view_mode == ViewMode::Artemis && (self.keyboard_yaw != 0.0 || self.keyboard_pitch != 0.0) {
            let degrees = POV_KEY_DEGREES_PER_SECOND * self.artemis_look.fov_degrees / PovLook::default().fov_degrees
                * elapsed.as_secs_f32().min(0.1);
            self.turn_artemis(self.keyboard_yaw * degrees, self.keyboard_pitch * degrees);
        }

        if !self.debug_mode && !self.fixed_camera && self.view_mode == ViewMode::Globe && self.world == Body::Earth {
            if let Some(direction) = self
                .iss
                .update_unix_utc(active_seconds, active_microseconds)
            {
                // ISS tracking pans the camera base continuously; like easing
                // above, the accumulated drift below gates its presents.
                self.camera.set_base_orbit_direction(direction);
            }
        }
        Ok((active_seconds, active_microseconds))
    }

    /// The projection onto the desktop as it is laid out now.
    fn current_projection(&mut self) -> Option<CachedProjection> {
        let bounds = self.desktop?.bounds;
        // The outputs-map scan inside focus_point and the GlobalProjection tan
        // math run only when the cache key changes (bounds, focus-output name,
        // or debug flag). A clean frame only compares the key, so hotplug and
        // focus/debug changes each pay exactly one recompute.
        let cache_current = self.cached_projection.as_ref().is_some_and(|cached| {
            cached.bounds == bounds
                && cached.focus_output_name == self.focus_output_name
                && cached.debug_mode == self.debug_mode
        });
        if !cache_current {
            self.refresh_projection_cache();
        }
        self.cached_projection.clone()
    }

    /// Draws the scene as it is now on every output and shows it at once: the
    /// way of every view that is steered, flown, on another body or not in
    /// step with the clock.
    fn render_directly(
        &mut self,
        now: Instant,
        seen: &[(u32, visibility::Seen)],
        seconds: i64,
        microseconds: i32,
        cached: &CachedProjection,
    ) -> RendererResult<()> {
        self.follow_sky(seconds, microseconds);
        let view = self.view_at(now, seconds, microseconds, cached);
        let over_ground = ground::Ground::of(&self.celestial_state, self.world).from_scene(&self.celestial_state, self.renderer.body(), &view);
        let uncovered = std::mem::take(&mut self.uncovered);

        // Motion-adaptive idle: continuous drift (easing, ISS, celestial) no
        // longer sets `dirty`, so present once its accumulated projection
        // crosses the threshold. Below it, skip the present and re-arm the
        // timer for the predicted crossing. Debug, input, structural dirt,
        // the first frame, and a renderer that asked for another frame all
        // present exactly as before. Every other tick samples the view too:
        // its drift rate also sets the motion-adaptive cadence.
        if self.debug_mode {
            if !self.dirty && !uncovered && self.renderer_clean && !self.is_interactive(now) {
                return Ok(());
            }
        } else {
            let motion_px = self.sample_motion(now, &over_ground, cached);
            self.motion_rung = self.motion_frame_rate();
            if !self.dirty
                && !uncovered
                && !self.riding()
                && !(self.time.is_live() && self.renderer.has_weather_animation())
                && !self.time.is_running()
                && !self.is_interactive(now)
                && self.renderer_clean
                && self.presented_view.is_some()
            {
                if motion_px < IDLE_MOTION_THRESHOLD_PX {
                    let remaining = IDLE_MOTION_THRESHOLD_PX - motion_px;
                    let predicted_secs = remaining / self.motion_rate_px_per_s.max(1.0e-3);
                    self.idle_interval = Duration::from_secs_f32(predicted_secs)
                        .clamp(IDLE_MIN_INTERVAL, IDLE_MAX_INTERVAL);
                    return Ok(());
                }
                self.idle_interval = IDLE_MIN_INTERVAL;
            }
        }
        let uniforms = self.scene_uniforms(&view, seconds, microseconds, cached);
        if self.is_interactive(Instant::now()) {
            self.renderer.steer_exposure();
        }
        let render_started = Instant::now();
        for (id, seen) in seen {
            let view = seen.to_draw();
            if view != OutputView::Hidden {
                self.ask_when_seen(*id);
            }
            self.set_output_view(*id, &view);
        }
        // EARTH_NATIVE_CONTINUOUS=1 disables the motion gate, so a pinned
        // scene keeps rendering: a steady GPU benchmark for A/B work.
        let still_dirty = self.renderer.render(uniforms)? || continuous_rendering();
        if let Some(asked) = self.wake_asked.take() {
            self.last_wake_ms = asked.elapsed().as_secs_f32() * 1000.0;
        }
        for (id, seen) in seen {
            let view = seen.to_draw();
            if view != OutputView::Hidden {
                self.visibility.drew(*id, view == OutputView::Full, render_started);
            }
        }
        self.dirty = false;
        self.renderer_clean = !still_dirty;
        // The frame on screen now matches the current vectors: rebase the
        // motion gate here (and only here) so skipped drift never compounds.
        self.presented_view = Some(over_ground);
        let (sun_now, moon_now) = self.effective_celestial();
        self.presented_sun = sun_now;
        self.presented_moon = moon_now;
        self.prev_view = Some(over_ground);
        self.prev_sun = sun_now;
        self.prev_moon = moon_now;
        self.prev_sample_at = Some(render_started);
        self.last_render_ms = render_started.elapsed().as_secs_f32() * 1000.0;
        self.frame_cadence.record_render(render_started);
        Ok(())
    }

    /// Tells the renderer what of an output shows, in the output's pixels.
    fn set_output_view(&mut self, output_id: u32, view: &OutputView) {
        let scale = self.outputs.get(&output_id).map_or(1, OutputState::scale_factor);
        let view = match view {
            OutputView::Region(rects) => OutputView::Region(rects.iter().map(|rect| rect.map(|value| value * scale)).collect()),
            other => other.clone(),
        };
        self.renderer.set_output_view(output_id, view);
    }

    /// Everything the renderer needs to draw `view` at a moment of the
    /// scene's time.
    fn scene_uniforms(&mut self, view: &ViewSample, seconds: i64, microseconds: i32, cached: &CachedProjection) -> FrameUniforms {
        let (bounds, focus) = (cached.bounds, cached.focus);
        let celestial = self.celestial_state;
        // The debug scene pins the Sun for Earth regression views; every other
        // body gets its own currently correct Sun against the fixed stars.
        let body = self.renderer.body();
        let debug_sun_active = self.debug_mode && body == crate::body::Body::Earth;
        let sun_direction = if debug_sun_active {
            let direction = self.debug_scene.sun_direction;
            [direction.x, direction.y, direction.z]
        } else if self.celestial_sun.is_none() {
            crate::solar_system::state(&celestial, body).map_or(celestial.sun_direction, |state| state.sun_direction)
        } else {
            self.celestial_sun.unwrap_or(celestial.sun_direction)
        };
        let moon_direction = if self.debug_mode {
            let direction = self.debug_scene.moon_direction;
            [direction.x, direction.y, direction.z]
        } else {
            self.celestial_moon.unwrap_or(celestial.moon_direction)
        };
        let sun_distance_earth_radii = if debug_sun_active {
            MEAN_SUN_DISTANCE_EARTH_RADII as f32
        } else if self.celestial_sun_distance_earth_radii.is_none() {
            crate::solar_system::state(&celestial, body).map_or(celestial.sun_distance_earth_radii, |state| state.sun_distance_earth_radii)
        } else {
            self.celestial_sun_distance_earth_radii
                .unwrap_or(celestial.sun_distance_earth_radii)
        };
        let moon_distance_earth_radii = if self.debug_mode {
            MEAN_MOON_DISTANCE_EARTH_RADII as f32
        } else {
            self.celestial_moon_distance_earth_radii
                .unwrap_or(celestial.moon_distance_earth_radii)
        };
        let (
            moon_world_to_body,
            greenwich_sidereal_radians,
            moon_illuminated_fraction,
            moon_phase_angle_radians,
        ) = if self.debug_mode && body == crate::body::Body::Earth {
            let (fraction, phase) = debug_moon_phase(sun_direction, moon_direction);
            (IDENTITY_MATRIX_3, 0.0, fraction, phase)
        } else {
            (
                celestial.moon_world_to_body,
                celestial.greenwich_apparent_sidereal_angle_radians,
                celestial.moon_illuminated_fraction,
                celestial.moon_phase_angle_radians,
            )
        };
        let pose = view.pose;
        let camera_km = travel::camera_j2000_km(&celestial, body, pose.position);
        // In a flight, the world it goes to (its map is read on the way) and
        // the one left.
        let near = self.glide.as_ref().map(|gliding| gliding.worlds());
        let globes = travel::globes(&celestial, body, near.as_ref().map_or(&[], |near| near), self.glide.as_ref().map(|gliding| gliding.to()), camera_km);
        // The other planets (and away from the Earth, the Earth and the
        // Moon) where the camera sees them.
        let (body_points, body_point_count) = if self.debug_mode {
            ([crate::vulkan::BodyPoint::default(); crate::vulkan::MAX_BODY_POINTS], 0)
        } else {
            let forward_f32 = [pose.forward.x, pose.forward.y, pose.forward.z];
            let pixel_angle = 2.0 * f64::from(view.tan_half_fov_x) / f64::from(bounds.size.x.max(1.0));
            // (Kept for a second over the Earth, which the others hardly
            // move for; about another world its moons go by.)
            let hit = self.cached_body_points.as_ref().filter(|c| self.sky.is_none() && {
                c.unix_seconds == celestial.unix_seconds
                    && c.body == body
                    && (c.forward[0] * forward_f32[0] + c.forward[1] * forward_f32[1] + c.forward[2] * forward_f32[2]) > 0.999
                    && (c.pixel_angle - pixel_angle as f32).abs() <= (c.pixel_angle * 0.02).max(1.0e-7)
            });
            if let Some(c) = hit {
                (c.points, c.count)
            } else {
                // The canvas reaches up to twice the lens tangents from the
                // projection centre when the focus monitor is off-centre.
                let half_diagonal = 1.0 / (1.0 + 4.0 * f64::from(view.tan_half_fov_x).powi(2) + 4.0 * f64::from(view.tan_half_fov_y).powi(2)).sqrt();
                let forward = [f64::from(pose.forward.x), f64::from(pose.forward.y), f64::from(pose.forward.z)];
                let (pts, count) = travel::body_points(&celestial, body, &globes, camera_km, pixel_angle, (forward, half_diagonal));
                self.cached_body_points = Some(CachedBodyPoints {
                    unix_seconds: celestial.unix_seconds,
                    body,
                    forward: forward_f32,
                    pixel_angle: pixel_angle as f32,
                    points: pts,
                    count,
                });
                (pts, count)
            }
        };
        let drawn_body = if body == crate::body::Body::Earth {
            crate::vulkan::DrawnBody::default()
        } else {
            travel::body_look(&celestial, body)
        };
        let projection = ProjectionParameters {
            tan_half_fov_x: view.tan_half_fov_x,
            tan_half_fov_y: view.tan_half_fov_y,
        };
        let camera_distance = pose.position.length();
        // Texture review: keep the ground under the camera in daylight, the
        // Sun 30 degrees off the zenith so relief shades and water does not
        // mirror it straight back.
        let sun_direction = if sun_overhead_env() && camera_distance > 0.0 {
            let up = pose.position * (1.0 / camera_distance);
            let side = pose.right - up * pose.right.dot(up);
            let side = side * (1.0 / side.length().max(1e-6));
            let sun = up * 30f32.to_radians().cos() + side * 30f32.to_radians().sin();
            // The camera is in scene space; the renderer mirrors the Earth
            // Sun's Y into scene space, so hand it the Earth-fixed vector.
            [sun.x, -sun.y, sun.z]
        } else {
            sun_direction
        };
        FrameUniforms {
            unix_seconds: seconds,
            nasa_materials: false,
            nasa_clouds: false,
            weather_valid_unix_utc: 0,
            aurora_valid_unix_utc: 0,
            live_clouds: false,
            live_aerosol: false,
            live_sea_ice: false,
            live_cloud_props: false,
            night_log_radiance: false,
            live_cloud_detail: false,
            live_snow: false,
            live_cloud_unreal: false,
            live_cloud_unreal_vt: false,
            camera_position: [pose.position.x, pose.position.y, pose.position.z],
            camera_distance,
            forward: [pose.forward.x, pose.forward.y, pose.forward.z],
            right: [pose.right.x, pose.right.y, pose.right.z],
            up: [pose.up.x, pose.up.y, pose.up.z],
            canvas: LogicalRect {
                x: bounds.origin.x,
                y: bounds.origin.y,
                width: bounds.size.x,
                height: bounds.size.y,
            },
            sun_direction,
            moon_direction,
            to_moon: view.to_moon.filter(|_| body == Body::Earth).map(|to_moon| [to_moon.x, to_moon.y, to_moon.z]),
            sun_distance_earth_radii,
            moon_distance_earth_radii,
            sun_radius_earth_radii: (SUN_RADIUS_KM / EARTH_EQUATORIAL_RADIUS_KM) as f32,
            moon_radius_earth_radii: (MOON_RADIUS_KM / EARTH_EQUATORIAL_RADIUS_KM) as f32,
            moon_world_to_body: if body == crate::body::Body::Earth {
                moon_world_to_body
            } else {
                crate::solar_system::state(&celestial, body).map_or(moon_world_to_body, |state| state.world_to_fixed)
            },
            greenwich_sidereal_radians,
            moon_illuminated_fraction,
            moon_phase_angle_radians,
            time_of_day_seconds: ((seconds % 86_400) as f32)
                + (microseconds as f32) * 1.0e-6,
            tan_half_fov_x: projection.tan_half_fov_x,
            tan_half_fov_y: projection.tan_half_fov_y,
            focus_x: focus.x,
            focus_y: focus.y,
            star_eqj_to_world: celestial.eqj_to_world,
            star_aberration: celestial.earth_velocity_over_c,
            body_points,
            body_point_count,
            drawn_body,
            globes,
        }
    }

    fn update_celestial_state(&mut self, unix_seconds: i64) {
        if unix_seconds == self.last_astronomy_second {
            return;
        }
        self.last_astronomy_second = unix_seconds;
        match celestial_state(unix_seconds) {
            Ok(state) => {
                self.celestial_state = state;
                self.last_astronomy_error = None;
                // No `dirty` here: the 1 Hz refresh drifts the terminator by
                // micro-pixels per tick; the motion gate presents once the
                // accumulated drift crosses the threshold instead.
            }
            Err(error) => {
                // Sanitize once at set time (<=1 Hz, error path only) so
                // status reads below stay allocation-flat.
                self.last_astronomy_error = Some(format!(
                    "error:{}",
                    error.to_string().split_whitespace().collect::<Vec<_>>().join("_")
                ))
            }
        }
    }

    /// Sun/Moon vectors currently on screen, mirroring the selection in
    /// `render_frame` (debug pins, socket overrides, live ephemeris).
    fn effective_celestial(&self) -> ([f32; 3], [f32; 3]) {
        let body = self.renderer.body();
        let celestial = &self.celestial_state;
        let sun = if self.debug_mode && body == crate::body::Body::Earth {
            let direction = self.debug_scene.sun_direction;
            [direction.x, direction.y, direction.z]
        } else if self.celestial_sun.is_none() {
            crate::solar_system::state(celestial, body).map_or(celestial.sun_direction, |state| state.sun_direction)
        } else {
            self.celestial_sun.unwrap_or(celestial.sun_direction)
        };
        let moon = if self.debug_mode {
            let direction = self.debug_scene.moon_direction;
            [direction.x, direction.y, direction.z]
        } else {
            self.celestial_moon.unwrap_or(celestial.moon_direction)
        };
        (sun, moon)
    }

    /// Densest output's pixels per scene radian, from the cached shared
    /// projection. Every output shows a slice of the same canvas, so the
    /// canvas height times the largest scale factor covers all outputs.
    fn pixels_per_radian(&self) -> Option<f32> {
        let cached = self.cached_projection.as_ref()?;
        let tan = cached.params.tan_half_fov_y;
        if !tan.is_finite() || tan <= 0.0 {
            return None;
        }
        let canvas_h = cached.bounds.size.y;
        if !canvas_h.is_finite() || canvas_h <= 0.0 {
            return None;
        }
        let max_scale = self
            .outputs
            .values()
            .map(|output| output.scale_factor())
            .max()
            .unwrap_or(1)
            .max(1) as f32;
        Some(canvas_h * max_scale / (2.0 * tan))
    }

    /// Projected drift since the last present, in pixels, while updating the
    /// drift-rate estimate from consecutive timer samples. Ground points are
    /// followed from view to view, so the camera's travel counts as well as
    /// its turn (the globe following the ISS at 500 km turns by ~7 px/s while
    /// the ground under it streams by ~95 px/s); the Sun and Moon terms keep
    /// the terminator and the Moon in step.
    fn sample_motion(&mut self, now: Instant, view: &ViewSample, cached: &CachedProjection) -> f32 {
        // Chord length between (near-)unit vectors: identical to the angle
        // below ~1e-3 rad, where f32 acos(dot) loses all precision to
        // catastrophic cancellation. Per-tick drift here is ~1e-4 rad, so
        // acos would quantize every sample and randomize the rate estimate.
        fn angle(a: [f32; 3], b: [f32; 3]) -> f32 {
            let dx = a[0] - b[0];
            let dy = a[1] - b[1];
            let dz = a[2] - b[2];
            (dx * dx + dy * dy + dz * dz).sqrt()
        }
        let (sun, moon) = self.effective_celestial();
        let Some(ppr) = self.pixels_per_radian() else {
            // No projection yet: report matured motion so this frame presents
            // and rebases the gate.
            return IDLE_MOTION_THRESHOLD_PX;
        };
        let presented = self.presented_view.unwrap_or(*view);
        let view_motion_presented = self.view_motion_px(&presented, view, cached);
        let motion = view_motion_presented
            + angle(sun, self.presented_sun) * ppr
            + angle(moon, self.presented_moon) * ppr;
        if let (Some(prev), Some(sampled_at)) = (self.prev_view, self.prev_sample_at) {
            let dt = now.saturating_duration_since(sampled_at).as_secs_f32();
            if dt > 1.0e-3 {
                // Avoid duplicate 18-ray projection when prev == presented, and
                // amortize 1 Hz celestial updates over 1 s instead of spiking by 1/dt.
                let view_step = if prev == presented { view_motion_presented } else { self.view_motion_px(&prev, view, cached) };
                let cel_rate = (angle(sun, self.prev_sun) + angle(moon, self.prev_moon)) * ppr / dt.max(1.0);
                // A jump (a camera command, a switch of view) is no motion to
                // follow: past this the cadence is at its top anyway.
                let instant = view_step / dt + cel_rate;
                if instant.is_finite() {
                    let instant = instant.min(2.0 * MOTION_STEP_PX * MOTION_MAX_FRAME_RATE as f32);
                    self.motion_rate_px_per_s +=
                        (instant - self.motion_rate_px_per_s) * 0.25;
                }
            }
        }
        self.prev_view = Some(*view);
        self.prev_sun = sun;
        self.prev_moon = moon;
        self.prev_sample_at = Some(now);
        motion
    }

    /// The largest on-screen step (physical px) from view `a` to view `b`,
    /// over a 3x3 grid on each output.
    fn view_motion_px(&self, a: &ViewSample, b: &ViewSample, cached: &CachedProjection) -> f32 {
        self.outputs
            .iter()
            .filter(|(id, _)| self.renderer.output_is_active(**id))
            .map(|(_, output)| output_motion_px(output, a, b, cached))
            .fold(0.0, f32::max)
    }

    fn apply_debug_scene(&mut self) {
        self.camera.set_base_orbit_direction(Vec3::X);
        self.camera
            .set_orbit_angles(self.debug_scene.camera_yaw, self.debug_scene.camera_pitch);
        self.camera
            .set_distance_scale_immediate(self.debug_scene.camera_distance);
        self.renderer.set_debug_scene(self.debug_scene.name);
        self.dirty = true;
    }

    fn advance_debug_scene(&mut self, now: Instant) {
        if self.debug_scene_index + 1 >= debug_scenes::SCENE_COUNT
            || now.duration_since(self.debug_scene_started) < debug_scenes::SCENE_DURATION
        {
            return;
        }
        self.debug_scene_index += 1;
        self.debug_scene_started = now;
        self.debug_scene = debug_scenes::scene(self.debug_scene_index);
        self.apply_debug_scene();
    }

    pub fn handle_socket_request(&mut self, request: ipc::Request) -> String {
        match request {
            ipc::Request::Json(line) => match serde_json::from_str::<serde_json::Value>(&line) {
                Ok(request) => self.handle_json(&request).to_string(),
                Err(error) => format!("{{\"ok\":false,\"error\":\"bad JSON: {}\"}}", error.to_string().replace('"', "'")),
            },
            ipc::Request::Status => self.status_line(),
            ipc::Request::Camera { yaw, pitch, distance } => {
                let values = [yaw, pitch, distance].map(|value| value.parse::<f32>().unwrap_or(f32::NAN));
                if !values.iter().all(|value| value.is_finite())
                    || !(-89.0..=89.0).contains(&values[1])
                    || !(crate::camera::MIN_DISTANCE_SCALE..=crate::camera::MAX_DISTANCE_SCALE).contains(&values[2]) {
                    return "error camera requires finite degrees, pitch [-89,89], and valid zoom distance".into();
                }
                if self.debug_mode { return "error camera setter requires normal mode".into(); }
                self.leave_artemis_time();
                if self.world == Body::Moon {
                    self.world = Body::Earth;
                }
                self.low_orbit = None;
                self.view_before_globe = None;
                self.fixed_camera = true;
                self.view_mode = ViewMode::Globe;
                self.camera.set_base_orbit_direction(Vec3::X);
                self.camera.set_orbit_angles(values[0], values[1]);
                self.camera.set_distance_scale_immediate(values[2]);
                self.come_from(None);
                "ok camera=fixed".into()
            }
            ipc::Request::CameraMoon { pose, instant } => {
                if self.debug_mode { return "error camera setter requires normal mode".into(); }
                let pose = match pose {
                    None => None,
                    Some(fields) => {
                        let values = fields.map(|value| value.parse::<f32>().unwrap_or(f32::NAN));
                        if !values.iter().all(|value| value.is_finite()) || !(-89.0..=89.0).contains(&values[1])
                            || !(crate::camera::MIN_DISTANCE_SCALE..=crate::camera::MAX_DISTANCE_SCALE).contains(&values[2]) {
                            return format!("error camera moon needs yaw, pitch [-89,89] and a distance of {}-{} lunar radii",
                                crate::camera::MIN_DISTANCE_SCALE, crate::camera::MAX_DISTANCE_SCALE);
                        }
                        Some(values)
                    }
                };
                self.enter_moon_view(pose, instant);
                "ok camera=moon".into()
            }
            ipc::Request::CameraArtemis { earth, look } => {
                if self.debug_mode { return "error camera setter requires normal mode".into(); }
                let look = match look {
                    None => None,
                    Some([heading, pitch, fov]) => {
                        let values = [&heading, &pitch, &fov].map(|value| value.parse::<f32>().unwrap_or(f32::NAN));
                        if !values.iter().all(|value| value.is_finite()) || !(-89.0..=89.0).contains(&values[1])
                            || !(ARTEMIS_MIN_FOV_DEGREES..=POV_MAX_FOV_DEGREES).contains(&values[2]) {
                            return format!("error camera artemis needs heading, pitch [-89,89] and a field of view of {ARTEMIS_MIN_FOV_DEGREES}-{POV_MAX_FOV_DEGREES} degrees");
                        }
                        Some(PovLook { heading_degrees: values[0], pitch_degrees: Some(values[1]), fov_degrees: values[2] })
                    }
                };
                self.enter_artemis_view(earth, look)
            }
            ipc::Request::CameraLive { instant } => {
                if self.debug_mode { return "error camera setter requires normal mode".into(); }
                self.go_to_orbit(Some(Body::Earth), instant);
                "ok camera=live view=iss".into()
            }
            ipc::Request::CameraOrbit { instant } => {
                if self.debug_mode { return "error camera setter requires normal mode".into(); }
                self.go_to_orbit(None, instant)
            }
            ipc::Request::CameraGlobe { instant } => {
                if self.debug_mode { return "error camera setter requires normal mode".into(); }
                self.enter_globe(instant);
                format!("ok camera=live view=globe body={}", self.world.name())
            }
            ipc::Request::CameraNext => {
                let view = self.cycle_view();
                format!("ok camera=live view={view} body={}", self.world.name())
            }
            ipc::Request::CameraZoom { steps } => {
                if self.control_zoom(steps as f32) {
                    self.mark_interactive();
                }
                format!("ok fov_degrees={:.1}", self.pov_look.fov_degrees)
            }
            ipc::Request::CameraReset => {
                self.reset_look();
                "ok camera=reset".into()
            }
            ipc::Request::CameraAurora => self.aim_at_aurora(),
            ipc::Request::CameraIss { heading, pitch, fov } => match parse_look(&heading, &pitch, &fov) {
                Ok(look) => {
                    if self.debug_mode { return "error camera setter requires normal mode".into(); }
                    self.leave_artemis_time();
                    self.set_orbit_view(Body::Earth, None, None);
                    self.pov_look = look;
                    self.come_from(None);
                    "ok camera=live view=iss".into()
                }
                Err(error) => format!("error {error}"),
            },
            ipc::Request::CameraPov { latitude, longitude, altitude, heading, pitch, fov } => {
                let place = [latitude, longitude, altitude].map(|value| value.parse::<f32>().unwrap_or(f32::NAN));
                // (As high over a smaller or larger world as its size allows.)
                let world = if self.view_mode == ViewMode::Artemis { Body::Earth } else { self.world };
                let (low, high) = pov_altitudes(world);
                if !place.iter().all(|value| value.is_finite()) || !(-90.0..=90.0).contains(&place[0])
                    || !(low..=high).contains(&place[2]) {
                    return format!("error pov needs latitude [-90,90], longitude, altitude {low:.4}-{high:.0} km");
                }
                match parse_look(&heading, &pitch, &fov) {
                    Ok(look) => {
                        if self.debug_mode { return "error camera setter requires normal mode".into(); }
                        self.leave_artemis_time();
                        self.world = world;
                        self.fixed_camera = false;
                        self.view_mode = ViewMode::FixedPov { latitude: place[0], longitude: place[1], altitude_km: place[2] };
                        self.pov_look = look;
                        self.come_from(None);
                        "ok camera=pov".into()
                    }
                    Err(error) => format!("error {error}"),
                }
            }
            ipc::Request::CaptureFrame => match self.renderer.capture_frame() {
                Ok(mut ticket) => {
                    self.dirty = true;
                    ticket["state"] = self.status_line().into();
                    ticket.to_string()
                }
                Err(error) => format!("error {error}"),
            },
            ipc::Request::WeatherReload => match self.renderer.reload_weather() {
                Ok(()) => { self.dirty = true; "ok weather queued".to_owned() }
                Err(error) => format!("error {error}"),
            },
            ipc::Request::Clouds { look } => match self.apply_cloud_look(look.as_deref()) {
                Ok(active) => format!("ok clouds={}", active.as_str()),
                Err(error) => format!("error {error}"),
            },
            ipc::Request::Stop => {
                self.stopping = true;
                "ok stopping".to_owned()
            }
            ipc::Request::Control { monitor } => match self.toggle_control(&monitor) {
                Ok(enabled) => {
                    if enabled {
                        format!("ok control {monitor}")
                    } else {
                        "ok control released".to_owned()
                    }
                }
                Err(error) => format!("error {error}"),
            },
            ipc::Request::Body { body, instant } => match crate::body::Body::parse(&body) {
                Some(body) if instant || self.debug_mode => self.switch_body_now(body),
                Some(body) => self.fly_to_body(body),
                None => format!("error no body is called {body:?} (planets, moons, dwarf planets and asteroids by name)"),
            },
            ipc::Request::CelestialShow => self.celestial_status(),
            ipc::Request::CelestialFreeze => match unix_utc_timestamp(SystemTime::now()) {
                Some((seconds, _)) => {
                    self.set_fixed_time(seconds);
                    self.celestial_status()
                }
                None => {
                    "error system time is outside the supported Unix timestamp range".to_owned()
                }
            },
            ipc::Request::CelestialSun { yaw, pitch } => match celestial_direction(&yaw, &pitch) {
                Ok(direction) => {
                    self.celestial_sun = Some(direction);
                    self.celestial_sun_distance_earth_radii =
                        Some(MEAN_SUN_DISTANCE_EARTH_RADII as f32);
                    self.dirty = true;
                    self.celestial_status()
                }
                Err(error) => format!("error {error}"),
            },
            ipc::Request::CelestialMoon { yaw, pitch } => match celestial_direction(&yaw, &pitch) {
                Ok(direction) => {
                    self.celestial_moon = Some(direction);
                    self.celestial_moon_distance_earth_radii =
                        Some(MEAN_MOON_DISTANCE_EARTH_RADII as f32);
                    self.dirty = true;
                    self.celestial_status()
                }
                Err(error) => format!("error {error}"),
            },
            ipc::Request::CelestialLive => {
                self.celestial_sun = None;
                self.celestial_moon = None;
                self.celestial_sun_distance_earth_radii = None;
                self.celestial_moon_distance_earth_radii = None;
                self.restore_live_time();
                self.celestial_status()
            }
            ipc::Request::TimeShow => self.time_status(),
            ipc::Request::TimeUnix { seconds } => {
                self.set_fixed_time(seconds);
                self.time_status()
            }
            ipc::Request::TimeLive => {
                self.restore_live_time();
                self.time_status()
            }
        }
    }

    fn set_fixed_time(&mut self, seconds: i64) {
        // Isolated temporal captures can advance a fixed scene one second at
        // a time without treating each step as an editorial jump cut. Large
        // jumps and ordinary IPC retain the immediate re-metering behavior.
        let replay_step = std::env::var_os("EARTH_NATIVE_REPLAY_TIME").is_some_and(|v| v == "1")
            && self.time.mode == control::TimeMode::Paused
            && (self.time.anchor_scene as i64).abs_diff(seconds) <= 2;
        if !replay_step {
            self.renderer.snap_exposure();
        }
        self.time = control::TimeControl::paused(seconds as f64);
        self.active_unix_seconds = seconds;
        self.update_celestial_state(seconds);
        self.dirty = true;
    }

    fn restore_live_time(&mut self) {
        self.time = control::TimeControl::live();
        if let Some((seconds, _)) = unix_utc_timestamp(SystemTime::now()) {
            self.active_unix_seconds = seconds;
            self.update_celestial_state(seconds);
        }
        self.dirty = true;
    }

    fn displayed_celestial_fields(
        &self,
    ) -> (
        [f32; 3],
        [f32; 3],
        f32,
        f32,
        f32,
        f32,
        &'static str,
        &'static str,
    ) {
        if self.debug_mode {
            let sun = direction_array(self.debug_scene.sun_direction);
            let moon = direction_array(self.debug_scene.moon_direction);
            let (illumination, phase) = debug_moon_phase(sun, moon);
            (
                sun,
                moon,
                MEAN_SUN_DISTANCE_EARTH_RADII as f32,
                MEAN_MOON_DISTANCE_EARTH_RADII as f32,
                illumination,
                phase,
                "debug",
                "debug",
            )
        } else {
            (
                self.celestial_sun
                    .unwrap_or(self.celestial_state.sun_direction),
                self.celestial_moon
                    .unwrap_or(self.celestial_state.moon_direction),
                self.celestial_sun_distance_earth_radii
                    .unwrap_or(self.celestial_state.sun_distance_earth_radii),
                self.celestial_moon_distance_earth_radii
                    .unwrap_or(self.celestial_state.moon_distance_earth_radii),
                self.celestial_state.moon_illuminated_fraction,
                self.celestial_state.moon_phase_angle_radians,
                if self.celestial_sun.is_some() {
                    "manual"
                } else {
                    "live"
                },
                if self.celestial_moon.is_some() {
                    "manual"
                } else {
                    "live"
                },
            )
        }
    }

    fn celestial_detail_fields(&self) -> String {
        let (mut sun, moon, mut sun_distance, moon_distance, illumination, phase, mut sun_state, mut moon_state) =
            self.displayed_celestial_fields();
        let body = self.renderer.body();
        if body != Body::Earth {
            sun = self.celestial_sun.unwrap_or(crate::solar_system::state(&self.celestial_state, body).map_or(self.celestial_state.sun_direction, |state| state.sun_direction));
            sun_distance = self.celestial_sun_distance_earth_radii
                .unwrap_or(crate::solar_system::state(&self.celestial_state, body).map_or(self.celestial_state.sun_distance_earth_radii, |state| state.sun_distance_earth_radii));
            sun_state = if self.celestial_sun.is_some() { "manual" } else { "live" };
            moon_state = "hidden";
        }
        let sun_apparent_diameter_arcminutes =
            2.0 * angular_radius_degrees(
                SUN_RADIUS_KM / EARTH_EQUATORIAL_RADIUS_KM,
                sun_distance as f64,
            ) * 60.0;
        let moon_apparent_diameter_arcminutes =
            2.0 * angular_radius_degrees(
                MOON_RADIUS_KM / EARTH_EQUATORIAL_RADIUS_KM,
                moon_distance as f64,
            ) * 60.0;
        format!(
            "ephemeris={} time_mode={} active_unix_utc={} astronomy={} sun={} sun_yaw={:.3} sun_pitch={:.3} sun_distance_earth_radii={sun_distance:.3} sun_apparent_diameter_arcmin={sun_apparent_diameter_arcminutes:.3} moon={} moon_yaw={:.3} moon_pitch={:.3} moon_distance_earth_radii={moon_distance:.3} moon_apparent_diameter_arcmin={moon_apparent_diameter_arcminutes:.3} moon_illumination={illumination:.6} moon_phase_radians={phase:.6}",
            {
                // The moons' and small bodies' source: the Horizons file
                // (inside its window: "file"; outside: extrapolated) or JPL's
                // mean elements ("approximate").
                let body = self.renderer.body();
                match crate::ephemeris::installed() {
                    Some(file) => {
                        let jd = self.celestial_state.tt_days + 2_451_545.0;
                        let inside = jd >= file.window_jd.0 && jd <= file.window_jd.1;
                        let exact = crate::solar_system::state(&self.celestial_state, body).is_none_or(|state| state.exact);
                        format!("{}({}){}", if inside { "file" } else { "file-outside-window" }, file.len(), if exact { "" } else { ",body-approximate" })
                    }
                    None => "approximate".to_owned(),
                }
            },
            match self.time.mode { control::TimeMode::Live => "live", control::TimeMode::Paused => "fixed", control::TimeMode::Running => "running" },
            self.active_unix_seconds,
            self.astronomy_status(),
            sun_state,
            direction_yaw(sun),
            direction_pitch(sun),
            moon_state,
            direction_yaw(moon),
            direction_pitch(moon),
        )
    }

    fn astronomy_status(&self) -> &str {
        self.last_astronomy_error.as_deref().unwrap_or("ready")
    }

    fn time_status(&self) -> String {
        format!("ok time {}", self.celestial_detail_fields())
    }

    fn celestial_status(&self) -> String {
        format!(
            "ok celestial {} manual_sun={} manual_moon={} debug_scene={}",
            self.celestial_detail_fields(),
            self.celestial_sun.is_some(),
            self.celestial_moon.is_some(),
            if self.debug_mode {
                self.debug_scene.name
            } else {
                "none"
            },
        )
    }

    fn status_line(&self) -> String {
        let control = self
            .controlled_output
            .and_then(|id| self.outputs.get(&id))
            .and_then(|output| output.name.as_deref())
            .unwrap_or("none");
        let iss = if self.iss.last_error().is_some() {
            "degraded"
        } else if self.iss.tle_is_stale(self.active_unix_seconds) {
            "stale"
        } else {
            "ready"
        };
        let iss_tle_epoch = self
            .iss
            .tle_epoch_unix_seconds()
            .map_or_else(|| "none".to_owned(), |value| value.to_string());
        let iss_tle_age_hours = self
            .iss
            .tle_age_seconds(self.active_unix_seconds)
            .map_or(f64::NAN, |seconds| seconds as f64 / 3600.0);
        let view = if self.fixed_camera {
            "fixed".to_owned()
        } else {
            match self.view_mode {
                ViewMode::Onboard => match self.iss_state {
                    Some(state) => format!("iss iss_altitude_km={:.1} iss_ground_speed_km_s={:.2} heading={:.1} fov={:.0}",
                        state.altitude_km, state.ground_speed_km_s, self.pov_look.heading_degrees, self.pov_look.fov_degrees),
                    None => "iss".to_owned(),
                },
                ViewMode::Globe => "globe".to_owned(),
                ViewMode::FixedPov { latitude, longitude, altitude_km } =>
                    format!("pov pov_lat={latitude:.3} pov_lon={longitude:.3} pov_altitude_km={altitude_km:.1}"),
                ViewMode::LowOrbit => match self.low_orbit {
                    Some(orbit) => format!("orbit orbit_height_km={:.1} orbit_speed_km_s={:.3} orbit_minutes={:.0} heading={:.1} fov={:.0}",
                        orbit.height_km(), orbit.speed_km_s(), orbit.period_s() / 60.0, self.pov_look.heading_degrees, self.pov_look.fov_degrees),
                    None => "orbit".to_owned(),
                },
                ViewMode::Moon => format!("moon moon_yaw={:.1} moon_pitch={:.1} moon_distance_km={:.0}",
                    self.moon_camera.yaw_degrees(), self.moon_camera.pitch_degrees(),
                    self.moon_camera.distance_scale() * 1_737.4),
                ViewMode::Artemis => {
                    let unix = self.active_unix_seconds as f64;
                    let moon_km = crate::artemis::moon_relative_icrf_km(unix)
                        .map_or(f64::NAN, |p| (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt());
                    format!("artemis orion_moon_km={moon_km:.0} on_path={} looking_at={} heading={:.1} pitch={:.1} fov={:.1}",
                        crate::artemis::covers(unix), if self.artemis_at_earth { "earth" } else { "moon" }, self.artemis_look.heading_degrees,
                        self.artemis_look.pitch_degrees.unwrap_or(0.0), self.artemis_look.fov_degrees)
                }
            }
        };
        format!(
            "ok running outputs={} configured={} control={} world={} moving={:.1} view={} exposure_ev={:.2} night_ev={:.2} iss={} iss_tle_epoch={} iss_tle_age_hours={:.1} fps={} measured_fps={} {} frame_ms={:.2} motion_px_s={:.0} compositor_events={} wake_ms={:.1} {} {}",
            self.outputs.len(),
            self.window_count(),
            control,
            self.world.name(),
            self.glide.as_ref().map_or(0.0, |gliding| gliding.seconds_left(Instant::now()).max(0.0)),
            view,
            self.renderer.exposure_ev(),
            self.renderer.night_ev(),
            iss,
            iss_tle_epoch,
            iss_tle_age_hours,
            self.current_frame_rate(),
            self.measured_frame_rate(),
            self.smooth_fields(),
            self.last_render_ms,
            self.motion_rate_px_per_s,
            self.compositor_events,
            self.last_wake_ms,
            self.renderer.status_fields(),
            self.celestial_detail_fields(),
        )
    }

    fn is_interactive(&self, now: Instant) -> bool {
        self.pointer.dragging
            || self.keyboard_yaw != 0.0
            || self.keyboard_pitch != 0.0
            || self.fly_keys.iter().any(|&held| held)
            || now < self.interactive_until
    }

    fn mark_interactive(&mut self) {
        self.interactive_until = Instant::now() + INTERACTIVE_GRACE;
        self.idle_interval = IDLE_MIN_INTERVAL;
        self.dirty = true;
    }

    fn toggle_control(&mut self, monitor: &str) -> Result<bool, &'static str> {
        #[cfg(windows)]
        let pointed = self.win32.as_ref().filter(|_| monitor == "pointer").and_then(win32::Win32Parts::pointer_monitor);
        #[cfg(windows)]
        let monitor = pointed.as_deref().unwrap_or(monitor);
        let output_id = self
            .outputs
            .iter()
            .find_map(|(id, output)| (output.name.as_deref() == Some(monitor)).then_some(*id))
            .ok_or("selected monitor is not currently available")?;
        if self.controlled_output == Some(output_id) {
            self.release_control();
            return Ok(false);
        }

        self.release_control();
        self.apply_input_region(output_id, true);
        self.controlled_output = Some(output_id);
        self.mark_interactive();
        Ok(true)
    }

    fn release_control(&mut self) {
        if let Some(output_id) = self.controlled_output.take() {
            self.apply_input_region(output_id, false);
        }
        self.pointer = PointerState::default();
        self.keyboard_yaw = 0.0;
        self.keyboard_pitch = 0.0;
        self.camera.set_keyboard_axes(0.0, 0.0);
        self.moon_camera.set_keyboard_axes(0.0, 0.0);
    }

    fn apply_input_region(&mut self, output_id: u32, enabled: bool) {
        #[cfg(unix)]
        match self.x11.as_ref() {
            Some(x11) => x11.set_input(output_id, enabled),
            None => self.apply_layer_input(output_id, enabled),
        }
        #[cfg(windows)]
        if let Some(win32) = self.win32.as_ref() {
            win32.set_input(output_id, enabled);
        }
    }

    fn update_desktop_layout(&mut self) {
        let output_rectangles: Vec<_> = self
            .outputs
            .values()
            .filter_map(OutputState::logical_rect)
            .collect();
        let Some(first) = output_rectangles.first().copied() else {
            self.desktop = None;
            self.cached_projection = None;
            return;
        };
        let bounds = output_rectangles
            .iter()
            .copied()
            .skip(1)
            .fold(first, CameraRect::union);
        self.desktop = DesktopLayout::new(bounds).ok();
        for (output_id, output) in &self.outputs {
            if let Some(rect) = output.logical_rect() {
                self.renderer.set_viewport(
                    *output_id,
                    LogicalRect {
                        x: rect.origin.x,
                        y: rect.origin.y,
                        width: rect.size.x,
                        height: rect.size.y,
                    },
                );
            }
        }
        self.dirty = true;
        // Bounds changed here, so the memoized projection/focus is stale:
        // refresh it now while the layout is dirty so clean frames only read.
        self.refresh_projection_cache();
    }

    fn update_keyboard_axes(&mut self) {
        // On the globe WASD orbits too, faster than the arrows (Shift more).
        let (forward, right) = self.fly_axes();
        let (orbit_yaw, orbit_pitch) = if self.view_mode == ViewMode::Globe && !self.pov_active_view() {
            let speed = FLY_ORBIT_AXIS * if self.shift_held { FLY_BOOST } else { 1.0 };
            (right * speed, forward * speed)
        } else {
            (0.0, 0.0)
        };
        if self.view_mode == ViewMode::Moon {
            self.camera.set_keyboard_axes(0.0, 0.0);
            self.moon_camera.set_keyboard_axes(self.keyboard_yaw, self.keyboard_pitch);
            return;
        }
        self.moon_camera.set_keyboard_axes(0.0, 0.0);
        self.camera
            .set_keyboard_axes(self.keyboard_yaw + orbit_yaw, self.keyboard_pitch + orbit_pitch);
    }

    fn pov_active_view(&self) -> bool {
        matches!(self.view_mode, ViewMode::Onboard | ViewMode::LowOrbit | ViewMode::FixedPov { .. })
    }

    /// (forward, right) from the held WASD keys, each -1, 0 or 1.
    fn fly_axes(&self) -> (f32, f32) {
        let [w, a, s, d] = self.fly_keys.map(f32::from);
        (w - s, d - a)
    }

    /// WASD flight from the window: while a key is held the viewpoint moves
    /// over the Earth along a great circle, W where the camera looks, A/D
    /// sideways, and the view direction is carried along (parallel
    /// transport) so it does not swing. Leaving the ISS, the flight starts
    /// at its current place and heading; C (or `camera next`) returns.
    fn fly(&mut self, seconds: f32) {
        let (forward, right) = self.fly_axes();
        if (forward == 0.0 && right == 0.0) || !self.pov_active() {
            return;
        }
        if !self.stop_here() {
            return;
        }
        let ViewMode::FixedPov { latitude, longitude, altitude_km } = self.view_mode else { return };
        let boost = if self.shift_held { f64::from(FLY_BOOST) } else { 1.0 };
        // At the Earth's size, whatever the world's.
        let altitude = f64::from(altitude_km) * ground::Ground::earthly(self.world);
        let speed_km_s = altitude.max(100.0) * FLY_ALTITUDES_PER_SECOND * boost;
        let angle = speed_km_s * f64::from(seconds.min(0.1)) / (EARTH_EQUATORIAL_RADIUS_KM + altitude);
        let (new_latitude, new_longitude, new_heading) =
            fly_step(latitude, longitude, self.pov_look.heading_degrees, forward, right, angle as f32);
        self.view_mode = ViewMode::FixedPov { latitude: new_latitude, longitude: new_longitude, altitude_km };
        self.pov_look.heading_degrees = new_heading;
        self.dirty = true;
    }

    /// Turn a ride (the ISS or a low orbit) into a fixed viewpoint at its
    /// current place, altitude and absolute heading (the view does not
    /// jump). False when there is no place to stop at.
    fn stop_here(&mut self) -> bool {
        match self.view_mode {
            ViewMode::FixedPov { .. } => return true,
            ViewMode::LowOrbit => return self.leave_orbit_here(),
            ViewMode::Onboard => {}
            _ => return false,
        }
        let Some(state) = self.iss_state else { return false };
        let up = state.position.normalized();
        let latitude = up.z.clamp(-1.0, 1.0).asin().to_degrees().clamp(-89.9, 89.9);
        let longitude = (-up.y).atan2(up.x).to_degrees();
        let (_, north) = surface_frame(latitude, longitude);
        let east = up.cross(north).normalized();
        let level = (state.velocity - up * state.velocity.dot(up)).normalized();
        let heading = self.pov_look.heading_degrees.to_radians();
        let facing = level * heading.cos() + up.cross(level).normalized() * heading.sin();
        self.view_mode = ViewMode::FixedPov { latitude, longitude, altitude_km: state.altitude_km as f32 };
        self.pov_look.heading_degrees = facing.dot(east).atan2(facing.dot(north)).to_degrees().rem_euclid(360.0);
        true
    }

    /// The same from a low orbit, by the view last shown.
    fn leave_orbit_here(&mut self) -> bool {
        let Some(view) = self.presented_view else { return false };
        let (latitude, longitude, altitude_km) = ground::Ground::of(&self.celestial_state, self.world).below(view.pose.position);
        let (latitude, longitude) = (latitude.clamp(-89.9, 89.9) as f32, longitude as f32);
        let (up, north) = surface_frame(latitude, longitude);
        let east = up.cross(north).normalized();
        // Its right hand is level however far down it looks.
        let right = view.pose.right;
        let pitch = self.pov_look.pitch_degrees.unwrap_or(self.pov_auto_pitch);
        self.view_mode = ViewMode::FixedPov { latitude, longitude, altitude_km: altitude_km as f32 };
        self.pov_look.heading_degrees = (-right.dot(north)).atan2(right.dot(east)).to_degrees().rem_euclid(360.0);
        self.pov_look.pitch_degrees = Some(pitch);
        true
    }
}

/// How low and how high a viewpoint may stand over a world (km): 150 to
/// 40 000 over the Earth, as much of its radius over any other.
fn pov_altitudes(world: Body) -> (f32, f32) {
    let size = (1.0 / ground::Ground::earthly(world)) as f32;
    (150.0 * size, 40_000.0 * size)
}

fn orbit_delta_from_surface_motion(delta_x: f64, delta_y: f64) -> (f32, f32) {
    // wl_pointer positions use a top-left origin, while Unreal's MouseY axis
    // increases when the pointer moves up. Keep the camera API in Unreal's
    // convention and translate at the Wayland boundary.
    (delta_x as f32, -(delta_y as f32))
}

impl NativeApp {
    /// Switch between the window and the whole globe, at the world one is at:
    /// the ISS and the globe at the Earth, a low orbit and the globe
    /// anywhere else.
    fn cycle_view(&mut self) -> &'static str {
        let left = self.leave();
        self.leave_artemis_time();
        let close = self.pov_active_view();
        let centre = self.view_centre_j2000().filter(|_| left.as_ref().is_some_and(|left| left.world() == self.world));
        if self.world == Body::Earth {
            if close {
                // The wide view opens on what the close view is looking at;
                // C again goes back there. Looking at the sky: under the ISS.
                let close_view = self.view_mode;
                match centre {
                    Some(centre) => {
                        self.set_globe(Body::Earth, centre, f64::from(self.camera.distance_scale()));
                        self.view_before_globe = Some(close_view);
                    }
                    None => {
                        self.fixed_camera = false;
                        self.view_mode = ViewMode::Globe;
                    }
                }
            } else {
                self.fixed_camera = false;
                self.view_mode = self.view_before_globe.take().unwrap_or(ViewMode::Onboard);
            }
        } else if close {
            let world = self.world;
            let close_view = (self.view_mode, self.low_orbit);
            let direction = centre.unwrap_or_else(|| travel::arrival_direction(&self.celestial_state, world, [1.0, 0.0, 0.0]));
            self.set_globe(world, direction, travel::arrival_radii(world));
            (self.view_before_globe, self.low_orbit) = (Some(close_view.0), close_view.1);
        } else {
            match self.view_before_globe.take() {
                // Back to the place one looked at from, or the orbit one was in.
                Some(view @ ViewMode::FixedPov { .. }) => {
                    self.fixed_camera = false;
                    self.view_mode = view;
                }
                _ => self.set_orbit_view(self.world, left.as_ref(), centre),
            }
        }
        self.come_from(left);
        match (self.pov_active_view(), self.world) {
            (false, _) => "globe",
            (true, Body::Earth) => "iss",
            (true, _) => "orbit",
        }
    }

    /// The whole globe of the world one is at (the Earth's stays under the
    /// ISS).
    fn enter_globe(&mut self, instant: bool) {
        let left = if instant { None } else { self.leave() };
        self.leave_artemis_time();
        match self.world {
            Body::Earth => {
                self.fixed_camera = false;
                self.view_before_globe = None;
                self.view_mode = ViewMode::Globe;
            }
            _ if !self.pov_active_view() => {}
            world => {
                let direction = self.view_centre_j2000()
                    .unwrap_or_else(|| travel::arrival_direction(&self.celestial_state, world, [1.0, 0.0, 0.0]));
                self.set_globe(world, direction, travel::arrival_radii(world));
            }
        }
        self.come_from(left);
    }

    /// Hover at ISS altitude ~6 degrees (670 km) from the strongest aurora
    /// in the dark and face it, from the side whose horizon is darkest: its
    /// 110-250 km curtains then stand just above the horizon against black
    /// sky, as in ISS window photographs.
    fn aim_at_aurora(&mut self) -> String {
        if self.debug_mode {
            return "error camera setter requires normal mode".into();
        }
        let Some(weather) = self.renderer.weather_state() else {
            return "error no NOAA aurora data yet (is earth-native-weather running?)".into();
        };
        let (path, width, height) = (weather.texture.clone(), weather.width as usize, weather.height as usize);
        let fields = match std::fs::read(&path) {
            Ok(fields) => fields,
            Err(error) => return format!("error reading {}: {error}", path.display()),
        };
        let Some((latitude, longitude, probability)) =
            crate::weather::strongest_dark_aurora(&fields, width, height, self.celestial_state.sun_direction)
        else {
            return "error no dark auroral zone right now".into();
        };
        let (camera_latitude, camera_longitude, heading) =
            crate::weather::aurora_vantage(latitude, longitude, 6.0, self.celestial_state.sun_direction);
        let left = self.leave();
        self.leave_artemis_time();
        self.world = Body::Earth;
        self.low_orbit = None;
        self.view_before_globe = None;
        self.fixed_camera = false;
        self.view_mode = ViewMode::FixedPov { latitude: camera_latitude, longitude: camera_longitude, altitude_km: 420.0 };
        self.pov_look = PovLook { heading_degrees: heading, pitch_degrees: Some(15.0), fov_degrees: PovLook::default().fov_degrees };
        self.come_from(left);
        format!("ok camera=aurora aurora_lat={latitude:.1} aurora_lon={longitude:.1} probability={:.0}% camera_lat={camera_latitude:.1} camera_lon={camera_longitude:.1} heading={heading:.0}{}",
            probability * 100.0,
            if probability < 0.05 { " (quiet oval: faint)" } else { "" })
    }

    /// Look ahead again with the default lens (the view mode stays).
    fn reset_look(&mut self) {
        match self.view_mode {
            ViewMode::Moon => {
                self.moon_camera = moon_orbit_camera();
                self.renderer.snap_exposure();
                self.mark_interactive();
                return;
            }
            ViewMode::Artemis => {
                self.artemis_look = artemis_default_look();
                self.mark_interactive();
                return;
            }
            _ => {}
        }
        let heading = match self.view_mode {
            ViewMode::FixedPov { .. } => self.pov_look.heading_degrees,
            _ => PovLook::default().heading_degrees,
        };
        self.pov_look = PovLook { heading_degrees: heading, ..PovLook::default() };
        self.renderer.snap_exposure();
        self.mark_interactive();
    }

    /// Field-of-view scale for look-around rates (1 at the default lens).
    fn pov_scale(&self) -> f32 {
        self.pov_look.fov_degrees / PovLook::default().fov_degrees
    }

    /// Turn the window view: heading to the right, pitch further down.
    fn turn_pov(&mut self, heading_degrees: f32, pitch_down_degrees: f32) -> bool {
        if heading_degrees == 0.0 && pitch_down_degrees == 0.0 {
            return false;
        }
        let pitch = self.pov_look.pitch_degrees.unwrap_or(self.pov_auto_pitch);
        self.pov_look.heading_degrees = (self.pov_look.heading_degrees + heading_degrees).rem_euclid(360.0);
        self.pov_look.pitch_degrees = Some((pitch + pitch_down_degrees).clamp(-89.0, 89.0));
        self.dirty = true;
        true
    }

    /// Control-mode drag (camera convention: x right, y up). From the ISS or
    /// a fixed viewpoint it grabs the view and turns the camera; otherwise it
    /// orbits the globe.
    fn control_drag(&mut self, delta_x: f32, delta_y: f32) -> bool {
        // Steering takes over from a flight in progress.
        self.flight = None;
        self.globe_turn = None;
        match self.view_mode {
            ViewMode::Moon => return self.moon_camera.orbit_mouse(delta_x, delta_y),
            ViewMode::Artemis => {
                let degrees = POV_DRAG_DEGREES_PER_PIXEL * self.artemis_look.fov_degrees / PovLook::default().fov_degrees;
                return self.turn_artemis(-delta_x * degrees, -delta_y * degrees);
            }
            _ => {}
        }
        if !self.pov_active() {
            return self.camera.orbit_mouse(delta_x, delta_y);
        }
        let degrees = POV_DRAG_DEGREES_PER_PIXEL * self.pov_scale();
        self.turn_pov(-delta_x * degrees, delta_y * degrees)
    }

    /// Look around aboard Orion: heading to the right, pitch up, from the
    /// direction of the Moon.
    fn turn_artemis(&mut self, heading_degrees: f32, pitch_up_degrees: f32) -> bool {
        if heading_degrees == 0.0 && pitch_up_degrees == 0.0 {
            return false;
        }
        let look = &mut self.artemis_look;
        look.heading_degrees = (look.heading_degrees + heading_degrees + 180.0).rem_euclid(360.0) - 180.0;
        look.pitch_degrees = Some((look.pitch_degrees.unwrap_or(0.0) + pitch_up_degrees).clamp(-89.0, 89.0));
        self.dirty = true;
        true
    }

    /// Zoom per wheel notch or Q/E press, in `control_zoom` steps (one step
    /// scales by 0.84): 3 % per notch, 10 % with Ctrl held. The IPC `zoom`
    /// keeps whole steps.
    pub(crate) const INPUT_ZOOM_STEP: f32 = 0.174_7; // ln 0.97 / ln 0.84
    pub(crate) const INPUT_ZOOM_STEP_CTRL: f32 = 0.604_3; // ln 0.90 / ln 0.84

    pub(crate) fn input_zoom_step(ctrl_held: bool) -> f32 {
        if ctrl_held {
            Self::INPUT_ZOOM_STEP_CTRL
        } else {
            Self::INPUT_ZOOM_STEP
        }
    }

    /// Control-mode zoom, positive steps in: the window lens's field of view
    /// (8-120 degrees) from the ISS or a fixed viewpoint, else the orbit.
    fn control_zoom(&mut self, steps: f32) -> bool {
        match self.view_mode {
            ViewMode::Moon => return self.moon_camera.zoom_steps(steps),
            ViewMode::Artemis => {
                let fov = (self.artemis_look.fov_degrees * 0.84_f32.powf(steps)).clamp(ARTEMIS_MIN_FOV_DEGREES, POV_MAX_FOV_DEGREES);
                if fov == self.artemis_look.fov_degrees {
                    return false;
                }
                self.artemis_look.fov_degrees = fov;
                self.dirty = true;
                return true;
            }
            _ => {}
        }
        if !self.pov_active() {
            return self.camera.zoom_steps(steps);
        }
        let fov = (self.pov_look.fov_degrees * 0.84_f32.powf(steps)).clamp(POV_MIN_FOV_DEGREES, POV_MAX_FOV_DEGREES);
        if fov == self.pov_look.fov_degrees {
            return false;
        }
        self.pov_look.fov_degrees = fov;
        self.dirty = true;
        true
    }

    /// Keyboard control shared by the Wayland and Xorg frontends (Linux
    /// evdev key codes): arrows orbit (or look around from the ISS), W/A/S/D
    /// fly over the Earth while held (orbit faster on the globe), Shift
    /// boosts them, Q/E zoom, C switches between the window (the ISS, or a
    /// low orbit of another world) and the globe, H goes home to the ISS, R
    /// resets the look, Esc releases control, and Ctrl+Left/Right tours the bodies.
    fn handle_evdev_key(&mut self, key: u32, pressed: bool, ctrl_held: bool) {
        if self.controlled_output.is_none() {
            return;
        }
        if pressed {
            self.flight = None;
            self.globe_turn = None;
        }
        if pressed && ctrl_held && (key == 105 || key == 106) {
            let bodies = crate::body::Body::tour();
            let current = self.world;
            let current_index = bodies.iter().position(|body| *body == current).unwrap_or(0);
            let next_index = if key == 106 {
                (current_index + 1) % bodies.len()
            } else {
                (current_index + bodies.len() - 1) % bodies.len()
            };
            self.fly_to_body(bodies[next_index]);
            self.dirty = true;
            self.mark_interactive();
            return;
        }
        match key {
            1 if pressed => self.release_control(),
            // C: window <-> globe; H: the ISS; R: ahead, the default lens.
            46 if pressed => {
                self.cycle_view();
                return;
            }
            35 if pressed => {
                if !self.riding_iss() {
                    self.go_to_orbit(Some(Body::Earth), false);
                }
                return;
            }
            19 if pressed => {
                self.reset_look();
                return;
            }
            // Shift boosts WASD; W A S D fly (or orbit the globe).
            42 | 54 => self.shift_held = pressed,
            17 => self.fly_keys[0] = pressed,
            30 => self.fly_keys[1] = pressed,
            31 => self.fly_keys[2] = pressed,
            32 => self.fly_keys[3] = pressed,
            105 => self.keyboard_yaw = if pressed { -1.0 } else { 0.0 },
            106 => self.keyboard_yaw = if pressed { 1.0 } else { 0.0 },
            103 => self.keyboard_pitch = if pressed { 1.0 } else { 0.0 },
            108 => self.keyboard_pitch = if pressed { -1.0 } else { 0.0 },
            16 if pressed => {
                if self.control_zoom(-Self::input_zoom_step(ctrl_held)) {
                    self.mark_interactive();
                }
            }
            18 if pressed => {
                if self.control_zoom(Self::input_zoom_step(ctrl_held)) {
                    self.mark_interactive();
                }
            }
            _ => return,
        }
        self.update_keyboard_axes();
        if pressed {
            self.mark_interactive();
        }
    }
}

fn parse_look(heading: &str, pitch: &str, fov: &str) -> Result<PovLook, &'static str> {
    let heading = heading.parse::<f32>().map_err(|_| "heading must be degrees")?;
    let pitch = if pitch == "auto" {
        None
    } else {
        Some(pitch.parse::<f32>().ok().filter(|p| (-89.0..=89.0).contains(p)).ok_or("pitch must be auto or degrees in [-89,89]")?)
    };
    let fov = fov.parse::<f32>().ok()
        .filter(|f| (POV_MIN_FOV_DEGREES..=POV_MAX_FOV_DEGREES).contains(f))
        .ok_or("field of view must be 8-120 degrees")?;
    if !heading.is_finite() {
        return Err("heading must be finite");
    }
    Ok(PovLook { heading_degrees: heading, pitch_degrees: pitch, fov_degrees: fov })
}

fn celestial_direction(yaw: &str, pitch: &str) -> Result<[f32; 3], &'static str> {
    let yaw = yaw
        .parse::<f32>()
        .map_err(|_| "celestial yaw must be finite degrees")?;
    let pitch = pitch
        .parse::<f32>()
        .map_err(|_| "celestial pitch must be finite degrees")?;
    if !yaw.is_finite() || !pitch.is_finite() {
        return Err("celestial angles must be finite");
    }
    if !(-90.0..=90.0).contains(&pitch) {
        return Err("celestial pitch must be in [-90,90] degrees");
    }
    let yaw = yaw.to_radians();
    let pitch = pitch.to_radians();
    let direction = [
        pitch.cos() * yaw.cos(),
        pitch.cos() * yaw.sin(),
        pitch.sin(),
    ];
    direction
        .iter()
        .all(|value| value.is_finite())
        .then_some(direction)
        .ok_or("celestial direction is not finite")
}

fn direction_array(direction: Vec3) -> [f32; 3] {
    [direction.x, direction.y, direction.z]
}

fn direction_yaw(direction: [f32; 3]) -> f32 {
    direction[1]
        .atan2(direction[0])
        .to_degrees()
        .rem_euclid(360.0)
}

fn direction_pitch(direction: [f32; 3]) -> f32 {
    direction[2].clamp(-1.0, 1.0).asin().to_degrees()
}

#[cfg(test)]
fn active_timestamp(fixed_unix_seconds: Option<i64>, wall: (i64, i32)) -> (i64, i32) {
    fixed_unix_seconds.map_or(wall, |seconds| (seconds, 0))
}

fn debug_moon_phase(sun: [f32; 3], moon: [f32; 3]) -> (f32, f32) {
    let separation = sun
        .into_iter()
        .zip(moon)
        .map(|(left, right)| left * right)
        .sum::<f32>()
        .clamp(-1.0, 1.0)
        .acos();
    let phase = std::f32::consts::PI - separation;
    ((1.0 + phase.cos()) * 0.5, phase)
}

fn angular_radius_degrees(radius_earth_radii: f64, distance_earth_radii: f64) -> f64 {
    (radius_earth_radii / distance_earth_radii.max(radius_earth_radii))
        .clamp(0.0, 0.999_999_999)
        .asin()
        .to_degrees()
}

pub(crate) fn continuous_rendering() -> bool {
    static CONTINUOUS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CONTINUOUS.get_or_init(|| std::env::var_os("EARTH_NATIVE_CONTINUOUS").is_some_and(|value| value == "1"))
}

/// One flight step: from (latitude, longitude) facing `heading` (degrees
/// from north), move `angle` radians of arc along the great circle toward
/// forward/right (-1..1); returns the new place and the parallel-transported
/// heading.
fn fly_step(latitude: f32, longitude: f32, heading: f32, forward: f32, right: f32, angle: f32) -> (f32, f32, f32) {
    let (up, north) = surface_frame(latitude, longitude);
    let east = up.cross(north).normalized();
    let heading = heading.to_radians();
    let facing = (north * heading.cos() + east * heading.sin()).normalized();
    let side = up.cross(facing).normalized();
    let travel = (facing * forward + side * right).normalized();
    let (sin, cos) = (angle.sin(), angle.cos());
    let new_up = (up * cos + travel * sin).normalized();
    // Parallel transport: the component along the travel turns with the
    // great circle, the rest is unchanged.
    let along = facing.dot(travel);
    let new_facing = (facing - travel * along + (travel * cos - up * sin) * along).normalized();
    let new_latitude = new_up.z.clamp(-1.0, 1.0).asin().to_degrees().clamp(-89.9, 89.9);
    let new_longitude = (-new_up.y).atan2(new_up.x).to_degrees();
    let (_, new_north) = surface_frame(new_latitude, new_longitude);
    let new_east = new_up.cross(new_north).normalized();
    let new_heading = new_facing.dot(new_east).atan2(new_facing.dot(new_north)).to_degrees().rem_euclid(360.0);
    (new_latitude, new_longitude, new_heading)
}

/// Local vertical and north at a latitude/longitude, in the scene's
/// longitude-mirrored frame (as `onboard_pose` builds a fixed viewpoint).
fn surface_frame(latitude: f32, longitude: f32) -> (Vec3, Vec3) {
    let (lat, lon) = (f64::from(latitude).to_radians(), f64::from(longitude).to_radians());
    let direction = crate::orbit::scene_direction(lat, lon);
    let up = Vec3::new(direction[0] as f32, direction[1] as f32, direction[2] as f32);
    let north = Vec3::new((-lat.sin() * lon.cos()) as f32, (lat.sin() * lon.sin()) as f32, lat.cos() as f32);
    (up, north)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wasd_flight_follows_great_circles() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.05;
        // East along the equator: longitude grows, latitude and heading stay.
        let (lat, lon, heading) = fly_step(0.0, 10.0, 90.0, 1.0, 0.0, 5.0_f32.to_radians());
        assert!(near(lat, 0.0) && near(lon, 15.0) && near(heading, 90.0), "{lat} {lon} {heading}");
        // North: latitude grows by the arc.
        let (lat, lon, heading) = fly_step(10.0, 20.0, 0.0, 1.0, 0.0, 30.0_f32.to_radians());
        assert!(near(lat, 40.0) && near(lon, 20.0) && near(heading, 0.0), "{lat} {lon} {heading}");
        // Over the pole: down the far side, now facing south.
        let (lat, lon, heading) = fly_step(80.0, 0.0, 0.0, 1.0, 0.0, 20.0_f32.to_radians());
        assert!(near(lat, 80.0) && near(lon.abs(), 180.0) && near(heading, 180.0), "{lat} {lon} {heading}");
        // S goes back, D strafes right (east when facing north).
        let (lat, ..) = fly_step(10.0, 0.0, 0.0, -1.0, 0.0, 5.0_f32.to_radians());
        assert!(near(lat, 5.0), "{lat}");
        let (lat, lon, _) = fly_step(0.0, 0.0, 0.0, 0.0, 1.0, 5.0_f32.to_radians());
        assert!(near(lat, 0.0) && near(lon, 5.0), "{lat} {lon}");
    }

    #[test]
    fn the_reported_rate_is_the_timers_interval() {
        for rate in [1, 8, 10, 15, 20, 24, 30, 40, 60] {
            assert_eq!(frame_rate_of(frame_interval(rate)), rate);
        }
        assert_eq!(frame_rate_of(Duration::from_millis(100)), 10);
        assert_eq!(frame_rate_of(Duration::ZERO), 0);
    }

    #[test]
    fn frame_intervals_match_the_native_idle_interactive_policy() {
        assert_eq!(
            frame_interval(IDLE_FRAME_RATE),
            Duration::from_nanos(66_666_666)
        );
        assert_eq!(
            frame_interval(INTERACTIVE_FRAME_RATE),
            Duration::from_nanos(33_333_333)
        );
        assert_eq!(frame_interval(DEBUG_FRAME_RATE), Duration::from_millis(100));
    }

    #[test]
    fn motion_cadence_steps_the_picture_at_most_two_pixels() {
        // Still or slow: the mode's own rate.
        assert_eq!(motion_frame_rate(0.0, f32::INFINITY), 0);
        assert_eq!(motion_frame_rate(f32::NAN, f32::INFINITY), 0);
        assert_eq!(motion_frame_rate(18.0, f32::INFINITY), 0);
        // The ladder rung that keeps steps at 2 px or less.
        assert_eq!(motion_frame_rate(30.0, f32::INFINITY), 15);
        assert_eq!(motion_frame_rate(39.0, f32::INFINITY), 20);
        // The zoomed globe following the ISS (~95 px/s).
        assert_eq!(motion_frame_rate(95.0, f32::INFINITY), 60);
        assert_eq!(motion_frame_rate(5000.0, f32::INFINITY), MOTION_MAX_FRAME_RATE);
        // A heavy frame caps it at the GPU share: 12.5 ms -> 40 fps at most.
        assert_eq!(motion_frame_rate(95.0, MOTION_GPU_SHARE * 1000.0 / 12.5), 40);
        assert_eq!(motion_frame_rate(95.0, 9.0), 0);
        for rate in MOTION_FRAME_RATES {
            assert_eq!(240 % rate, 0, "{rate} fps does not divide 240 Hz");
            assert_eq!(120 % rate, 0, "{rate} fps does not divide 120 Hz");
        }
    }

    #[test]
    fn view_motion_follows_the_ground_not_just_the_turn() {
        // The globe camera at 510 km following the ISS: it turns about the
        // Earth's centre by `turn`, looking at it.
        let distance = SCENE_EARTH_RADIUS * 1.08;
        let tan = 0.4;
        let view = |angle: f32| {
            let (sin, cos) = angle.sin_cos();
            ViewSample {
                pose: CameraPose {
                    position: Vec3::new(distance * cos, distance * sin, 0.0),
                    forward: Vec3::new(-cos, -sin, 0.0),
                    right: Vec3::new(-sin, cos, 0.0),
                    up: Vec3::new(0.0, 0.0, 1.0),
                },
                tan_half_fov_x: tan,
                tan_half_fov_y: tan,
                to_moon: None,
            }
        };
        let turn = 1.0e-3_f32;
        let (a, b) = (view(0.0), view(turn));
        let still = reprojected_ndc(&a, &a, Vec2::new(0.3, -0.2)).unwrap();
        assert!((still.x - 0.3).abs() < 1.0e-5 && (still.y + 0.2).abs() < 1.0e-5, "{still:?}");
        // The ground under the camera streams by R * turn / altitude, about
        // 12.5x the turn itself.
        let nadir = reprojected_ndc(&a, &b, Vec2::new(0.0, 0.0)).unwrap();
        let altitude = distance - SCENE_EARTH_RADIUS;
        let expected = SCENE_EARTH_RADIUS * turn / (altitude * tan);
        assert!((nadir.x.abs() - expected).abs() < 0.01 * expected, "{} vs {expected}", nadir.x);
        assert!(nadir.y.abs() < 1.0e-5);
        // Past the limb, the sky only turns with the camera.
        let wide = |mut sample: ViewSample| {
            sample.tan_half_fov_x = 3.0;
            sample.tan_half_fov_y = 3.0;
            sample
        };
        let (a, b) = (wide(a), wide(b));
        let sky = reprojected_ndc(&a, &b, Vec2::new(0.9, 0.0)).unwrap();
        let slope = 0.9 * 3.0_f32;
        let expected = turn * (1.0 + slope * slope) / 3.0;
        assert!(((sky.x - 0.9).abs() - expected).abs() < 0.02 * expected, "{} vs {expected}", sky.x - 0.9);
    }

    #[test]
    fn frame_cadence_reports_rendered_frames_per_second() {
        let start = Instant::now();
        let mut cadence = FrameCadence::new(start);
        assert_eq!(cadence.measured_per_second, 0);
        // Ten frames inside the first second publish when the window closes.
        for i in 1..=10 {
            cadence.record_render(start + Duration::from_millis(i * 90));
        }
        cadence.record_render(start + Duration::from_millis(1000));
        assert_eq!(cadence.measured_per_second, 10);
        // Still the measure a moment later; once nothing was drawn for a
        // while (every output covered), what was counted since.
        assert_eq!(cadence.per_second(start + Duration::from_millis(1500)), 10);
        assert_eq!(cadence.per_second(start + Duration::from_secs(31)), 0);
    }

    #[test]
    fn frame_cadence_detects_a_stalled_renderer() {
        let start = Instant::now();
        let mut cadence = FrameCadence::new(start);
        for i in 1..=10 {
            cadence.record_render(start + Duration::from_millis(i * 90));
        }
        cadence.record_render(start + Duration::from_millis(1000));
        // A stall follows: nothing renders for a full second, then one frame.
        cadence.record_render(start + Duration::from_millis(2000));
        assert_eq!(cadence.measured_per_second, 1);
    }

    #[test]
    fn celestial_angles_use_source_facing_world_directions() {
        let direction = celestial_direction("90", "30").unwrap();
        assert!(direction[0].abs() < 0.0001);
        assert!((direction[1] - 0.8660254).abs() < 0.0001);
        assert!((direction[2] - 0.5).abs() < 0.0001);
        assert!((direction_yaw(direction) - 90.0).abs() < 0.001);
        assert!((direction_pitch(direction) - 30.0).abs() < 0.001);
        assert!(celestial_direction("0", "91").is_err());
        assert!(celestial_direction("nan", "0").is_err());
    }

    #[test]
    fn fixed_time_uses_zero_microseconds_and_live_time_uses_the_wall_sample() {
        assert_eq!(active_timestamp(None, (123, 456_789)), (123, 456_789));
        assert_eq!(active_timestamp(Some(-42), (123, 456_789)), (-42, 0));
    }

    #[test]
    fn debug_phase_is_derived_from_sun_moon_separation() {
        let (new_fraction, new_phase) = debug_moon_phase([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
        assert!(new_fraction.abs() < 1.0e-6);
        assert!((new_phase - std::f32::consts::PI).abs() < 1.0e-6);

        let (full_fraction, full_phase) = debug_moon_phase([1.0, 0.0, 0.0], [-1.0, 0.0, 0.0]);
        assert!((full_fraction - 1.0).abs() < 1.0e-6);
        assert!(full_phase.abs() < 1.0e-6);
    }

    #[test]
    fn physical_body_sizes_match_half_degree_sky_discs() {
        let sun_diameter_arcminutes =
            2.0 * angular_radius_degrees(
                SUN_RADIUS_KM / EARTH_EQUATORIAL_RADIUS_KM,
                MEAN_SUN_DISTANCE_EARTH_RADII,
            ) * 60.0;
        let moon_diameter_arcminutes =
            2.0 * angular_radius_degrees(
                MOON_RADIUS_KM / EARTH_EQUATORIAL_RADIUS_KM,
                MEAN_MOON_DISTANCE_EARTH_RADII,
            ) * 60.0;
        assert!((31.0..=33.0).contains(&sun_diameter_arcminutes));
        assert!((30.0..=33.0).contains(&moon_diameter_arcminutes));
    }

    #[test]
    fn wayland_pointer_y_is_translated_to_unreal_mouse_y() {
        assert_eq!(orbit_delta_from_surface_motion(12.5, -8.0), (12.5, 8.0));
        assert_eq!(orbit_delta_from_surface_motion(-3.0, 6.0), (-3.0, -6.0));
    }
}
