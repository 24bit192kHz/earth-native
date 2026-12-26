//! The control surface's side of the renderer: JSON requests on the socket,
//! the subscription stream the overlay panel listens to, the time engine
//! (live, paused or running at any rate), camera flights to places,
//! picking what lies under a screen point, and bookmarks.
//!
//! The text protocol of `ipc` keeps working unchanged; a request line that
//! starts with `{` is JSON (docs/CONTROL.md has the contract).

use super::*;
use serde_json::{json, Value};
use std::{
    io::{ErrorKind, Read, Write},
    sync::Arc,
    path::PathBuf,
};

// ---------------------------------------------------------------- time ----

/// What the scene's clock does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum TimeMode {
    /// The wall clock.
    Live,
    /// One moment, held.
    Paused,
    /// Moving at `rate` scene seconds per wall second (negative: backwards).
    Running,
}

/// The scene's clock. Paused and running times are kept as f64 seconds so
/// a slow rate moves the Sun and the ISS smoothly between whole seconds.
#[derive(Clone, Copy, Debug)]
pub(super) struct TimeControl {
    pub mode: TimeMode,
    /// Scene unix seconds at `anchor_wall` (paused: the moment shown).
    pub anchor_scene: f64,
    pub anchor_wall: Instant,
    pub rate: f64,
}

/// Fastest scene rate: a day every wall second either way.
pub(super) const MAX_TIME_RATE: f64 = 86_400.0;

impl TimeControl {
    pub fn live() -> Self {
        Self { mode: TimeMode::Live, anchor_scene: 0.0, anchor_wall: Instant::now(), rate: 1.0 }
    }

    pub fn paused(at: f64) -> Self {
        Self { mode: TimeMode::Paused, anchor_scene: at, anchor_wall: Instant::now(), rate: 0.0 }
    }

    pub fn is_live(&self) -> bool {
        self.mode == TimeMode::Live
    }

    pub fn is_running(&self) -> bool {
        self.mode == TimeMode::Running
    }

    /// Scene unix seconds now; `wall_unix` is the wall clock's.
    pub fn scene_seconds(&self, now: Instant, wall_unix: f64) -> f64 {
        match self.mode {
            TimeMode::Live => wall_unix,
            TimeMode::Paused => self.anchor_scene,
            TimeMode::Running => self.anchor_scene + self.rate * now.saturating_duration_since(self.anchor_wall).as_secs_f64(),
        }
    }

    /// The scene time as (whole seconds, microseconds), the renderer's form.
    pub fn timestamp(&self, now: Instant, wall: (i64, i32)) -> (i64, i32) {
        if self.is_live() {
            return wall;
        }
        let wall_unix = wall.0 as f64 + f64::from(wall.1) * 1.0e-6;
        let scene = self.scene_seconds(now, wall_unix);
        let seconds = scene.floor();
        (seconds as i64, (((scene - seconds) * 1.0e6) as i32).clamp(0, 999_999))
    }

    fn rebase(&mut self, now: Instant, wall_unix: f64) {
        self.anchor_scene = self.scene_seconds(now, wall_unix);
        self.anchor_wall = now;
    }

    /// Runs the clock at `rate` from the moment shown. 1x within a second of
    /// the wall clock is live again; 0 pauses.
    pub fn set_rate(&mut self, rate: f64, now: Instant, wall_unix: f64) {
        let rate = rate.clamp(-MAX_TIME_RATE, MAX_TIME_RATE);
        self.rebase(now, wall_unix);
        self.rate = rate;
        self.mode = if rate == 0.0 {
            TimeMode::Paused
        } else if (rate - 1.0).abs() < 1.0e-9 && (self.anchor_scene - wall_unix).abs() < 1.0 {
            TimeMode::Live
        } else {
            TimeMode::Running
        };
    }

    /// Jumps to `at`, keeping the rate (live time keeps flowing at 1x from
    /// there).
    pub fn jump_to(&mut self, at: f64, now: Instant) {
        self.anchor_scene = at;
        self.anchor_wall = now;
        if self.mode == TimeMode::Live {
            self.mode = TimeMode::Running;
            self.rate = 1.0;
        }
    }

    pub fn step(&mut self, seconds: f64, now: Instant, wall_unix: f64) {
        self.rebase(now, wall_unix);
        let at = self.anchor_scene + seconds;
        self.jump_to(at, now);
    }

    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            TimeMode::Live => "live",
            TimeMode::Paused => "paused",
            TimeMode::Running => "running",
        }
    }
}

// ------------------------------------------------------------- flights ----

/// A free camera's place and look (FixedPov plus its lens).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PovTarget {
    pub lat: f64,
    pub lon: f64,
    pub alt_km: f64,
    /// Compass heading of the view centre, degrees from north.
    pub heading: f64,
    /// Degrees the view centre lies below the horizontal.
    pub pitch: f64,
    pub fov: f64,
}

/// A smooth move of the free camera.
#[derive(Clone, Copy, Debug)]
pub(super) struct Flight {
    pub from: PovTarget,
    pub to: PovTarget,
    pub start: Instant,
    pub seconds: f64,
    /// The world's radius.
    pub radius_km: f64,
}

/// A smooth turn of the globe camera (fixed orbit).
#[derive(Clone, Copy, Debug)]
pub(super) struct GlobeTurn {
    pub from: (f32, f32, f32),
    pub to: (f32, f32, f32),
    pub start: Instant,
    pub seconds: f64,
}

fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn unit(lat: f64, lon: f64) -> [f64; 3] {
    let (la, lo) = (lat.to_radians(), lon.to_radians());
    [la.cos() * lo.cos(), la.cos() * lo.sin(), la.sin()]
}

fn lat_lon(v: [f64; 3]) -> (f64, f64) {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1.0e-12);
    ((v[2] / n).clamp(-1.0, 1.0).asin().to_degrees(), v[1].atan2(v[0]).to_degrees())
}

/// Great-circle angle between two places, radians.
pub(super) fn arc(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (u, v) = (unit(a.0, a.1), unit(b.0, b.1));
    let dot = (u[0] * v[0] + u[1] * v[1] + u[2] * v[2]).clamp(-1.0, 1.0);
    dot.acos()
}

/// The point `distance_rad` from (lat, lon) along compass `azimuth_deg`.
pub(super) fn destination(lat: f64, lon: f64, azimuth_deg: f64, distance_rad: f64) -> (f64, f64) {
    let (la, lo, az) = (lat.to_radians(), lon.to_radians(), azimuth_deg.to_radians());
    let la2 = (la.sin() * distance_rad.cos() + la.cos() * distance_rad.sin() * az.cos()).clamp(-1.0, 1.0).asin();
    let lo2 = lo + (az.sin() * distance_rad.sin() * la.cos()).atan2(distance_rad.cos() - la.sin() * la2.sin());
    (la2.to_degrees(), ((lo2.to_degrees() + 540.0) % 360.0) - 180.0)
}

fn shortest_turn(from: f64, to: f64) -> f64 {
    ((to - from + 540.0) % 360.0) - 180.0
}

impl Flight {
    pub fn at(&self, now: Instant) -> (PovTarget, bool) {
        let t = now.saturating_duration_since(self.start).as_secs_f64() / self.seconds.max(1.0e-3);
        let s = ease(t);
        let (a, b) = (self.from, self.to);
        // Along the great circle; the camera climbs on long hops so the
        // Earth stays in view, as from a slow, high arc.
        let (ua, ub) = (unit(a.lat, a.lon), unit(b.lat, b.lon));
        let omega = arc((a.lat, a.lon), (b.lat, b.lon));
        let (lat, lon) = if omega < 1.0e-6 {
            lat_lon([ua[0] * (1.0 - s) + ub[0] * s, ua[1] * (1.0 - s) + ub[1] * s, ua[2] * (1.0 - s) + ub[2] * s])
        } else if std::f64::consts::PI - omega < 1.0e-6 {
            // Antipodes: every great circle joins them; take the one along
            // the starting heading (deterministic, no 0/0).
            destination(a.lat, a.lon, a.heading, s * omega)
        } else {
            let (wa, wb) = (((1.0 - s) * omega).sin() / omega.sin(), (s * omega).sin() / omega.sin());
            lat_lon([ua[0] * wa + ub[0] * wb, ua[1] * wa + ub[1] * wb, ua[2] * wa + ub[2] * wb])
        };
        let distance_km = omega * self.radius_km;
        let climb = (0.4 * distance_km - a.alt_km.max(b.alt_km)).clamp(0.0, 6000.0 / EARTH_EQUATORIAL_RADIUS_KM * self.radius_km);
        let alt_km = a.alt_km + (b.alt_km - a.alt_km) * s + climb * (std::f64::consts::PI * s).sin();
        let heading = (a.heading + shortest_turn(a.heading, b.heading) * s).rem_euclid(360.0);
        let pose = PovTarget {
            lat,
            lon,
            alt_km,
            heading,
            pitch: a.pitch + (b.pitch - a.pitch) * s,
            fov: a.fov + (b.fov - a.fov) * s,
        };
        (pose, t >= 1.0)
    }
}

impl GlobeTurn {
    pub fn at(&self, now: Instant) -> ((f32, f32, f32), bool) {
        let t = now.saturating_duration_since(self.start).as_secs_f64() / self.seconds.max(1.0e-3);
        let s = ease(t) as f32;
        let yaw = self.from.0 + shortest_turn(f64::from(self.from.0), f64::from(self.to.0)) as f32 * s;
        let pitch = self.from.1 + (self.to.1 - self.from.1) * s;
        let distance = self.from.2 * (self.to.2 / self.from.2.max(1.0e-3)).powf(s);
        ((yaw, pitch, distance), t >= 1.0)
    }
}

/// A free-camera view that frames (lat, lon) from `alt_km` at `pitch`
/// degrees below the horizontal, looking toward compass `heading`: the
/// camera stands back from the place against the heading. `r`: the radius
/// (km) of the world it is on.
pub(super) fn frame_place(lat: f64, lon: f64, alt_km: f64, pitch: f64, heading: f64, fov: f64, r: f64) -> PovTarget {
    let size = r / EARTH_EQUATORIAL_RADIUS_KM;
    let alt_km = alt_km.clamp(150.0 * size, 40_000.0 * size);
    let pitch = pitch.clamp(5.0, 89.0);
    // On a sphere: the central angle at which a ray from altitude h, pitched
    // down by p, meets the ground. In the triangle centre-camera-ground the
    // camera's angle is 90 - p and the sine rule gives the ground's; the
    // centre's angle is what is left. (A ray too shallow to meet the Earth
    // is held at the horizon.)
    let d = r + alt_km;
    let p = pitch.to_radians();
    let at_camera = std::f64::consts::FRAC_PI_2 - p;
    let central = ((d / r * at_camera.sin()).min(1.0).asin() - at_camera).max(0.0);
    let (cam_lat, cam_lon) = destination(lat, lon, (heading + 180.0).rem_euclid(360.0), central);
    PovTarget { lat: cam_lat, lon: cam_lon, alt_km, heading, pitch, fov: fov.clamp(8.0, 120.0) }
}

// ---------------------------------------------------------- bookmarks ----

/// The writable data dir (as data_dir.rs searches it, first match).
pub(super) fn user_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("EARTH_NATIVE_DATA_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    if let Some(dir) = crate::data_dir::local_app_data() {
        return dir;
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(dir).join("earth-native");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/earth-native")
}

/// Fallback data dir for read-only Unreal assets when `EARTH_NATIVE_DATA_DIR`
/// points to an isolated scratch or override directory.
fn default_unreal_fallback_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(dir) = crate::data_dir::local_app_data() {
        return Some(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("earth-native"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/share/earth-native"))
}

/// <data>/bookmarks.json (EARTH_NATIVE_BOOKMARKS overrides, e.g. for tests).
fn bookmarks_path() -> PathBuf {
    std::env::var_os("EARTH_NATIVE_BOOKMARKS").map(PathBuf::from)
        .unwrap_or_else(|| user_data_dir().join("bookmarks.json"))
}

/// The saved bookmarks; a missing file is an empty list, a damaged one an
/// error (so a save never overwrites what could not be read).
fn load_bookmarks() -> Result<Vec<Value>, String> {
    let path = bookmarks_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    serde_json::from_str::<Value>(&text).ok().and_then(|value| value.as_array().cloned())
        .ok_or_else(|| format!("{} is not a JSON list; fix or remove it", path.display()))
}

fn save_bookmarks(list: &[Value]) -> std::io::Result<()> {
    let path = bookmarks_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(list).unwrap_or_else(|_| "[]".into()))?;
    std::fs::rename(tmp, path)
}

// ------------------------------------------------------------ weather ----

/// CPU views of the cloud cover and cloud properties, for picks.
pub(super) struct WeatherSample {
    clouds_path: PathBuf,
    clouds: Option<(memmap2::Mmap, u32, u32)>,
    props: Option<(memmap2::Mmap, u32, u32)>,
}

fn map_bgra(path: &std::path::Path, width: u32, height: u32) -> Option<(memmap2::Mmap, u32, u32)> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: the pipeline writes each generation into a new directory and
    // never rewrites a published file; a read-only map of it stays valid.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    let needed = u64::from(width) * u64::from(height) * 4;
    (width > 0 && height > 0 && map.len() as u64 >= needed).then_some((map, width, height))
}

fn sidecar_size(path: &std::path::Path) -> Option<(u32, u32)> {
    let text = std::fs::read_to_string(format!("{}.json", path.display())).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let size = |key: &str| value[key].as_u64().filter(|v| (1..=65_536).contains(v)).map(|v| v as u32);
    Some((size("width")?, size("height")?))
}

impl WeatherSample {
    pub fn open(clouds_path: &std::path::Path) -> Self {
        let clouds = sidecar_size(clouds_path).and_then(|(w, h)| map_bgra(clouds_path, w, h));
        let stem = clouds_path.file_stem().and_then(|s| s.to_str()).unwrap_or("clouds");
        let props_path = clouds_path.with_file_name(format!("{stem}-props.bgra"));
        let props = sidecar_size(&props_path).and_then(|(w, h)| map_bgra(&props_path, w, h));
        Self { clouds_path: clouds_path.to_path_buf(), clouds, props }
    }

    fn texel(map: &(memmap2::Mmap, u32, u32), lat: f64, lon: f64) -> [f32; 4] {
        let (data, width, height) = (&map.0, map.1, map.2);
        let u = (0.5 + lon / 360.0).rem_euclid(1.0);
        let v = (0.5 - lat / 180.0).clamp(0.0, 1.0);
        let x = ((u * f64::from(width)) as u32).min(width - 1);
        let y = ((v * f64::from(height)) as u32).min(height - 1);
        let i = ((y * width + x) * 4) as usize;
        // BGRA bytes.
        [data[i + 2], data[i + 1], data[i], data[i + 3]].map(|b| f32::from(b) / 255.0)
    }

    /// (cover, top km, optical thickness 0-1, ice share) at a place.
    pub fn at(&self, lat: f64, lon: f64) -> Option<(f32, f32, f32, f32)> {
        let cover = Self::texel(self.clouds.as_ref()?, lat, lon)[0];
        let props = self.props.as_ref().map(|p| Self::texel(p, lat, lon)).unwrap_or([0.34, 1.0, 0.0, 1.0]);
        Some((cover, 16.0 * props[0], props[1], props[2]))
    }
}

/// Loads the gazetteer (EARTH_NATIVE_PLACES_DIR, else <data>/places) on its
/// own thread; the receiver gets it once, or nothing when it is missing.
pub(super) fn load_gazetteer_in_background() -> std::sync::mpsc::Receiver<crate::places::Gazetteer> {
    let (tx, rx) = std::sync::mpsc::channel();
    let dir = std::env::var_os("EARTH_NATIVE_PLACES_DIR").map(PathBuf::from)
        .unwrap_or_else(|| user_data_dir().join("places"));
    let load = move || {
        match crate::places::Gazetteer::load(&dir) {
            Ok(gazetteer) => { let _ = tx.send(gazetteer); }
            Err(error) => eprintln!("earth-native: no gazetteer in {} ({error}); place search is off", dir.display()),
        }
    };
    // (The web has one thread.)
    #[cfg(target_family = "wasm")]
    let spawned: std::io::Result<()> = {
        load();
        Ok(())
    };
    #[cfg(not(target_family = "wasm"))]
    let spawned = std::thread::Builder::new().name("gazetteer".into()).spawn(load);
    if let Err(error) = spawned {
        eprintln!("earth-native: gazetteer thread failed: {error}");
    }
    rx
}

// ------------------------------------------------- typical-day clouds ----

/// Clouds for a date away from now. Clouds are satellite photos: a past or
/// future day cannot be computed, and nothing per day is stored. Instead:
///
/// * where: NASA MODIS monthly cloud cover (12 maps, 3 MB, built once by
///   pipeline/cloud_climatology.py), the two nearest months blended;
/// * what it looks like: today's observed clouds, as their departure from
///   today's monthly mean, carried along by the mean winds (east in the
///   mid-latitudes, west in the trades) in two overlapping 4-day cycles,
///   each later cycle at another longitude. Real shapes (spirals, fronts,
///   decks), real-looking day-to-day change, and at "now" exactly today.
///
/// Measured against today's field (2026-11-07): mean cover 0.39-0.41 (0.40),
/// day-to-day change 0.29-0.32 (0.29). The work runs on its own thread.
pub(super) struct ClimateClouds {
    months: Option<Arc<Vec<u8>>>,
    width: usize,
    height: usize,
    worker: Option<ClimateWorker>,
    /// What was last asked of the worker: (10-minute bucket of the scene's
    /// distance from now, observed cover file).
    last_key: Option<(i64, PathBuf)>,
    last_check: Option<Instant>,
    last_upload: Option<Instant>,
    /// Synthetic clouds are what the renderer shows (or is about to).
    pub active: bool,
    /// The shown synthetic cover (R only) and properties, for `pick`.
    shown: Option<Arc<ClimateFrame>>,
    failures: u32,
}

/// One synthetic frame (`cover` BGRA as the observed file, `props` as its
/// properties file).
pub(super) struct ClimateFrame {
    key: (i64, PathBuf),
    cover: Vec<u8>,
    width: usize,
    height: usize,
    props: Option<(Vec<u8>, usize, usize)>,
}

struct ClimateJob {
    key: (i64, PathBuf),
    months: Arc<Vec<u8>>,
    grid: (usize, usize),
    now_unix: f64,
    scene_unix: f64,
}

struct ClimateWorker {
    jobs: std::sync::mpsc::Sender<ClimateJob>,
    done: std::sync::mpsc::Receiver<Option<ClimateFrame>>,
    busy: bool,
}

/// Observed clouds alone within this of now (the live view's own span).
const CLIMATE_START_SECONDS: f64 = 2700.0;
/// Length of one advection cycle; two overlap, offset by half of it.
const ANALOG_CYCLE_DAYS: f64 = 4.0;

impl ClimateClouds {
    pub fn load() -> Self {
        // EARTH_NATIVE_TYPICAL_CLOUDS=0: always the observed clouds (test
        // harnesses replaying a past scene with that scene's own weather).
        let off = std::env::var("EARTH_NATIVE_TYPICAL_CLOUDS").is_ok_and(|v| matches!(v.as_str(), "0" | "off" | "false"));
        let dir = user_data_dir().join("climate");
        let meta = std::fs::read_to_string(dir.join("clouds-monthly.json")).ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let (width, height) = meta.as_ref()
            .map(|m| (m["width"].as_u64().unwrap_or(720) as usize, m["height"].as_u64().unwrap_or(360) as usize))
            .unwrap_or((720, 360));
        let months = std::fs::read(dir.join("clouds-monthly.u8")).ok()
            .filter(|b| !off && width > 1 && height > 1 && b.len() == 12 * width * height)
            .map(Arc::new);
        Self { months, width, height, worker: None, last_key: None, last_check: None, last_upload: None, active: false, shown: None, failures: 0 }
    }

    pub fn available(&self) -> bool {
        self.months.is_some()
    }

    /// A frame is being made.
    pub fn busy(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.busy)
    }

    /// (cover, top km, thickness, ice) of the shown synthetic clouds.
    pub fn sample(&self, lat: f64, lon: f64) -> Option<(f32, f32, f32, f32)> {
        let frame = self.shown.as_ref().filter(|_| self.active)?;
        let at = |bytes: &[u8], w: usize, h: usize| -> [f32; 4] {
            let x = (((0.5 + lon / 360.0).rem_euclid(1.0) * w as f64) as usize).min(w - 1);
            let y = (((0.5 - lat / 180.0).clamp(0.0, 1.0) * h as f64) as usize).min(h - 1);
            let i = (y * w + x) * 4;
            [bytes[i + 2], bytes[i + 1], bytes[i], bytes[i + 3]].map(|b| f32::from(b) / 255.0)
        };
        let cover = at(&frame.cover, frame.width, frame.height)[0];
        let props = frame.props.as_ref().map(|(b, w, h)| at(b, *w, *h)).unwrap_or([5.5 / 16.0, 1.0, 0.0, 1.0]);
        Some((cover, 16.0 * props[0], props[1], props[2]))
    }

    fn worker(&mut self) -> &mut ClimateWorker {
        self.worker.get_or_insert_with(|| {
            let (jobs, job_rx) = std::sync::mpsc::channel::<ClimateJob>();
            let (done_tx, done) = std::sync::mpsc::channel();
            let _ = std::thread::Builder::new().name("typical-clouds".into()).spawn(move || {
                let mut source: Option<AnalogSource> = None;
                while let Ok(mut job) = job_rx.recv() {
                    // Only the newest request matters.
                    while let Ok(newer) = job_rx.try_recv() {
                        job = newer;
                    }
                    let frame = (|| {
                        if source.as_ref().map_or(true, |s| s.path != job.key.1) {
                            source = None;
                            source = AnalogSource::open(&job.key.1, &job.months, job.grid, job.now_unix);
                        }
                        let source = source.as_ref()?;
                        let (cover, props) = analog_clouds(source, &job.months, job.grid, job.now_unix, job.scene_unix);
                        Some(ClimateFrame { key: job.key.clone(), cover, width: source.width, height: source.height,
                            props: props.map(|p| (p, source.props_size.0, source.props_size.1)) })
                    })();
                    if done_tx.send(frame).is_err() {
                        break;
                    }
                }
            });
            ClimateWorker { jobs, done, busy: false }
        })
    }
}

/// Today's observed clouds as the analog's raw material.
struct AnalogSource {
    path: PathBuf,
    /// The observed cover file (BGRA; G, B, A are kept as they are).
    bgra: memmap2::Mmap,
    width: usize,
    height: usize,
    /// logit(observed) - logit(today's typical cover), x 2048.
    anomaly: Vec<i16>,
    props: Option<memmap2::Mmap>,
    props_size: (usize, usize),
}

const ANOMALY_SCALE: f32 = 2048.0;

fn cover_logit(v: f32) -> f32 {
    let v = v.clamp(0.01, 0.99);
    (v / (1.0 - v)).ln()
}

/// The month blend for a moment: (first month, second month, weight of the
/// second), months centred mid-month.
fn month_pair(unix: f64) -> (usize, usize, f32) {
    let phase = ((unix - 946_684_800.0) / 31_556_952.0).rem_euclid(1.0) * 12.0 - 0.5;
    let m0 = phase.floor().rem_euclid(12.0) as usize;
    (m0, (m0 + 1) % 12, (phase - phase.floor()) as f32)
}

/// logit of the typical cover for a moment on the climatology grid.
fn typical_logit(months: &[u8], (cw, ch): (usize, usize), unix: f64) -> Vec<f32> {
    let (m0, m1, f) = month_pair(unix);
    let n = cw * ch;
    (0..n).map(|i| cover_logit((f32::from(months[m0 * n + i]) * (1.0 - f) + f32::from(months[m1 * n + i]) * f) / 255.0)).collect()
}

/// Bilinear sample of a climatology-grid row pair for output pixel centres.
fn grid_rows(grid: &[f32], (cw, ch): (usize, usize), y: usize, height: usize) -> (&[f32], &[f32], f32) {
    let fy = ((y as f32 + 0.5) * ch as f32 / height as f32 - 0.5).clamp(0.0, (ch - 1) as f32);
    let y0 = fy.floor() as usize;
    let y1 = (y0 + 1).min(ch - 1);
    (&grid[y0 * cw..(y0 + 1) * cw], &grid[y1 * cw..(y1 + 1) * cw], fy - y0 as f32)
}

fn grid_x(r0: &[f32], r1: &[f32], ty: f32, x: usize, width: usize) -> f32 {
    let cw = r0.len();
    let fx = (x as f32 + 0.5) * cw as f32 / width as f32 - 0.5;
    let x0 = fx.floor();
    let tx = fx - x0;
    let i0 = (x0 as isize).rem_euclid(cw as isize) as usize;
    let i1 = (i0 + 1) % cw;
    let a = r0[i0] + (r0[i1] - r0[i0]) * tx;
    let b = r1[i0] + (r1[i1] - r1[i0]) * tx;
    a + (b - a) * ty
}

impl AnalogSource {
    fn open(path: &std::path::Path, months: &[u8], grid: (usize, usize), now_unix: f64) -> Option<Self> {
        let (w, h) = sidecar_size(path)?;
        let (bgra, w, h) = map_bgra(path, w, h)?;
        let (width, height) = (w as usize, h as usize);
        let today = typical_logit(months, grid, now_unix);
        let mut lut = [0.0f32; 256];
        for (i, v) in lut.iter_mut().enumerate() {
            *v = cover_logit(i as f32 / 255.0);
        }
        let mut anomaly = vec![0i16; width * height];
        for y in 0..height {
            let (r0, r1, ty) = grid_rows(&today, grid, y, height);
            for x in 0..width {
                let observed = lut[usize::from(bgra[(y * width + x) * 4 + 2])];
                anomaly[y * width + x] = ((observed - grid_x(r0, r1, ty, x, width)) * ANOMALY_SCALE).round()
                    .clamp(-32767.0, 32767.0) as i16;
            }
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("clouds");
        let props_path = path.with_file_name(format!("{stem}-props.bgra"));
        let props = sidecar_size(&props_path).and_then(|(pw, ph)| map_bgra(&props_path, pw, ph))
            .filter(|(_, pw, ph)| *pw > 0 && *ph > 0 && width % *pw as usize == 0 && height % *ph as usize == 0);
        let props_size = props.as_ref().map_or((0, 0), |(_, pw, ph)| (*pw as usize, *ph as usize));
        Some(Self { path: path.to_path_buf(), bgra, width, height, anomaly, props: props.map(|p| p.0), props_size })
    }
}

fn hash_unit(n: i64) -> f64 {
    let mut x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 29;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

/// Mean eastward drift of weather systems (degrees a day) at a latitude:
/// the westerlies near 45, the trades near the equator.
fn weather_drift(lat: f64) -> f64 {
    8.0 * (-((lat.abs() - 45.0) / 15.0).powi(2)).exp() - 4.0 * (-(lat / 12.0).powi(2)).exp()
}

/// The two advection layers at `days` from now: (weight, days of travel
/// from the layer's peak, extra longitude offset in degrees). The layer
/// peaking now has no offset, so at now the result is today's clouds.
fn analog_layers(days: f64) -> [(f64, f64, f64); 2] {
    [0.0, 0.5].map(|half| {
        let phase = days / ANALOG_CYCLE_DAYS + 0.5 + half;
        let cycle = phase.floor();
        let f = phase - cycle;
        let offset = if half == 0.0 && cycle == 0.0 { 0.0 } else { 360.0 * hash_unit(cycle as i64 * 2 + (half > 0.0) as i64) };
        ((std::f64::consts::PI * f).sin().powi(2), (f - 0.5) * ANALOG_CYCLE_DAYS, offset)
    })
}

/// The analog clouds for `scene_unix`: the cover file's BGRA with a new R,
/// and the matching properties when the source has them.
fn analog_clouds(source: &AnalogSource, months: &[u8], grid: (usize, usize), now_unix: f64, scene_unix: f64)
    -> (Vec<u8>, Option<Vec<u8>>) {
    let (width, height) = (source.width, source.height);
    let layers = analog_layers((scene_unix - now_unix) / 86_400.0);
    let norm = (layers[0].0.powi(2) + layers[1].0.powi(2)).sqrt().max(1e-6);
    let weights = [layers[0].0 / norm, layers[1].0 / norm].map(|w| w as f32 / ANOMALY_SCALE);
    let target = typical_logit(months, grid, scene_unix);
    // Deserts stay clear: a storm carried in from the ocean keeps only part
    // of its cloud where the date's typical cover is low (MODIS < ~0.3).
    // It grows over the first two days, so the switch from the observed
    // clouds (45 min from now) shows no jump.
    let days_away = ((scene_unix - now_unix).abs() / 86_400.0 / 2.0).min(1.0) as f32;
    let strength = days_away * days_away * (3.0 - 2.0 * days_away);
    let gain: Vec<f32> = target.iter().map(|&l| {
        let m = 1.0 / (1.0 + (-l).exp());
        let t = ((m - 0.08) / (0.35 - 0.08)).clamp(0.0, 1.0);
        1.0 - strength * 0.7 * (1.0 - t * t * (3.0 - 2.0 * t))
    }).collect();
    // sigmoid by table over logit -12..12.
    let sigmoid: Vec<u8> = (0..4096).map(|i| {
        let l = -12.0 + 24.0 * i as f32 / 4095.0;
        (255.0 / (1.0 + (-l).exp())).round() as u8
    }).collect();
    let shift_of = |lat: f64, layer: usize, w: usize| -> usize {
        let (_, travel, offset) = layers[layer];
        let degrees = weather_drift(lat) * travel + offset;
        (degrees / 360.0 * w as f64).round().rem_euclid(w as f64) as usize % w
    };
    let mut cover = source.bgra[..width * height * 4].to_vec();
    // Per column: the climatology cells and weight (the same on every row).
    let cw = grid.0;
    let columns: Vec<(usize, usize, f32)> = (0..width).map(|x| {
        let fx = (x as f32 + 0.5) * cw as f32 / width as f32 - 0.5;
        let x0 = fx.floor();
        let i0 = (x0 as isize).rem_euclid(cw as isize) as usize;
        (i0, (i0 + 1) % cw, fx - x0)
    }).collect();
    let (mut a0, mut a1, mut clim, mut damp) = (vec![0i16; width], vec![0i16; width], vec![0f32; cw], vec![0f32; cw]);
    for y in 0..height {
        let lat = 90.0 - (y as f64 + 0.5) * 180.0 / height as f64;
        let row = &source.anomaly[y * width..(y + 1) * width];
        // The row moved east by each layer's shift (a rotation).
        for (out, shift) in [(&mut a0, shift_of(lat, 0, width)), (&mut a1, shift_of(lat, 1, width))] {
            out[shift..].copy_from_slice(&row[..width - shift]);
            out[..shift].copy_from_slice(&row[width - shift..]);
        }
        let (r0, r1, ty) = grid_rows(&target, grid, y, height);
        for (c, v) in clim.iter_mut().enumerate() {
            *v = r0[c] + (r1[c] - r0[c]) * ty;
        }
        let (g0, g1, _) = grid_rows(&gain, grid, y, height);
        for (c, v) in damp.iter_mut().enumerate() {
            *v = g0[c] + (g1[c] - g0[c]) * ty;
        }
        let out = &mut cover[y * width * 4..(y + 1) * width * 4];
        for x in 0..width {
            let (i0, i1, tx) = columns[x];
            let a = weights[0] * f32::from(a0[x]) + weights[1] * f32::from(a1[x]);
            let a = if a > 0.0 { a * (damp[i0] + (damp[i1] - damp[i0]) * tx) } else { a };
            let l = clim[i0] + (clim[i1] - clim[i0]) * tx + a;
            let i = ((l + 12.0) * (4095.0 / 24.0) + 0.5).clamp(0.0, 4095.0) as usize;
            out[x * 4 + 2] = sigmoid[i];
        }
    }
    // Properties: each layer's, weighted by its share of the cloud there.
    let props = source.props.as_ref().map(|props| {
        let (pw, ph) = source.props_size;
        let (sx, sy) = (width / pw, height / ph);
        let mut out = vec![0u8; pw * ph * 4];
        for y in 0..ph {
            let lat = 90.0 - (y as f64 + 0.5) * 180.0 / ph as f64;
            let shifts = [shift_of(lat, 0, pw), shift_of(lat, 1, pw)];
            for x in 0..pw {
                let mut sum = [0.0f32; 4];
                let mut total = 0.0f32;
                for layer in 0..2 {
                    let px = (x + pw - shifts[layer]) % pw;
                    let observed = f32::from(source.bgra[((y * sy) * width + px * sx) * 4 + 2]) / 255.0;
                    let w = layers[layer].0 as f32 * (0.02 + observed);
                    let i = (y * pw + px) * 4;
                    for c in 0..4 {
                        sum[c] += w * f32::from(props[i + c]);
                    }
                    total += w;
                }
                for c in 0..4 {
                    out[(y * pw + x) * 4 + c] = (sum[c] / total.max(1e-6)).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    });
    (cover, props)
}

// ---------------------------------------------------------- subscribers ----

/// One panel (or script) listening on the socket.
pub(super) struct Subscriber {
    stream: ipc::Stream,
    inbox: Vec<u8>,
    /// Lines not yet taken by a slow reader (written as it drains).
    outbox: Vec<u8>,
    interval: Duration,
    next_push: Instant,
}

/// The subscriber's buffered output, written as far as the socket takes;
/// false when the connection is dead or the reader fell 1 MB behind.
fn flush_subscriber(sub: &mut Subscriber) -> bool {
    while !sub.outbox.is_empty() {
        match sub.stream.write(&sub.outbox) {
            Ok(0) => return false,
            Ok(n) => { sub.outbox.drain(..n); }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    sub.outbox.len() <= 1 << 20
}

/// What the state stream caches between pushes (each is slow to compute).
#[derive(Default)]
pub(super) struct ControlCache {
    /// (computed for scene second, next eclipse).
    next_event: Option<(i64, Option<Value>)>,
    /// (computed for scene second, next ISS sunrise, next sunset).
    iss_sun: Option<(i64, Option<f64>, Option<f64>)>,
}

// ------------------------------------------------------------- the app ----

fn wall_unix_now() -> f64 {
    SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn num(request: &Value, key: &str) -> Option<f64> {
    request.get(key).and_then(Value::as_f64).filter(|v| v.is_finite())
}

fn fail(message: impl Into<String>) -> Value {
    json!({"ok": false, "error": message.into()})
}

impl NativeApp {
    // ----- time

    pub(super) fn scene_unix(&self) -> f64 {
        self.time.scene_seconds(Instant::now(), wall_unix_now())
    }

    fn apply_time_change(&mut self, jumped: bool) {
        let seconds = self.scene_unix().floor() as i64;
        if jumped {
            self.renderer.snap_exposure();
        }
        self.active_unix_seconds = seconds;
        self.update_celestial_state(seconds);
        self.control_cache = ControlCache::default();
        self.dirty = true;
        self.mark_interactive();
    }

    fn json_time(&mut self, request: &Value) -> Value {
        for key in ["rate", "at", "step"] {
            if request.get(key).is_some() && num(request, key).is_none() {
                return fail(format!("{key} must be a finite number"));
            }
        }
        let now = Instant::now();
        let wall = wall_unix_now();
        let before = self.scene_unix();
        match request.get("mode").and_then(Value::as_str) {
            Some("live") => self.time = TimeControl::live(),
            Some("pause") => self.time.set_rate(0.0, now, wall),
            Some("play") => {
                let rate = if self.time.rate == 0.0 { 1.0 } else { self.time.rate };
                self.time.set_rate(rate, now, wall);
            }
            Some(other) => return fail(format!("unknown time mode {other:?}")),
            None => {}
        }
        if let Some(rate) = num(request, "rate") {
            self.time.set_rate(rate, now, wall);
        }
        if let Some(at) = num(request, "at") {
            self.time.jump_to(at, now);
        }
        if let Some(step) = num(request, "step") {
            self.time.step(step, now, wall);
        }
        let jumped = (self.scene_unix() - before).abs() > 600.0;
        self.apply_time_change(jumped);
        json!({"ok": true, "time": self.time_json()})
    }

    fn time_json(&self) -> Value {
        json!({"mode": self.time.mode_name(), "rate": if self.time.is_live() { 1.0 } else { self.time.rate }})
    }

    /// Away from now, shows the typical day's clouds (made on the worker
    /// thread); near now, the observed clouds again.
    pub(super) fn sync_climate_clouds(&mut self, now: Instant) {
        if self.renderer.cloud_look() == crate::cloud_look::CloudLook::Unreal {
            return;
        }
        if self.climate.last_check.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(250)) {
            return;
        }
        self.climate.last_check = Some(now);
        if !self.climate.available() {
            return;
        }
        // A finished frame: show it if it is still wanted.
        let finished = self.climate.worker.as_mut().and_then(|w| match w.done.try_recv() {
            Ok(frame) => { w.busy = false; Some(frame) }
            Err(_) => None,
        });
        let scene = self.scene_unix();
        let wall = wall_unix_now();
        let clouds = self.renderer.weather_state().and_then(|w| w.clouds_texture.clone());
        let wanted = (scene - wall).abs() > CLIMATE_START_SECONDS && clouds.is_some();
        if let Some(frame) = finished.flatten() {
            if wanted && clouds.as_ref() == Some(&frame.key.1) {
                let frame = Arc::new(frame);
                self.renderer.set_synthetic_clouds(frame.cover.clone(), frame.props.as_ref().map(|p| p.0.clone()));
                self.climate.shown = Some(frame);
                self.climate.active = true;
                self.climate.last_upload = Some(now);
                self.dirty = true;
            }
        }
        if !wanted {
            if self.climate.active {
                self.climate.active = false;
                self.climate.shown = None;
                self.renderer.clear_synthetic_cloud_cover();
                self.dirty = true;
            }
            self.climate.last_key = None;
            return;
        }
        // New observed weather (or a failed upload) replaced ours: redo it,
        // but not forever if the upload keeps failing.
        if self.climate.active && !self.renderer.synthetic_clouds_shown() {
            self.climate.failures += 1;
            if self.climate.failures > 3 {
                eprintln!("earth-native: typical-day clouds keep failing to upload; showing the observed clouds");
                self.climate.active = false;
                self.climate.shown = None;
                self.climate.months = None;
                return;
            }
            self.climate.last_key = None;
        } else if self.climate.active {
            self.climate.failures = 0;
        }
        let Some(clouds) = clouds else { return };
        let key = (((scene - wall) / 600.0).floor() as i64, clouds);
        // At most ~3 uploads a second, one job at a time.
        let busy = self.climate.worker.as_ref().is_some_and(|w| w.busy);
        let recent = self.climate.last_upload.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(330));
        if busy || recent || self.climate.last_key.as_ref() == Some(&key) {
            return;
        }
        let job = ClimateJob { key: key.clone(), months: Arc::clone(self.climate.months.as_ref().expect("checked above")),
            grid: (self.climate.width, self.climate.height), now_unix: wall, scene_unix: scene };
        let worker = self.climate.worker();
        if worker.jobs.send(job).is_ok() {
            worker.busy = true;
            self.climate.last_key = Some(key);
        }
    }

    // ----- camera

    /// The free camera as it is now, from a window; None from a globe.
    fn current_pov(&mut self) -> Option<PovTarget> {
        if !self.pov_active() || !self.stop_here() {
            return None;
        }
        let ViewMode::FixedPov { latitude, longitude, altitude_km } = self.view_mode else { return None };
        let pitch = f64::from(self.pov_look.pitch_degrees.unwrap_or(self.pov_auto_pitch));
        Some(PovTarget { lat: f64::from(latitude), lon: f64::from(longitude), alt_km: f64::from(altitude_km),
                         heading: f64::from(self.pov_look.heading_degrees), pitch, fov: f64::from(self.pov_look.fov_degrees) })
    }

    fn set_pov(&mut self, pose: PovTarget) {
        let (low, high) = super::pov_altitudes(self.world);
        self.fixed_camera = false;
        self.view_mode = ViewMode::FixedPov {
            latitude: pose.lat.clamp(-89.9, 89.9) as f32,
            longitude: (((pose.lon + 540.0) % 360.0) - 180.0) as f32,
            altitude_km: (pose.alt_km as f32).clamp(low, high),
        };
        self.pov_look = PovLook {
            heading_degrees: pose.heading.rem_euclid(360.0) as f32,
            pitch_degrees: Some(pose.pitch.clamp(-89.0, 89.0) as f32),
            fov_degrees: pose.fov.clamp(f64::from(POV_MIN_FOV_DEGREES), f64::from(POV_MAX_FOV_DEGREES)) as f32,
        };
        self.dirty = true;
    }

    /// Goes to a view over a place of `world`: over the ground from a window
    /// at the same world, else in a move from wherever the camera is.
    pub(super) fn fly_to(&mut self, world: Body, to: PovTarget, seconds: f64) {
        self.globe_turn = None;
        let here = self.world == world && self.glide.is_none();
        let from = if here && seconds > 0.0 { self.current_pov() } else { None };
        if let Some(from) = from {
            let hop = arc((from.lat, from.lon), (to.lat, to.lon)) * EARTH_EQUATORIAL_RADIUS_KM;
            // Short hops quick, a flight across the planet a little longer.
            let seconds = seconds * (0.6 + 0.4 * (hop / 5000.0).min(2.0));
            let radius_km = world.equatorial_radius_km();
            self.flight = Some(Flight { from, to, start: Instant::now(), seconds, radius_km });
            self.low_orbit = None;
            self.set_pov(from);
            self.renderer.snap_exposure();
            self.mark_interactive();
            return;
        }
        let left = if seconds > 0.0 { self.leave() } else { None };
        self.leave_artemis_time();
        self.world = world;
        self.low_orbit = None;
        self.view_before_globe = None;
        self.set_pov(to);
        self.come_from(left);
    }

    /// Advances a flight or a globe turn; called every tick.
    pub(super) fn advance_camera_moves(&mut self, now: Instant) {
        if let Some(flight) = self.flight {
            let (pose, done) = flight.at(now);
            self.set_pov(pose);
            self.mark_interactive();
            if done {
                self.flight = None;
            }
        }
        if let Some(turn) = self.globe_turn {
            let ((yaw, pitch, distance), done) = turn.at(now);
            self.camera.set_orbit_angles(yaw, pitch);
            self.camera.set_distance_scale_immediate(distance);
            self.dirty = true;
            self.mark_interactive();
            if done {
                self.globe_turn = None;
            }
        }
    }

    /// Turns the globe of `world` so (lat, lon) faces the camera, keeping (or
    /// setting) its distance in the world's radii; from any other view, goes
    /// there.
    fn look_at(&mut self, world: Body, lat: f64, lon: f64, distance: Option<f64>) {
        let clamp = |distance: f64| distance.clamp(f64::from(crate::camera::MIN_DISTANCE_SCALE), f64::from(crate::camera::MAX_DISTANCE_SCALE));
        let globe = matches!(self.view_mode, ViewMode::Globe | ViewMode::Moon);
        if world == Body::Earth && self.world == world && globe && self.glide.is_none() {
            self.turn_earth(lat, lon, distance);
            return;
        }
        let radii = clamp(distance.unwrap_or_else(|| match world {
            _ if !globe || self.world != world => super::travel::arrival_radii(world),
            Body::Moon => f64::from(self.moon_camera.distance_scale()),
            _ => f64::from(self.camera.distance_scale()),
        }));
        let left = self.leave();
        self.leave_artemis_time();
        let direction = super::ground::Ground::of(&self.celestial_state, world).direction_j2000(lat, lon);
        self.set_globe(world, direction, radii);
        self.come_from(left);
    }

    /// The same on the Earth's globe, its north kept up.
    fn turn_earth(&mut self, lat: f64, lon: f64, distance: Option<f64>) {
        self.flight = None;
        let from_distance = self.camera.distance() / SCENE_EARTH_RADIUS;
        let from = if self.fixed_camera {
            (self.camera.yaw_degrees(), self.camera.pitch_degrees(), from_distance)
        } else {
            // Entering the fixed globe: start from the current globe pose.
            let p = self.camera.pose().position;
            let r = p.length().max(1.0e-6);
            let clat = (p.z / r).clamp(-1.0, 1.0).asin().to_degrees();
            let clon = (-p.y).atan2(p.x).to_degrees();
            (180.0 - clon, -clat, from_distance)
        };
        self.fixed_camera = true;
        self.camera.set_base_orbit_direction(Vec3::X);
        let to_distance = distance.map_or(from.2, |d| d as f32)
            .clamp(crate::camera::MIN_DISTANCE_SCALE, crate::camera::MAX_DISTANCE_SCALE);
        let to = ((180.0 - lon as f32).rem_euclid(360.0), (-lat as f32).clamp(-89.0, 89.0), to_distance);
        self.camera.set_orbit_angles(from.0, from.1);
        self.globe_turn = Some(GlobeTurn { from, to, start: Instant::now(), seconds: 1.6 });
        self.mark_interactive();
    }

    /// The world a request is about: the one it names, else the one on view.
    fn requested_world(&self, request: &Value) -> Result<Body, Value> {
        match request.get("body") {
            None | Some(Value::Null) => Ok(self.world),
            Some(Value::String(name)) => Body::parse(name).ok_or_else(|| fail(format!("no body is called {name:?}"))),
            Some(_) => Err(fail("body must be a name")),
        }
    }

    fn json_goto(&mut self, request: &Value) -> Value {
        let world = match self.requested_world(request) {
            Ok(world) => world,
            Err(error) => return error,
        };
        let fly = num(request, "fly_s").unwrap_or(2.4);
        if let Some(name) = request.get("place").and_then(Value::as_str) {
            let Some(found) = self.find_places(name, 1, world).into_iter().next() else { return fail(format!("no place matches {name:?}")) };
            return self.goto_place(&found, fly, request);
        }
        let (Some(lat), Some(lon)) = (num(request, "lat"), num(request, "lon")) else { return fail("goto needs lat and lon, or place") };
        if !(-90.0..=90.0).contains(&lat) {
            return fail("lat must be in [-90, 90]");
        }
        let globe = matches!(self.view_mode, ViewMode::Globe | ViewMode::Moon);
        if (globe || world == Body::Sun) && request.get("alt_km").is_none() && request.get("pitch").is_none() {
            self.look_at(world, lat, lon, num(request, "distance_re"));
            return json!({"ok": true, "view": "globe", "body": world.name(), "to": {"lat": lat, "lon": lon}});
        }
        // Heights are as on the Earth, for the world's size.
        let earthly = super::ground::Ground::earthly(world);
        let alt = num(request, "alt_km").unwrap_or(420.0 / earthly);
        let pitch = num(request, "pitch").unwrap_or(if alt * earthly > 2500.0 { 85.0 } else { 50.0 });
        let heading = num(request, "heading").unwrap_or(0.0);
        let fov = num(request, "fov").unwrap_or(f64::from(self.pov_look.fov_degrees));
        let to = if request.get("camera_at").and_then(Value::as_bool).unwrap_or(false) {
            PovTarget { lat, lon, alt_km: alt, heading, pitch, fov }
        } else {
            frame_place(lat, lon, alt, pitch, heading, fov, world.equatorial_radius_km())
        };
        self.fly_to(world, to, fly);
        json!({"ok": true, "view": "pov", "body": world.name(), "to": pov_json(&to)})
    }

    fn goto_place(&mut self, place: &FoundPlace, fly: f64, request: &Value) -> Value {
        let earthly = super::ground::Ground::earthly(place.body);
        let framed = f64::from(place.view_alt_km) * earthly;
        if matches!(self.view_mode, ViewMode::Globe | ViewMode::Moon) && request.get("alt_km").is_none() {
            // On the globe a far place is a turn, a near one a zoom as well.
            let distance = (1.0 + framed.max(400.0) * 2.5 / EARTH_EQUATORIAL_RADIUS_KM).clamp(1.25, 6.0);
            self.look_at(place.body, place.lat, place.lon, Some(distance));
            return json!({"ok": true, "view": "globe", "body": place.body.name(), "place": place.name, "to": {"lat": place.lat, "lon": place.lon}});
        }
        let alt = num(request, "alt_km").unwrap_or(framed.clamp(250.0, 20_000.0) / earthly);
        let high = alt * earthly > 2500.0;
        let pitch = num(request, "pitch").unwrap_or(if high { 80.0 } else { 45.0 });
        let fov = num(request, "fov").unwrap_or(if high { 60.0 } else { 40.0 });
        let to = frame_place(place.lat, place.lon, alt, pitch, num(request, "heading").unwrap_or(0.0), fov, place.body.equatorial_radius_km());
        self.fly_to(place.body, to, fly);
        json!({"ok": true, "view": "pov", "body": place.body.name(), "place": place.name, "to": pov_json(&to)})
    }

    /// The places called something like `query`: those of the world one is
    /// at first (when they match as well), then the Earth's and the others'.
    fn find_places(&self, query: &str, limit: usize, here: Body) -> Vec<FoundPlace> {
        let mut found: Vec<FoundPlace> = Vec::new();
        if let Some(gazetteer) = self.gazetteer.as_ref() {
            found.extend(gazetteer.search(query, limit).into_iter().map(|(score, place)| FoundPlace {
                body: Body::Earth, name: place.name.clone(), kind: place.kind.clone(), lat: place.lat, lon: place.lon, view_alt_km: place.view_alt_km,
                pop: place.pop, cc: place.cc.clone(), country: place.country.clone(), admin1: place.admin1.clone(), score, sun_elev: None,
            }));
        }
        found.extend(crate::landmarks::search(query, limit, here).into_iter().map(|(score, place)| self.found(place, score)));
        for place in found.iter_mut().filter(|place| place.body == here) {
            place.score += 1.5;
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score));
        found.truncate(limit);
        found
    }

    fn found(&self, place: &crate::landmarks::Landmark, score: f32) -> FoundPlace {
        // A cloud belt is where one stands, else where the Sun is.
        let lon = if place.around { self.longitude_to_visit(place.body) } else { place.lon };
        FoundPlace {
            body: place.body, name: place.name.to_owned(), kind: place.kind.to_owned(), lat: place.lat, lon, view_alt_km: place.view_alt_km(),
            pop: 0, cc: String::new(), country: String::new(), admin1: String::new(), score,
            sun_elev: Some(self.sun_height(place.body, place.lat, lon)),
        }
    }

    /// Below the camera if it is day there, else where it is noon.
    fn longitude_to_visit(&self, world: Body) -> f64 {
        let noon = self.sun_over(world).1;
        self.presented_view.filter(|_| world == self.world)
            .map(|view| super::ground::Ground::of(&self.celestial_state, world).below(view.pose.position).1)
            .filter(|here| ((here - noon + 540.0).rem_euclid(360.0) - 180.0).abs() < 70.0).unwrap_or(noon)
    }

    /// Where the Sun stands overhead on a world (degrees).
    fn sun_over(&self, world: Body) -> (f64, f64) {
        super::ground::Ground::of(&self.celestial_state, world).place_of(super::travel::sun_direction_j2000(&self.celestial_state, world))
    }

    /// How fast that place wanders east (degrees an hour): the length and
    /// sense of the world's day.
    fn sun_drift(&self, world: Body, sun_lon: f64) -> Option<f64> {
        const SECONDS: i64 = 300;
        let later = crate::astronomy::celestial_state(self.celestial_state.unix_seconds + SECONDS).ok()?;
        let (_, then) = super::ground::Ground::of(&later, world).place_of(super::travel::sun_direction_j2000(&later, world));
        Some(((then - sun_lon + 540.0).rem_euclid(360.0) - 180.0) * 3600.0 / SECONDS as f64)
    }

    /// The Sun's height over a place, in degrees.
    fn sun_height(&self, world: Body, lat: f64, lon: f64) -> f64 {
        let (sun_lat, sun_lon) = self.sun_over(world);
        let (a, b, turn) = (lat.to_radians(), sun_lat.to_radians(), (lon - sun_lon).to_radians());
        (a.sin() * b.sin() + a.cos() * b.cos() * turn.cos()).clamp(-1.0, 1.0).asin().to_degrees()
    }

    // ----- picking

    /// The place (latitude, longitude) of the world on view under a global
    /// (canvas, logical px) point of the frame on screen, if it hits it.
    pub(super) fn pick_global(&self, global: Vec2) -> Option<(f64, f64)> {
        let view = self.presented_view?;
        let cached = self.cached_projection.as_ref()?;
        let size = cached.bounds.size;
        let ndc = Vec2::new(2.0 * (global.x - cached.focus.x) / size.x, 2.0 * (cached.focus.y - global.y) / size.y);
        let ray = (view.pose.forward + view.pose.right * (ndc.x * view.tan_half_fov_x) + view.pose.up * (ndc.y * view.tan_half_fov_y)).normalized();
        if self.world != Body::Earth {
            return super::ground::Ground::of(&self.celestial_state, self.world).hit(view.pose.position, ray);
        }
        let origin = view.pose.position;
        let b = origin.dot(ray);
        let c = origin.length_squared() - SCENE_EARTH_RADIUS * SCENE_EARTH_RADIUS;
        let disc = b * b - c;
        if c <= 0.0 || disc < 0.0 || b >= 0.0 {
            return None;
        }
        let hit = (origin + ray * (-b - disc.sqrt())).normalized();
        Some((f64::from(hit.z.clamp(-1.0, 1.0).asin().to_degrees()), f64::from((-hit.y).atan2(hit.x).to_degrees())))
    }

    /// The controlled (else focus) output's logical rect.
    fn panel_output_rect(&self) -> Option<CameraRect> {
        let wanted = self.controlled_output.or_else(|| {
            self.outputs.iter().find(|(_, o)| o.name.as_deref() == Some(self.focus_output_name.as_str())).map(|(id, _)| *id)
        });
        wanted.and_then(|id| self.outputs.get(&id)).and_then(OutputState::logical_rect)
            .or_else(|| self.outputs.values().filter_map(OutputState::logical_rect).next())
    }

    fn view_km(&self) -> f32 {
        self.presented_view.map_or(1000.0, |v| ((v.pose.position.length() / SCENE_EARTH_RADIUS - 1.0) * self.world.equatorial_radius_km() as f32)
            .max(self.world.equatorial_radius_km() as f32 / EARTH_EQUATORIAL_RADIUS_KM as f32))
    }

    fn here_json(&mut self, lat: f64, lon: f64) -> Value {
        // Everything below (places, zones, weather) is about the Earth.
        let body = self.world;
        if body != Body::Earth {
            let info = body.info();
            let mut here = json!({"body": body.name(), "display": info.display, "place": info.display, "kind": format!("{:?}", body.kind()).to_lowercase(),
                "description": body.description(), "lat": lat, "lon": lon});
            // What is in the middle of the view, by name.
            let view_km = f64::from(self.view_km());
            if let Some((place, away_km)) = crate::landmarks::near(body, lat, lon, view_km.min(0.35 * body.equatorial_radius_km())) {
                here["feature"] = json!({"name": place.name, "kind": place.kind, "away_km": away_km, "inside": away_km <= 0.5 * place.size_km});
            }
            here["shadow_of"] = json!(super::travel::shaded_by(&self.celestial_state, body).map(Body::display_name));
            // Where it is: its distance from the Sun and the Earth, the
            // sunlight there, and where the Sun stands overhead (its season).
            if let Some(state) = crate::solar_system::state(&self.celestial_state, body) {
                let au = crate::astronomy::ASTRONOMICAL_UNIT_KM;
                let sun_km = f64::from(state.sun_distance_earth_radii) * EARTH_EQUATORIAL_RADIUS_KM;
                let earth_km = state.position_km.iter().map(|c| c * c).sum::<f64>().sqrt();
                if let Some(object) = here.as_object_mut() {
                    object.insert("sun_au".into(), json!(sun_km / au));
                    object.insert("earth_au".into(), json!(earth_km / au));
                    object.insert("sunlight".into(), json!((au / sun_km).powi(2)));
                    object.insert("light_hours".into(), json!(sun_km / 299_792.458 / 3600.0));
                    object.insert("sun_elev".into(), json!(self.sun_height(body, lat, lon)));
                    let (sun_lat, sun_lon) = self.sun_over(body);
                    object.insert("sun_lat".into(), json!(sun_lat));
                    object.insert("sun_lon".into(), json!(sun_lon));
                    object.insert("sun_drift_deg_h".into(), json!(self.sun_drift(body, sun_lon)));
                    object.insert("radius_km".into(), json!(body.equatorial_radius_km()));
                }
            }
            return here;
        }
        let scene = self.scene_unix();
        let view_km = self.view_km();
        let describe = self.gazetteer.as_ref().map(|g| g.describe(lat, lon, view_km));
        // Sun height at the place, from the Earth-fixed Sun.
        let (sun, _) = self.effective_celestial();
        let n = unit(lat, lon);
        let sun_elev = (f64::from(sun[0]) * n[0] + f64::from(sun[1]) * n[1] + f64::from(sun[2]) * n[2]).clamp(-1.0, 1.0).asin().to_degrees();
        // Local time on the scene's date: the zone of the place named here,
        // else on land the nearest town's (within 800 km), else the
        // longitude's nautical zone.
        let zone = describe.as_ref().and_then(|d| {
            if !d.tz.is_empty() {
                Some(d.tz.clone())
            } else if d.kind == "land" {
                self.gazetteer.as_ref().and_then(|g| g.nearest(lat, lon, 800.0)).map(|(p, _)| p.tz.clone())
            } else {
                None
            }
        });
        let offset_h = zone.as_deref().and_then(|tz| crate::places::utc_offset_hours(tz, scene))
            .unwrap_or((lon / 15.0).round() as f32);
        let local = scene + f64::from(offset_h) * 3600.0;
        let day_s = local.rem_euclid(86_400.0);
        let local_time = format!("{:02}:{:02}", (day_s / 3600.0) as u32, ((day_s % 3600.0) / 60.0) as u32);
        let cloud = self.climate.sample(lat, lon).or_else(|| self.weather_sample().and_then(|w| w.at(lat, lon)))
            .map(|(cover, top, thick, ice)| json!({"cover": cover, "top_km": top, "thickness": thick, "ice": ice}));
        let (place, place_km, region, kind, cc) = match &describe {
            Some(d) => (d.place.clone(), d.place_km, d.region.clone(), d.kind, d.cc.clone()),
            None => (None, 0.0, None, "land", String::new()),
        };
        let (near, near_km) = describe.as_ref().and_then(|d| d.near.clone()).map_or((None, 0.0), |(n, km)| (Some(n), km));
        json!({"near": near, "near_km": near_km, "lat": lat, "lon": lon, "place": place, "place_km": place_km, "region": region, "kind": kind, "country": cc,
               "local_time": local_time, "utc_offset_h": offset_h, "sun_elev": sun_elev, "cloud": cloud})
    }

    fn weather_sample(&mut self) -> Option<&WeatherSample> {
        let path = self.renderer.weather_state()?.clouds_texture.clone()?;
        if self.weather_sample.as_ref().map_or(true, |w| w.clouds_path != path) {
            self.weather_sample = Some(WeatherSample::open(&path));
        }
        self.weather_sample.as_ref()
    }

    /// The best-known places of a world, for a list to choose from.
    fn known_places(&self, world: Body, limit: usize) -> Vec<Value> {
        crate::landmarks::best(world, limit).into_iter().map(|place| self.found(place, 0.0).json()).collect()
    }

    fn json_pick(&mut self, request: &Value) -> Value {
        let Some(rect) = self.panel_output_rect() else { return fail("no output") };
        let global = match (num(request, "x"), num(request, "y")) {
            (Some(x), Some(y)) => Vec2::new(rect.origin.x + x as f32, rect.origin.y + y as f32),
            _ => self.cached_projection.as_ref().map_or(rect.center(), |c| c.focus),
        };
        match self.pick_global(global) {
            Some((lat, lon)) => json!({"ok": true, "here": self.here_json(lat, lon)}),
            None => json!({"ok": true, "here": Value::Null}),
        }
    }

    // ----- state

    fn camera_json(&self) -> Value {
        let Some(view) = self.presented_view else { return Value::Null };
        let p = view.pose.position;
        let r = p.length().max(1.0e-6);
        let up = p * (1.0 / r);
        let lat = (up.z.clamp(-1.0, 1.0)).asin().to_degrees();
        let lon = (-up.y).atan2(up.x).to_degrees();
        let z = Vec3::Z;
        let north = (z - up * z.dot(up)).normalized();
        let east = up.cross(north).normalized();
        let f = view.pose.forward;
        let heading = f.dot(east).atan2(f.dot(north)).to_degrees().rem_euclid(360.0);
        let pitch = -(f.dot(up)).clamp(-1.0, 1.0).asin().to_degrees();
        let focus_w = self.cached_projection.as_ref().map_or(1.0, |c| c.focus_size.x / c.bounds.size.x);
        let fov = 2.0 * (view.tan_half_fov_x * focus_w).atan().to_degrees();
        let alt_km = if self.world == Body::Earth {
            f64::from((r / SCENE_EARTH_RADIUS - 1.0) * EARTH_EQUATORIAL_RADIUS_KM as f32)
        } else {
            super::ground::Ground::of(&self.celestial_state, self.world).below(p).2
        };
        json!({"lat": lat, "lon": lon, "alt_km": alt_km,
               "heading": heading, "pitch": pitch, "fov": fov, "distance_re": r / SCENE_EARTH_RADIUS})
    }

    fn iss_json(&mut self) -> Value {
        let scene = self.scene_unix();
        let (s, us) = (scene.floor() as i64, ((scene - scene.floor()) * 1.0e6) as i32);
        let Some(state) = self.iss.onboard_state(s, us) else { return Value::Null };
        let up = state.position.normalized();
        let lat = up.z.clamp(-1.0, 1.0).asin().to_degrees();
        let lon = (-up.y).atan2(up.x).to_degrees();
        let (sun, _) = self.effective_celestial();
        let sun_scene = Vec3::new(sun[0], -sun[1], sun[2]);
        let sunlit = iss_sunlit(state.position, sun_scene);
        // The orbit's sunrise/sunset follow the ephemeris; under a fixed
        // debug Sun they would disagree with `sunlit`, so they are left out.
        let (next_sunrise, next_sunset) = if self.celestial_sun.is_some() { (None, None) } else { self.iss_sun_events(s) };
        json!({"lat": lat, "lon": lon, "alt_km": state.altitude_km, "speed_km_s": state.ground_speed_km_s, "sunlit": sunlit,
               "next_sunrise": next_sunrise, "next_sunset": next_sunset})
    }

    /// Next orbital sunrise and sunset of the ISS (sampled every 10 s over
    /// one orbit and a half). Kept until the earlier of the two has passed
    /// (or time went backwards), so a fast time scrub does not redo it on
    /// every push.
    fn iss_sun_events(&mut self, scene_second: i64) -> (Option<f64>, Option<f64>) {
        if let Some((at, rise, set)) = self.control_cache.iss_sun {
            let first = rise.unwrap_or(f64::MAX).min(set.unwrap_or(f64::MAX));
            if scene_second >= at && (scene_second as f64) < first {
                return (rise, set);
            }
        }
        let mut rise = None;
        let mut set = None;
        let mut previous: Option<bool> = None;
        // The Sun as the Earth turns under it (its declination barely moves
        // in two hours): one ephemeris call, not 840.
        let Ok(state) = crate::astronomy::celestial_state(scene_second) else { return (None, None) };
        let sun0 = state.sun_direction;
        for step in 0..=840 {
            let t = scene_second + step * 10;
            let Some(iss) = self.iss.onboard_state(t, 0) else { break };
            let turn = -7.292_115e-5_f32 * (step * 10) as f32;
            let (sin, cos) = turn.sin_cos();
            let earth_fixed = [sun0[0] * cos - sun0[1] * sin, sun0[0] * sin + sun0[1] * cos, sun0[2]];
            let sun = Vec3::new(earth_fixed[0], -earth_fixed[1], earth_fixed[2]);
            let lit = iss_sunlit(iss.position, sun);
            if let Some(was) = previous {
                if lit && !was && rise.is_none() { rise = Some(t as f64); }
                if !lit && was && set.is_none() { set = Some(t as f64); }
            }
            previous = Some(lit);
            if rise.is_some() && set.is_some() { break; }
        }
        self.control_cache.iss_sun = Some((scene_second, rise, set));
        (rise, set)
    }

    fn next_event_json(&mut self, scene_second: i64) -> Value {
        if let Some((at, event)) = &self.control_cache.next_event {
            // Only ahead of the anchor: going back can uncover an earlier event.
            if scene_second >= *at && scene_second - at < 3600
                && event.as_ref().map_or(true, |e| e["unix"].as_f64().unwrap_or(0.0) > scene_second as f64) {
                return event.clone().unwrap_or(Value::Null);
            }
        }
        let event = crate::events::next_events(scene_second as f64, 1, &["solar_eclipse", "lunar_eclipse"])
            .into_iter().next().map(|e| e.to_value());
        self.control_cache.next_event = Some((scene_second, event.clone()));
        event.unwrap_or(Value::Null)
    }

    /// The world one is at: its names, the planet it goes round and the
    /// worlds that go round it (the panel's "here" list), and the orbit.
    fn world_json(&self) -> Value {
        let world = self.world;
        let name = |body: Body| json!({"name": body.name(), "display": body.display_name()});
        let centre = world.parent().unwrap_or(world);
        let mut family: Vec<Value> = Body::tour().iter().copied().filter(|body| body.parent() == Some(centre)).map(name).collect();
        if !family.is_empty() {
            family.insert(0, name(centre));
        }
        let orbit = self.low_orbit.filter(|_| self.view_mode == ViewMode::LowOrbit)
            .map(|orbit| json!({"height_km": orbit.height_km(), "speed_km_s": orbit.speed_km_s(), "minutes": orbit.period_s() / 60.0}));
        json!({"name": world.name(), "display": world.display_name(), "parent": world.parent().map(name), "family": family, "orbit": orbit})
    }

    pub(super) fn state_json(&mut self) -> Value {
        self.poll_gazetteer();
        let scene = self.scene_unix();
        let view = match self.view_mode {
            _ if self.debug_mode => "debug",
            ViewMode::Onboard if self.fixed_camera => "fixed",
            ViewMode::Onboard => "iss",
            // The Earth's globe stands still or keeps under the ISS; any
            // other world has the one.
            ViewMode::Globe if self.fixed_camera && self.world == Body::Earth => "fixed",
            ViewMode::Globe | ViewMode::Moon => "globe",
            ViewMode::LowOrbit => "orbit",
            ViewMode::FixedPov { .. } => "pov",
            ViewMode::Artemis => "artemis",
        };
        let control = self.controlled_output.and_then(|id| self.outputs.get(&id)).and_then(|o| o.name.clone()).unwrap_or_else(|| "none".into());
        // What is at the view's centre; looking past the limb (the sky, the
        // aurora) there is no ground there, and the place under the camera
        // stands in and says so (the panel's card read "--" in every row).
        let centre = self.cached_projection.as_ref().map(|c| c.focus).and_then(|focus| self.pick_global(focus));
        let here = match centre {
            Some((lat, lon)) => self.here_json(lat, lon),
            None => {
                let camera = self.camera_json();
                match (camera["lat"].as_f64(), camera["lon"].as_f64()) {
                    (Some(lat), Some(lon)) => {
                        let mut here = self.here_json(lat, lon);
                        here["under_camera"] = json!(true);
                        here
                    }
                    _ => Value::Null,
                }
            }
        };
        let (sun, _) = self.effective_celestial();
        let celestial = self.celestial_state;
        let weather = self.renderer.weather_state().map(|w| (w.clouds_unix_utc, w.valid_unix_utc, w.aurora_unix_utc));
        let cloud_look = self.renderer.cloud_look();
        // Clouds are satellite photos, not computed: away from now a typical
        // day for the date stands in (nothing is stored), and says so.
        let clouds_mode = if cloud_look == crate::cloud_look::CloudLook::Unreal {
            "unreal"
        } else if weather.is_none() {
            "static"
        } else if self.climate.active {
            "typical"
        } else if (scene - wall_unix_now()).abs() <= CLIMATE_START_SECONDS {
            "live"
        } else {
            "today"
        };
        let iss = self.iss_json();
        let next_event = self.next_event_json(scene.floor() as i64);
        json!({
            "type": "state",
            "panel_remap": self.panel_remap,
            "unix": scene,
            "utc": utc_string(scene),
            "time": self.time_json(),
            "control": control,
            "view": view,
            "body": self.world.name(),
            "world": self.world_json(),
            "moving": self.glide.as_ref().map(|gliding| gliding.to().name()),
            "camera": self.camera_json(),
            "iss": iss,
            "sun": {"lat": f64::from(sun[2].clamp(-1.0, 1.0)).asin().to_degrees(), "lon": f64::from(sun[1]).atan2(f64::from(sun[0])).to_degrees()},
            "moon": {"illumination": celestial.moon_illuminated_fraction, "phase": moon_phase_name(scene)},
            "here": here,
            "next_event": next_event,
            "data": {"clouds": clouds_mode, "cloud_look": cloud_look.as_str(), "clouds_unix": weather.map(|w| w.0), "gfs_unix": weather.map(|w| w.1), "aurora_unix": weather.map(|w| w.2)},
            "perf": {"fps": self.measured_frame_rate(), "gpu_ms": self.renderer.last_gpu_ms(), "exposure_ev": self.renderer.exposure_ev()},
        })
    }

    // ----- dispatch

    /// Takes the gazetteer once its thread has loaded it.
    pub(super) fn poll_gazetteer(&mut self) {
        if let Some(rx) = &self.gazetteer_loading {
            match rx.try_recv() {
                Ok(gazetteer) => { self.gazetteer = Some(gazetteer); self.gazetteer_loading = None; }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.gazetteer_loading = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub fn handle_json(&mut self, request: &Value) -> Value {
        self.poll_gazetteer();
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let cmd = request.get("cmd").and_then(Value::as_str).unwrap_or("");
        let mut reply = match cmd {
            "state" => json!({"ok": true, "state": self.state_json()}),
            "text" => match request.get("line").and_then(Value::as_str).map(ipc::Request::parse) {
                Some(Ok(parsed)) => {
                    let text = self.handle_socket_request(parsed);
                    json!({"ok": !text.starts_with("error"), "text": text})
                }
                Some(Err(error)) => fail(error),
                None => fail("text needs line"),
            },
            "time" => self.json_time(request),
            "clouds" => self.json_clouds(request),
            "goto" => self.json_goto(request),
            "look_at" => match (num(request, "lat"), num(request, "lon"), self.requested_world(request)) {
                (Some(lat), Some(lon), Ok(world)) => {
                    self.look_at(world, lat, lon, num(request, "distance_re"));
                    json!({"ok": true})
                }
                (_, _, Err(error)) => error,
                _ => fail("look_at needs lat and lon"),
            },
            "places" => match self.requested_world(request) {
                Ok(world) => {
                    let limit = num(request, "limit").unwrap_or(12.0).clamp(1.0, 100.0) as usize;
                    json!({"ok": true, "body": world.name(), "display": world.display_name(), "results": self.known_places(world, limit)})
                }
                Err(error) => error,
            },
            "search" => {
                let q = request.get("q").and_then(Value::as_str).unwrap_or("");
                let limit = num(request, "limit").unwrap_or(8.0).clamp(1.0, 50.0) as usize;
                // The bodies one can fly to (body.rs: planets, moons, dwarf
                // planets, asteroids, the Sun), beside the places on Earth.
                let bodies: Vec<Value> = crate::body::Body::search(q, limit)
                    .into_iter()
                    .map(|body| json!({"name": body.name(), "display": body.display_name(), "kind": body.description(),
                        "radius_km": body.equatorial_radius_km()}))
                    .collect();
                let world = match self.requested_world(request) {
                    Ok(world) => world,
                    Err(error) => return error,
                };
                let results: Vec<Value> = self.find_places(q, limit, world).iter().map(FoundPlace::json).collect();
                json!({"ok": true, "results": results, "bodies": bodies})
            }
            "pick" => self.json_pick(request),
            "events" => self.json_events(request),
            "watch" => self.json_watch(request),
            "bookmark" => self.json_bookmark(request),
            "control" => {
                let on = request.get("on").and_then(Value::as_bool);
                let controlled = self.controlled_output.and_then(|id| self.outputs.get(&id)).and_then(|o| o.name.clone());
                let monitor = request.get("monitor").and_then(Value::as_str).map(str::to_owned)
                    .or_else(|| controlled.clone()).unwrap_or_else(|| self.focus_output_name.clone());
                // The text command toggles: on that output it releases, on
                // another it moves there.
                let toggle = match on {
                    None => true,
                    Some(true) => controlled.as_deref() != Some(monitor.as_str()),
                    Some(false) => controlled.is_some(),
                };
                if toggle {
                    let monitor = if on == Some(false) { controlled.unwrap_or(monitor) } else { monitor };
                    let text = self.handle_socket_request(ipc::Request::Control { monitor });
                    json!({"ok": !text.starts_with("error"), "text": text})
                } else {
                    json!({"ok": true})
                }
            }
            "subscribe" => fail("subscribe must be the first line of its own connection"),
            other => fail(format!("unknown cmd {other:?}")),
        };
        reply["id"] = id;
        reply
    }

    /// Apply the persisted (or env-overridden) cloud look on startup.
    pub(super) fn init_cloud_look(&mut self) {
        if cfg!(target_family = "wasm") {
            return; // It has the one look (webgl.rs).
        }
        let data_dir = user_data_dir();
        let fallback = default_unreal_fallback_dir();
        let look = crate::cloud_look::load_look(
            &data_dir,
            std::env::var_os(crate::cloud_look::CLOUD_LOOK_ENV),
        );
        if look == crate::cloud_look::CloudLook::Unreal {
            if let Some(assets) = crate::cloud_look::locate_unreal_assets(&data_dir, fallback.as_deref()) {
                self.renderer.set_cloud_look(crate::cloud_look::CloudLook::Unreal, Some(assets));
            } else {
                eprintln!(
                    "earth-native: the max-realism look needs {}/unreal (earth-native data get earth); staying in live mode",
                    data_dir.display()
                );
            }
        }
    }

    /// Query (`None`) or switch (`Some(...)`) between `live` and `unreal` (max realism).
    pub(super) fn apply_cloud_look(&mut self, raw: Option<&str>) -> Result<crate::cloud_look::CloudLook, String> {
        let current = self.renderer.cloud_look();
        let Some(action) = raw else {
            return Ok(current);
        };
        let target = crate::cloud_look::CloudLook::parse_action(action, current)
            .ok_or_else(|| format!("unknown cloud look {action:?}; expected live, unreal, max, or toggle"))?;
        let data_dir = user_data_dir();
        let assets = if target == crate::cloud_look::CloudLook::Unreal {
            let fallback = default_unreal_fallback_dir();
            let found = crate::cloud_look::locate_unreal_assets(&data_dir, fallback.as_deref())
                .ok_or_else(|| format!("the max-realism look needs {}/unreal: earth-native data get earth", data_dir.display()))?;
            if self.climate.active {
                self.climate.active = false;
                self.climate.shown = None;
            }
            Some(found)
        } else {
            None
        };
        self.renderer.set_cloud_look(target, assets);
        if let Err(error) = crate::cloud_look::save_look(&data_dir, target) {
            eprintln!("earth-native: could not save cloud look: {error}");
        }
        self.dirty = true;
        Ok(target)
    }

    fn json_clouds(&mut self, request: &Value) -> Value {
        let raw = match request.get("look") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return fail("look must be a string (live, unreal, max, or toggle)"),
        };
        match self.apply_cloud_look(raw) {
            Ok(look) => json!({"ok": true, "look": look.as_str()}),
            Err(error) => fail(error),
        }
    }

    fn json_events(&mut self, request: &Value) -> Value {
        let kinds: Vec<String> = request.get("kinds").and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_owned)).collect())
            .unwrap_or_else(|| ["solar_eclipse", "lunar_eclipse", "moon_phase", "season", "transit", "iss_sunrise", "iss_sunset"].map(String::from).to_vec());
        let from = num(request, "from").unwrap_or_else(|| self.scene_unix());
        let to = num(request, "to");
        let count = num(request, "count").unwrap_or(12.0).clamp(1.0, 200.0) as usize;
        let sky: Vec<&str> = kinds.iter().map(String::as_str).filter(|k| !k.starts_with("iss_")).collect();
        let mut events: Vec<Value> = match to {
            Some(to) => crate::events::events_between(from, to, &sky),
            None => crate::events::next_events(from, count, &sky),
        }.iter().map(crate::events::Event::to_value).collect();
        if kinds.iter().any(|k| k.starts_with("iss_")) {
            // Orbital sunrises and sunsets over the next orbit (the TLE is
            // good for days, not months).
            let (rise, set) = self.iss_sun_events(from.floor() as i64);
            if kinds.iter().any(|k| k == "iss_sunrise") {
                if let Some(t) = rise { events.push(json!({"kind": "iss_sunrise", "unix": t, "title": "ISS sunrise", "subtype": "", "detail": "", "lat": null, "lon": null, "start": null, "end": null})); }
            }
            if kinds.iter().any(|k| k == "iss_sunset") {
                if let Some(t) = set { events.push(json!({"kind": "iss_sunset", "unix": t, "title": "ISS sunset", "subtype": "", "detail": "", "lat": null, "lon": null, "start": null, "end": null})); }
            }
        }
        events.sort_by(|a, b| a["unix"].as_f64().unwrap_or(0.0).total_cmp(&b["unix"].as_f64().unwrap_or(0.0)));
        if let Some(to) = to {
            events.retain(|e| e["unix"].as_f64().unwrap_or(0.0) <= to);
        } else {
            events.truncate(count);
        }
        json!({"ok": true, "events": events})
    }

    /// Jumps to an event and frames it.
    fn json_watch(&mut self, request: &Value) -> Value {
        let Some(event) = request.get("event") else { return fail("watch needs event") };
        let Some(unix) = event.get("unix").and_then(Value::as_f64) else { return fail("event needs unix") };
        let kind = event.get("kind").and_then(Value::as_str).unwrap_or("");
        let now = Instant::now();
        let wall = wall_unix_now();
        match kind {
            "solar_eclipse" => {
                // An hour before greatest eclipse, then 120x: the shadow
                // crosses the planet in about a minute.
                self.time.jump_to(unix - 3600.0, now);
                self.time.set_rate(120.0, now, wall);
                if let (Some(lat), Some(lon)) = (event.get("lat").and_then(Value::as_f64), event.get("lon").and_then(Value::as_f64)) {
                    self.look_at(Body::Earth, lat, lon, Some(3.2));
                }
            }
            "lunar_eclipse" => {
                // The Moon from the Earth's night side: the panel's "moon" view.
                let start = event.get("start").and_then(Value::as_f64).unwrap_or(unix - 5400.0);
                self.time.jump_to(start - 600.0, now);
                self.time.set_rate(60.0, now, wall);
            }
            _ => {
                self.time.jump_to(unix - 300.0, now);
                self.time.set_rate(10.0, now, wall);
            }
        }
        self.apply_time_change(true);
        json!({"ok": true, "time": self.time_json()})
    }

    fn json_bookmark(&mut self, request: &Value) -> Value {
        let mut list = match load_bookmarks() {
            Ok(list) => list,
            Err(error) => return fail(error),
        };
        if request.get("slot").is_some_and(|v| !v.as_i64().is_some_and(|n| (1..=99).contains(&n))) {
            return fail("slot must be a whole number 1-99");
        }
        let slot = request.get("slot").and_then(Value::as_i64);
        match request.get("op").and_then(Value::as_str).unwrap_or("list") {
            "list" => json!({"ok": true, "bookmarks": list}),
            "save" => {
                let name = request.get("name").and_then(Value::as_str).unwrap_or("Bookmark").to_owned();
                let slot = slot.unwrap_or_else(|| (1..=9).find(|s| !list.iter().any(|b| b["slot"].as_i64() == Some(*s))).unwrap_or(9));
                let pov = self.current_pov_readonly();
                let entry = json!({"slot": slot, "name": name, "body": self.world.name(), "view": pov.0, "lat": pov.1.lat, "lon": pov.1.lon, "alt_km": pov.1.alt_km,
                                   "heading": pov.1.heading, "pitch": pov.1.pitch, "fov": pov.1.fov,
                                   "time": if request.get("with_time").and_then(Value::as_bool).unwrap_or(false) { json!(self.scene_unix()) } else { Value::Null }});
                list.retain(|b| b["slot"].as_i64() != Some(slot));
                list.push(entry.clone());
                list.sort_by_key(|b| b["slot"].as_i64().unwrap_or(99));
                match save_bookmarks(&list) {
                    Ok(()) => json!({"ok": true, "bookmark": entry}),
                    Err(error) => fail(format!("could not save bookmarks: {error}")),
                }
            }
            "load" => {
                let Some(entry) = list.iter().find(|b| b["slot"].as_i64() == slot || (slot.is_none() && b["name"] == request["name"])).cloned()
                else { return fail("no such bookmark") };
                if let Some(t) = entry["time"].as_f64() {
                    self.time.jump_to(t, Instant::now());
                    self.apply_time_change(true);
                }
                let to = PovTarget {
                    lat: entry["lat"].as_f64().unwrap_or(0.0), lon: entry["lon"].as_f64().unwrap_or(0.0),
                    alt_km: entry["alt_km"].as_f64().unwrap_or(420.0), heading: entry["heading"].as_f64().unwrap_or(0.0),
                    pitch: entry["pitch"].as_f64().unwrap_or(45.0), fov: entry["fov"].as_f64().unwrap_or(60.0),
                };
                let world = entry["body"].as_str().and_then(Body::parse).unwrap_or(Body::Earth);
                self.fly_to(world, to, num(request, "fly_s").unwrap_or(2.4));
                json!({"ok": true, "bookmark": entry})
            }
            "delete" => {
                let Some(slot) = slot else { return fail("delete needs a slot") };
                list.retain(|b| b["slot"].as_i64() != Some(slot));
                match save_bookmarks(&list) {
                    Ok(()) => json!({"ok": true}),
                    Err(error) => fail(format!("could not save bookmarks: {error}")),
                }
            }
            other => fail(format!("unknown bookmark op {other:?}")),
        }
    }

    /// The free-camera equivalent of the current view, without switching to it.
    fn current_pov_readonly(&self) -> (&'static str, PovTarget) {
        let cam = self.camera_json();
        let get = |k: &str| cam[k].as_f64().unwrap_or(0.0);
        let view = match self.view_mode {
            ViewMode::Globe => "globe",
            ViewMode::Onboard => "iss",
            ViewMode::FixedPov { .. } => "pov",
            ViewMode::LowOrbit => "orbit",
            ViewMode::Moon => "moon",
            ViewMode::Artemis => "artemis",
        };
        let (low, high) = super::pov_altitudes(self.world);
        (view, PovTarget { lat: get("lat"), lon: get("lon"), alt_km: get("alt_km").clamp(f64::from(low), f64::from(high)), heading: get("heading"),
                           pitch: get("pitch").clamp(-89.0, 89.0), fov: get("fov").clamp(8.0, 120.0) })
    }

    // ----- subscribers

    pub fn add_subscriber(&mut self, mut stream: ipc::Stream, hz: f64) {
        let hz = if hz.is_finite() { hz.clamp(0.5, 20.0) } else { 10.0 };
        let first = self.state_json();
        if writeln!(stream, "{first}").is_err() || stream.set_nonblocking(true).is_err() {
            return;
        }
        let interval = Duration::from_secs_f64(1.0 / hz);
        self.subscribers.push(Subscriber { stream, inbox: Vec::new(), outbox: Vec::new(), interval, next_push: Instant::now() + interval });
    }

    pub fn has_subscribers(&self) -> bool {
        !self.subscribers.is_empty()
    }

    /// Reads subscribers' commands, answers them and pushes state when due;
    /// returns `None` when no subscribers remain so the event-loop timer drops
    /// completely instead of polling idle.
    pub fn service_subscribers(&mut self) -> Option<Duration> {
        if self.subscribers.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut subscribers = std::mem::take(&mut self.subscribers);
        let mut state: Option<String> = None;
        subscribers.retain_mut(|sub| {
            let mut buf = [0u8; 4096];
            loop {
                match sub.stream.read(&mut buf) {
                    Ok(0) => return false,
                    Ok(n) => {
                        sub.inbox.extend_from_slice(&buf[..n]);
                        if sub.inbox.len() > 1 << 16 { return false; }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => return false,
                }
            }
            while let Some(end) = sub.inbox.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = sub.inbox.drain(..=end).collect();
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if text.is_empty() { continue; }
                let mut reply = match serde_json::from_str::<Value>(text) {
                    Ok(request) => self.handle_json(&request),
                    Err(error) => fail(format!("bad JSON: {error}")),
                };
                reply["type"] = json!("reply");
                sub.outbox.extend_from_slice(reply.to_string().as_bytes());
                sub.outbox.push(b'\n');
            }
            // A state line only once the last one is gone (a slow reader
            // gets fewer, never a torn line).
            if now >= sub.next_push && sub.outbox.is_empty() {
                let line = state.get_or_insert_with(|| self.state_json().to_string());
                sub.outbox.extend_from_slice(line.as_bytes());
                sub.outbox.push(b'\n');
                sub.next_push = now + sub.interval;
            }
            flush_subscriber(sub)
        });
        self.subscribers.append(&mut subscribers);
        if self.subscribers.is_empty() {
            return None;
        }
        if self.subscribers.iter().any(|s| !s.outbox.is_empty()) {
            return Some(Duration::from_millis(10));
        }
        Some(self.subscribers.iter().map(|s| s.next_push.saturating_duration_since(Instant::now())).min()
            .unwrap_or(Duration::from_millis(100)).max(Duration::from_millis(10)))
    }
}

/// The ISS is lit unless it is inside the Earth's shadow cylinder.
fn iss_sunlit(position: Vec3, sun: Vec3) -> bool {
    let along = position.dot(sun);
    along > 0.0 || (position - sun * along).length() > SCENE_EARTH_RADIUS
}

fn pov_json(to: &PovTarget) -> Value {
    json!({"lat": to.lat, "lon": to.lon, "alt_km": to.alt_km, "heading": to.heading, "pitch": to.pitch, "fov": to.fov})
}

/// A named place on some world.
#[derive(Clone, Debug)]
struct FoundPlace {
    body: Body,
    name: String,
    kind: String,
    lat: f64,
    lon: f64,
    /// From how high up it fills a view well.
    view_alt_km: f32,
    /// On the Earth: its people, its country's code and name, its province.
    pop: u64,
    cc: String,
    country: String,
    admin1: String,
    /// How well it answers a search.
    score: f32,
    /// The Sun's height there (degrees); not worked out on the Earth.
    sun_elev: Option<f64>,
}

impl FoundPlace {
    fn json(&self) -> Value {
        json!({"name": self.name, "kind": self.kind, "body": self.body.name(), "on": self.body.display_name(), "lat": self.lat, "lon": self.lon,
               "pop": self.pop, "cc": self.cc, "country": self.country, "admin1": self.admin1, "view_alt_km": self.view_alt_km, "score": self.score, "sun_elev": self.sun_elev})
    }
}

fn moon_phase_name(unix: f64) -> &'static str {
    // Days since a known new moon (2000-01-06 18:14 UTC), mod the synodic month.
    let age = ((unix - 947_182_440.0) / 86_400.0).rem_euclid(29.530_588);
    match age {
        a if a < 1.85 => "new moon",
        a if a < 5.54 => "waxing crescent",
        a if a < 9.23 => "first quarter",
        a if a < 12.92 => "waxing gibbous",
        a if a < 16.61 => "full moon",
        a if a < 20.30 => "waning gibbous",
        a if a < 23.99 => "last quarter",
        a if a < 27.68 => "waning crescent",
        _ => "new moon",
    }
}

fn utc_string(unix: f64) -> String {
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let secs = unix.floor() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", sod / 3600, (sod % 3600) / 60, sod % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 256 x 128 cover file with fronts and clear patches, its props, and
    /// a climatology that is cloudy in July and clear in January.
    fn analog_fixture() -> (PathBuf, Vec<u8>, (usize, usize)) {
        let dir = std::env::temp_dir().join(format!("earth-native-analog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (256usize, 128usize);
        let mut bgra = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = ((x as f32 * 0.21).sin() * (y as f32 * 0.17).cos() * 1.6).clamp(-1.0, 1.0) * 0.5 + 0.5;
                let i = (y * w + x) * 4;
                bgra[i..i + 4].copy_from_slice(&[7, 9, (v * 255.0) as u8, 11]);
            }
        }
        let clouds = dir.join("clouds.bgra");
        std::fs::write(&clouds, &bgra).unwrap();
        std::fs::write(dir.join("clouds.bgra.json"), format!(r#"{{"width":{w},"height":{h}}}"#)).unwrap();
        let (pw, ph) = (128usize, 64usize);
        let props: Vec<u8> = (0..pw * ph).flat_map(|i| [(i % 251) as u8, 120, 60, 255]).collect();
        std::fs::write(dir.join("clouds-props.bgra"), &props).unwrap();
        std::fs::write(dir.join("clouds-props.bgra.json"), format!(r#"{{"width":{pw},"height":{ph}}}"#)).unwrap();
        let (cw, ch) = (72usize, 36usize);
        let mut months = vec![0u8; 12 * cw * ch];
        for m in 0..12 {
            let v = if (4..=8).contains(&m) { 220 } else if m == 0 || m == 11 || m == 1 { 40 } else { 128 };
            months[m * cw * ch..(m + 1) * cw * ch].fill(v);
        }
        (clouds, months, (cw, ch))
    }

    #[test]
    fn analog_clouds_are_today_at_now_and_move_away_from_it() {
        let (clouds, months, grid) = analog_fixture();
        let now = 1_794_055_000.0; // 2026-11-07
        let source = AnalogSource::open(&clouds, &months, grid, now).expect("source");
        let observed = std::fs::read(&clouds).unwrap();
        let cover_of = |b: &[u8]| b.chunks(4).map(|p| f32::from(p[2]) / 255.0).collect::<Vec<_>>();
        let (at_now, props) = analog_clouds(&source, &months, grid, now, now);
        // At now: today's cover (to the logit table's rounding), other channels untouched.
        let err = cover_of(&at_now).iter().zip(cover_of(&observed)).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err <= 0.02, "max error at now {err}");
        assert!(at_now.chunks(4).all(|p| p[0] == 7 && p[1] == 9 && p[3] == 11));
        assert_eq!(props.as_ref().map(Vec::len), Some(128 * 64 * 4));
        // A day later the weather has moved; the same date gives the same clouds.
        let (next_day, _) = analog_clouds(&source, &months, grid, now, now + 86_400.0);
        let moved = cover_of(&next_day).iter().zip(cover_of(&at_now)).map(|(a, b)| (a - b).abs()).sum::<f32>() / (256.0 * 128.0);
        assert!(moved > 0.05, "day-to-day change {moved}");
        assert_eq!(next_day, analog_clouds(&source, &months, grid, now, now + 86_400.0).0);
        // Running backwards works the same way.
        let (yesterday, _) = analog_clouds(&source, &months, grid, now, now - 86_400.0);
        assert_ne!(yesterday, at_now);
        // The season follows the target date: July cloudier than January.
        let mean = |b: &[u8]| cover_of(b).iter().sum::<f32>() / (256.0 * 128.0);
        let july = mean(&analog_clouds(&source, &months, grid, now, 1_816_000_000.0).0); // 2027-07-19
        let january = mean(&analog_clouds(&source, &months, grid, now, 1_800_000_000.0).0); // 2027-01-15
        assert!(july > january + 0.25, "july {july} january {january}");
        let _ = std::fs::remove_dir_all(clouds.parent().unwrap());
    }

    /// cargo test --release analog_bench -- --ignored --nocapture (needs
    /// the live weather and the climatology installed).
    #[test]
    #[ignore]
    fn analog_bench_on_live_data() {
        let current: Value = serde_json::from_str(&std::fs::read_to_string(user_data_dir().join("weather/current.json")).unwrap()).unwrap();
        let clouds = PathBuf::from(current["clouds_texture"].as_str().unwrap());
        let climate = ClimateClouds::load();
        let months = climate.months.expect("climatology");
        let grid = (climate.width, climate.height);
        let now = wall_unix_now();
        let t = Instant::now();
        let source = AnalogSource::open(&clouds, &months, grid, now).unwrap();
        println!("source {}x{}: {:?}", source.width, source.height, t.elapsed());
        for days in [0.5, 3.0, 40.0, 200.0] {
            let t = Instant::now();
            let (cover, props) = analog_clouds(&source, &months, grid, now, now + days * 86_400.0);
            let mean = cover.chunks(4).map(|p| f32::from(p[2])).sum::<f32>() / 255.0 / (cover.len() / 4) as f32;
            println!("+{days} d: {:?}, mean cover {mean:.3}, props {}", t.elapsed(), props.is_some());
        }
    }

    #[test]
    fn analog_layers_cross_fade_and_reset() {
        for days in [-30.0, -2.0, -0.3, 0.0, 0.7, 1.9, 2.0, 5.5, 400.0] {
            let [a, b] = analog_layers(days);
            assert!((a.0 + b.0 - 1.0).abs() < 1e-9, "weights sum at {days}");
            assert!(a.1.abs() <= ANALOG_CYCLE_DAYS / 2.0 + 1e-9 && b.1.abs() <= ANALOG_CYCLE_DAYS / 2.0 + 1e-9);
        }
        let [now, other] = analog_layers(0.0);
        assert_eq!((now.0, now.1, now.2), (1.0, 0.0, 0.0));
        assert_eq!(other.0, 0.0);
    }

    #[test]
    fn time_runs_pauses_and_comes_back_live() {
        let now = Instant::now();
        let mut t = TimeControl::live();
        assert_eq!(t.timestamp(now, (1_000, 5)), (1_000, 5));
        t.set_rate(600.0, now, 1_000.0);
        assert!(t.is_running());
        let later = now + Duration::from_secs(2);
        assert!((t.scene_seconds(later, 1_002.0) - 2_200.0).abs() < 1.0e-6);
        t.set_rate(0.0, later, 1_002.0);
        assert_eq!(t.mode, TimeMode::Paused);
        assert!((t.scene_seconds(later + Duration::from_secs(9), 1_011.0) - 2_200.0).abs() < 1.0e-6);
        t.step(-200.0, later, 1_002.0);
        assert!((t.scene_seconds(later, 1_002.0) - 2_000.0).abs() < 1.0e-6);
        // Back to 1x at the wall clock is live again.
        t.jump_to(1_002.0, later);
        t.set_rate(1.0, later, 1_002.0);
        assert!(t.is_live());
    }

    #[test]
    fn negative_times_split_into_seconds_and_microseconds() {
        let now = Instant::now();
        let t = TimeControl::paused(-1.25);
        assert_eq!(t.timestamp(now, (0, 0)), (-2, 750_000));
    }

    #[test]
    fn framing_puts_the_place_at_the_view_centre() {
        // From 420 km at 45 degrees down, looking north: the camera stands
        // south of the place, and the line of sight meets the ground there.
        let view = frame_place(21.5, 39.2, 420.0, 45.0, 0.0, 40.0, EARTH_EQUATORIAL_RADIUS_KM);
        assert!(view.lat < 21.5 && (view.lon - 39.2).abs() < 1.0e-6);
        let back_km = arc((view.lat, view.lon), (21.5, 39.2)) * EARTH_EQUATORIAL_RADIUS_KM;
        assert!(back_km > 350.0 && back_km < 460.0, "{back_km}");
        // Straight down: no offset.
        let down = frame_place(10.0, 20.0, 420.0, 89.0, 0.0, 40.0, EARTH_EQUATORIAL_RADIUS_KM);
        assert!(arc((down.lat, down.lon), (10.0, 20.0)) * EARTH_EQUATORIAL_RADIUS_KM < 10.0);
    }

    #[test]
    fn flights_follow_the_great_circle_and_end_on_target() {
        let from = PovTarget { lat: 51.5, lon: -0.1, alt_km: 420.0, heading: 0.0, pitch: 45.0, fov: 40.0 };
        let to = PovTarget { lat: 21.5, lon: 39.2, alt_km: 420.0, heading: 90.0, pitch: 45.0, fov: 40.0 };
        let start = Instant::now();
        let flight = Flight { from, to, start, seconds: 2.0, radius_km: EARTH_EQUATORIAL_RADIUS_KM };
        let (mid, done) = flight.at(start + Duration::from_secs(1));
        assert!(!done && mid.alt_km > 420.0);
        let (end, done) = flight.at(start + Duration::from_secs(3));
        assert!(done && (end.lat - 21.5).abs() < 1.0e-6 && (end.lon - 39.2).abs() < 1.0e-6 && (end.heading - 90.0).abs() < 1.0e-6);
    }

    #[test]
    fn utc_strings_and_moon_phases() {
        assert_eq!(utc_string(0.0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_string(1_794_055_000.0), "2026-11-07T12:36:40Z");
        // 2026-11-24 14:53 UTC was a full moon.
        assert_eq!(moon_phase_name(1_795_532_000.0), "full moon");
    }

    /// docs/CONTROL.md has a section for every command the dispatcher knows.
    #[test]
    fn every_json_command_is_in_the_protocol_reference() {
        let source = include_str!("control.rs");
        let start = source.find("pub fn handle_json").expect("the dispatcher");
        let body = &source[start..];
        let body = &body[..body.find("\n    }\n").expect("the dispatcher's end")];
        let reference = include_str!("../../docs/CONTROL.md");
        let mut commands = Vec::new();
        for line in body.lines() {
            // Top-level arms sit at twelve spaces: `            "name" => ...`.
            let Some(rest) = line.strip_prefix("            \"") else { continue };
            let Some((name, tail)) = rest.split_once('"') else { continue };
            if tail.trim_start().starts_with("=>") && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                commands.push(name);
            }
        }
        assert_eq!(commands.len(), 14, "the dispatcher's commands changed: {commands:?}");
        for name in commands {
            assert!(reference.contains(&format!("### `{name}`")), "docs/CONTROL.md has no section for `{name}`");
        }
    }
}
