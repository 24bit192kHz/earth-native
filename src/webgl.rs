//! The renderer of the web wallpaper (web/): the max look and every world, on
//! WebGL 2. It stands in for vulkan.rs behind the same calls; the pictures
//! come from the same shaders and the same per-frame maths (frame.rs), in the
//! same passes. The page itself (web/gl.js) holds the WebGL objects and reads
//! the maps; page.rs says what it is asked to do.
//!
//! One page shows one output. Nothing waits: a map or a tile that is not here
//! yet is drawn a little coarser, and sharpens when it comes.

use std::{
    f32::consts::SQRT_2,
    time::Instant,
};

use ash::vk;

pub use crate::frame::{BodyPoint, DrawnBody, FrameUniforms, Globe, LogicalRect, OutputView, Shot, Shown, StillPlan, MAX_BODY_POINTS, MAX_GLOBES};
use crate::{
    body::Body,
    cloud_look::{CloudLook, UnrealAssets},
    day_color::map_stem,
    frame::*,
    vt_feedback::OutputDescriptor,
};

#[path = "webgl/page.rs"]
mod page;
#[path = "webgl/tiles.rs"]
mod tiles;

use page::{Arrival, Blend, Block, Format, Program, Target, Texture, Timed, LEVELS, LINEAR, REPEAT_U, REPEAT_V, SCREEN};
use tiles::Tiles;

pub type RendererResult<T> = Result<T, Box<dyn std::error::Error>>;

/// A still is drawn in at most this many parts.
const MAX_STILL_STEPS: u32 = 9;
/// Levels of the scene's pyramid that the glare reads (bloom.frag).
const SCENE_LEVELS: u32 = 10;
/// Width of the meter's picture, and how much finer it is drawn.
const METER_WIDTH: u32 = 64;
const METER_FINER: u32 = 2;
/// A map of the whole globe: round in longitude, not over the poles.
const GLOBE_MAP: u32 = REPEAT_U | LINEAR | LEVELS;
/// One that the shader itself wraps, or that is a tile.
const TILE_MAP: u32 = REPEAT_U | REPEAT_V | LINEAR | LEVELS;

/// The size of assets/lamp-mix.bgra, and of the seasons that go with it.
pub const LAMP_MAP: [usize; 2] = [512, 256];

/// The page draws into its own canvas.
pub enum SurfaceSource {
    Page,
}

/// Nothing here ends the page: a lost context comes back (web/main.js).
pub fn unrecoverable_render_error(_: &(dyn std::error::Error + 'static)) -> Option<std::convert::Infallible> {
    None
}

/// The maps of the Earth and the sky, held from the start.
struct Maps {
    sky_tables: Texture,
    day: Texture,
    relief: Texture,
    cloud_detail: Texture,
    cloud_masks: Texture,
    clouds: Texture,
    night: Texture,
    /// The colour of the street lamps by country, and the green that is gone
    /// on the day of the season.
    lamps: Texture,
    season_of: Option<i64>,
    /// The snow and ice of the half month shown, and of the one to be shown.
    snow: Option<Texture>,
    next_snow: Option<Texture>,
    snow_of: Option<usize>,
    stars: Texture,
    moon: Texture,
    star_catalogue: Texture,
    star_count: u32,
    rings: Option<Texture>,
    /// Stand-ins, one texel each: opaque black, a flat surface.
    black: Texture,
    flat: Texture,
}

impl Maps {
    fn open() -> RendererResult<Self> {
        let map = |name: &str, sampling: u32| Texture::map(name, sampling).ok_or_else(|| format!("the wallpaper's folder has no map \"{name}\""));
        let (bytes, width, height, star_count) = crate::star_catalog::bake();
        let star_catalogue = Texture::new(Format::Rgba8, width, height, 1, 0);
        // (Blue first, for Vulkan.)
        let bytes: Vec<u8> = bytes.chunks_exact(4).flat_map(|texel| [texel[2], texel[1], texel[0], texel[3]]).collect();
        star_catalogue.put(0, [0, 0, 0], [width, height], &bytes);
        Ok(Self {
            sky_tables: map("sky", LINEAR)?,
            day: map("day", GLOBE_MAP)?,
            relief: map("relief", GLOBE_MAP)?,
            cloud_detail: map("cloud-detail", TILE_MAP)?,
            cloud_masks: map("masks", REPEAT_U | REPEAT_V | LINEAR)?,
            clouds: map("clouds", TILE_MAP)?,
            night: map("night", TILE_MAP)?,
            lamps: Texture::new(Format::Rgba8, LAMP_MAP[0] as u32, LAMP_MAP[1] as u32, 1, REPEAT_U | REPEAT_V | LINEAR),
            season_of: None,
            snow: None,
            next_snow: None,
            snow_of: None,
            stars: map("stars", GLOBE_MAP)?,
            moon: map("moon-small", GLOBE_MAP)?,
            star_catalogue,
            star_count,
            rings: Texture::map("saturn-ring", LINEAR | LEVELS),
            black: Texture::plain([0, 0, 0, 255]),
            flat: Texture::plain([128, 128, 128, 255]),
        })
    }

    fn all(&self) -> [&Texture; 9] {
        [&self.sky_tables, &self.day, &self.relief, &self.cloud_detail, &self.cloud_masks, &self.clouds, &self.night, &self.stars, &self.moon]
    }

    /// The season follows the clock shown; a week of it is not seen.
    fn sync_season(&mut self, day: i64) {
        if self.season_of.is_some_and(|of| (day - of).abs() < 7) {
            return;
        }
        let gone = std::fs::read("/data/seasons.u8").ok().and_then(|seasons| crate::ground_today::gone_green_of(&seasons, day));
        // (Blue first in the file, for Vulkan; the season takes its place.)
        let texels: Vec<u8> = include_bytes!("../assets/lamp-mix.bgra").chunks_exact(4).enumerate()
            .flat_map(|(i, texel)| [texel[2], texel[1], gone.as_ref().map_or(texel[0], |gone| gone[i]), texel[3]]).collect();
        self.lamps.put(0, [0, 0, 0], LAMP_MAP.map(|side| side as u32), &texels);
        self.season_of = Some(day);
    }

    /// So does the snow. The last map stays until the next is whole.
    fn sync_snow(&mut self, day: i64) {
        let part = crate::ground_today::snow_map_of(day);
        if self.snow_of != Some(part) {
            self.next_snow = Texture::map(&format!("snow-{part}"), LINEAR | LEVELS);
            self.snow_of = Some(part);
        }
        if self.next_snow.as_ref().is_some_and(|next| self.snow.is_none() || next.arrival() == Arrival::Complete) {
            self.snow = self.next_snow.take();
        }
    }
}

/// A map that is there, coarse or whole.
fn usable(map: &Option<Texture>) -> Option<&Texture> {
    map.as_ref().filter(|map| matches!(map.arrival(), Arrival::Usable | Arrival::Complete))
}

fn on_its_way(map: &Texture) -> bool {
    matches!(map.arrival(), Arrival::Awaited | Arrival::Usable)
}

/// A world's own maps, held while it is drawn.
struct GlobeMaps {
    body: Body,
    albedo: Option<Texture>,
    relief: Option<Texture>,
}

impl GlobeMaps {
    fn open(body: Body) -> Self {
        let stem = map_stem(body.name());
        Self {
            body,
            albedo: Texture::map(&stem, GLOBE_MAP),
            // (The Moon's belongs to the sky it is drawn in from the Earth.)
            relief: (body != Body::Moon).then(|| Texture::map(&format!("{stem}-relief"), GLOBE_MAP)).flatten(),
        }
    }
}

/// The Moon near by: its map whole, its relief, its heights.
type MoonMaps = [Option<Texture>; 3];

/// The bodies' block (shaders/bodies.glsl, WEB); the points are a texture.
#[repr(C)]
#[derive(Clone, Copy)]
struct Bodies {
    count: [u32; 4],
    drawn: DrawnBody,
}

/// Three texels a point: direction, sun, light.
fn points_texture() -> Texture {
    Texture::new(Format::Rgba32f, 3, MAX_BODY_POINTS as u32, 1, 0)
}

/// What the output is drawn into, at one size.
struct Targets {
    scene: Texture,
    scene_target: Target,
    levels: u32,
    /// The glare: an eighth of the scene's size, then half of it.
    glare: [(Texture, Target, vk::Extent2D); 2],
    aurora: [Texture; 2],
    aurora_target: Target,
    aurora_extent: vk::Extent2D,
    meter: Texture,
    meter_target: Target,
    meter_read: Target,
    /// Of the picture read back.
    meter_extent: vk::Extent2D,
}

impl Targets {
    fn new(extent: vk::Extent2D) -> Self {
        let full = u32::BITS - extent.width.max(extent.height).max(1).leading_zeros();
        let levels = full.min(SCENE_LEVELS);
        let scene = Texture::new(Format::Rgba16f, extent.width, extent.height, levels, LINEAR | LEVELS);
        let glare = [8, 2].map(|part| {
            let extent = vk::Extent2D { width: extent.width.div_ceil(part).max(1), height: extent.height.div_ceil(part).max(1) };
            let texture = Texture::new(Format::R11g11b10f, extent.width, extent.height, 1, LINEAR);
            let target = Target::new(&texture, None, 0);
            (texture, target, extent)
        });
        let aurora_extent = vk::Extent2D { width: extent.width.div_ceil(2).max(1), height: extent.height.div_ceil(2).max(1) };
        let aurora = [(); 2].map(|()| Texture::new(Format::R11g11b10f, aurora_extent.width, aurora_extent.height, 1, LINEAR));
        let mut coarser = 0;
        while (extent.width >> coarser) > METER_WIDTH && coarser + 1 < levels {
            coarser += 1;
        }
        let meter_extent = vk::Extent2D { width: (extent.width >> coarser).max(1), height: (extent.height >> coarser).max(1) };
        let meter = Texture::new(Format::Rgba16f, meter_extent.width << METER_FINER, meter_extent.height << METER_FINER, METER_FINER + 1, LINEAR | LEVELS);
        Self {
            scene_target: Target::new(&scene, None, 0),
            scene,
            levels,
            glare,
            aurora_target: Target::new(&aurora[0], Some(&aurora[1]), 0),
            aurora,
            aurora_extent,
            meter_target: Target::new(&meter, None, 0),
            meter_read: Target::new(&meter, None, METER_FINER),
            meter,
            meter_extent,
        }
    }
}

/// The page's one output.
struct Output {
    id: u32,
    extent: vk::Extent2D,
    scene_extent: vk::Extent2D,
    viewport: LogicalRect,
    targets: Targets,
    /// Made when the first still is drawn.
    stills: Vec<(Texture, Target)>,
    held: HeldStills,
    still_clock: u32,
    show_clock: u32,
    /// The camera's own grain, which frames made of stills get afterwards.
    still_grain: f32,
    /// A picture's meter reading on its way: exposure, Moon, least share.
    metering: Option<(f32, Option<MoonMeter>, f32)>,
    last_meter: Option<MeterReading>,
}

/// A still that is being drawn.
struct StillJob {
    uniforms: FrameUniforms,
    camera: CameraSettings,
    body_selector: f32,
    shot: Shot,
    step: u32,
    plan: StillPlan,
}

pub struct Renderer {
    maps: Maps,
    globes: Vec<GlobeMaps>,
    /// The worlds shown: the drawn one, then those beside it.
    shown: [Option<Body>; 1 + MAX_GLOBES],
    moon: MoonMaps,
    points: [Texture; 1 + MAX_GLOBES],
    tiles: Option<Tiles>,
    output: Option<Output>,
    suspended: bool,
    still: Option<StillJob>,
    current_body: Body,
    exposure: ExposureController,
    /// The first picture was drawn: every map and program was there.
    started: bool,
}

fn whole(extent: vk::Extent2D) -> vk::Rect2D {
    vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent }
}

fn size(extent: vk::Extent2D) -> [u32; 2] {
    [extent.width, extent.height]
}

fn intersection(a: vk::Rect2D, b: vk::Rect2D) -> Option<vk::Rect2D> {
    let (left, top) = (a.offset.x.max(b.offset.x), a.offset.y.max(b.offset.y));
    let right = (a.offset.x + a.extent.width as i32).min(b.offset.x + b.extent.width as i32);
    let bottom = (a.offset.y + a.extent.height as i32).min(b.offset.y + b.extent.height as i32);
    (right > left && bottom > top).then(|| vk::Rect2D {
        offset: vk::Offset2D { x: left, y: top },
        extent: vk::Extent2D { width: (right - left) as u32, height: (bottom - top) as u32 },
    })
}

/// Strip `index` of `count` across the scene, top to bottom.
fn scene_strip(extent: vk::Extent2D, index: u32, count: u32) -> vk::Rect2D {
    let row = |i: u32| (u64::from(extent.height) * u64::from(i) / u64::from(count.max(1))) as u32;
    vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: row(index) as i32 },
        extent: vk::Extent2D { width: extent.width, height: row(index + 1) - row(index) },
    }
}

impl Renderer {
    pub fn new() -> RendererResult<Self> {
        Ok(Self {
            maps: Maps::open()?,
            globes: Vec::new(),
            shown: [None; 1 + MAX_GLOBES],
            moon: Default::default(),
            points: [(); 1 + MAX_GLOBES].map(|()| points_texture()),
            tiles: None,
            output: None,
            suspended: false,
            still: None,
            current_body: Body::Earth,
            exposure: ExposureController::new(),
            started: false,
        })
    }

    /// The page may show itself: there is a picture.
    pub fn started(&self) -> bool {
        self.started
    }

    pub fn set_body(&mut self, body: Body) {
        if body != self.current_body {
            self.exposure.cut();
        }
        self.current_body = body;
    }

    /// Switch the drawn body without a cut: a flight hands over from one
    /// body to the next while both are a pixel or less across.
    pub fn set_body_in_flight(&mut self, body: Body) {
        self.current_body = body;
    }

    /// How far the camera opens up to the stars on a flight between two
    /// bodies (0 to 1), None off one.
    pub fn set_flight_exposure(&mut self, stars: Option<f32>) {
        let exposure = &mut self.exposure;
        if self.current_body == Body::Earth && stars.is_some() != exposure.flight.is_some() {
            // The Earth's look has an exposure of its own (camera_settings):
            // the flight takes over from it.
            exposure.ev = unreal_preexposure().log2();
        }
        exposure.flight = stars;
    }

    pub fn body(&self) -> Body {
        self.current_body
    }

    /// The max look has the public clouds, not today's.
    pub fn weather_state(&self) -> Option<&crate::weather::WeatherState> {
        None
    }

    pub fn has_weather_animation(&self) -> bool {
        false
    }

    pub fn reload_weather(&mut self) -> RendererResult<()> {
        Ok(())
    }

    pub fn set_synthetic_clouds(&mut self, _cover: Vec<u8>, _props: Option<Vec<u8>>) {}

    pub fn synthetic_clouds_shown(&self) -> bool {
        false
    }

    pub fn clear_synthetic_cloud_cover(&mut self) {}

    pub fn cloud_look(&self) -> CloudLook {
        CloudLook::Unreal
    }

    pub fn set_cloud_look(&mut self, _look: CloudLook, _assets: Option<UnrealAssets>) {}

    /// The page's canvas can be saved from the page.
    pub fn capture_frame(&mut self) -> RendererResult<serde_json::Value> {
        Err("no captures on the web".into())
    }

    pub fn capture_pending(&self, _output_id: u32) -> bool {
        false
    }

    pub fn set_debug_scene(&mut self, _scene_name: &str) {}

    pub fn set_deep_colour(&mut self, _deep: bool) {}

    pub fn set_output_depth(&mut self, _output_id: u32, _bits: u32) {}

    pub fn last_gpu_ms(&self) -> f32 {
        page::time_read(false)
    }

    /// GPU time of the last picture, and of a frame shown between two (ms).
    pub fn output_gpu_ms(&self, _output_id: u32) -> (f32, f32) {
        (page::time_read(false), page::time_read(true))
    }

    pub fn status_fields(&self) -> String {
        let (ground, statics) = self.tiles.as_ref().map_or((0, 0), |tiles| tiles.wanted);
        let held = self.tiles.as_ref().map_or(0, Tiles::resident_bytes) as f64 / (1024.0 * 1024.0);
        format!("vt_tiles={ground} static_tiles={statics} body={} cloud_look=unreal vt_vram_mb={held:.1} gpu_ms={:.2} between_ms={:.2} loading={}",
            self.current_body.name(), page::time_read(false), page::time_read(true), self.loading())
    }

    /// Makes the output, or makes it anew at another size.
    ///
    /// # Safety
    /// None is needed: the Vulkan renderer's call takes a native window.
    pub unsafe fn configure_output(&mut self, output_id: u32, _source: SurfaceSource, extent: vk::Extent2D, viewport: LogicalRect,
        _output_name: &str) -> RendererResult<()> {
        if extent.width == 0 || extent.height == 0 || !viewport.is_valid() {
            return Ok(());
        }
        self.still = None;
        let scale = parse_render_scale(std::env::var("EARTH_NATIVE_RENDER_SCALE").ok().as_deref());
        let scene_extent = scaled_render_extent(extent, scale);
        // (Its textures go before the new ones come.)
        self.output = None;
        let pixels = u64::from(scene_extent.width) * u64::from(scene_extent.height);
        if self.tiles.is_none() {
            self.tiles = Some(Tiles::new(pixels)?);
        }
        self.output = Some(Output {
            id: output_id,
            extent,
            scene_extent,
            viewport,
            targets: Targets::new(scene_extent),
            stills: Vec::new(),
            held: HeldStills::default(),
            still_clock: 0,
            show_clock: 0,
            still_grain: 0.0,
            metering: None,
            last_meter: None,
        });
        Ok(())
    }

    fn output(&self, output_id: u32) -> Option<&Output> {
        self.output.as_ref().filter(|output| output.id == output_id)
    }

    fn output_mut(&mut self, output_id: u32) -> Option<&mut Output> {
        self.output.as_mut().filter(|output| output.id == output_id)
    }

    pub fn set_viewport(&mut self, output_id: u32, viewport: LogicalRect) {
        if let Some(output) = self.output_mut(output_id) {
            output.viewport = viewport;
        }
    }

    pub fn destroy_output(&mut self, output_id: u32) {
        if self.output(output_id).is_some() {
            self.still = None;
            self.output = None;
        }
    }

    pub fn destroy_outputs(&mut self) {
        self.still = None;
        self.output = None;
    }

    /// (Wallpaper Engine stops the page when nothing of it shows.)
    pub fn set_output_view(&mut self, _output_id: u32, _view: OutputView) {}

    pub fn set_output_suspended(&mut self, _output_id: u32, suspended: bool) -> bool {
        std::mem::replace(&mut self.suspended, suspended) != suspended
    }

    pub fn output_suspended(&self, _output_id: u32) -> bool {
        self.suspended
    }

    pub fn all_outputs_suspended(&self) -> bool {
        self.suspended && self.output.is_some()
    }

    pub fn output_is_active(&self, output_id: u32) -> bool {
        self.output(output_id).is_some() && !self.suspended
    }

    /// The maps of the drawn world, of those beside it, and the Moon's.
    fn sync_globes(&mut self, uniforms: &FrameUniforms) {
        let [first, second] = uniforms.globes.map(|globe| globe.body());
        self.shown = [Some(self.current_body), first, second].map(|body| body.filter(|body| *body != Body::Earth));
        let shown = self.shown;
        self.globes.retain(|maps| shown.contains(&Some(maps.body)));
        for body in shown.into_iter().flatten() {
            if !self.globes.iter().any(|maps| maps.body == body) {
                self.globes.push(GlobeMaps::open(body));
            }
        }
        // From an orbit of the Earth the Moon is 20 pixels across; its maps
        // are worth their memory where it is a world (or soon will be).
        let near = self.current_body == Body::Earth && {
            let (centre, radius) = moon_scene_sphere(uniforms);
            let distance = (0..3).map(|c| (centre[c] - uniforms.camera_position[c]).powi(2)).sum::<f32>().sqrt();
            distance > radius && (radius / distance).asin() >= if self.exposure.flight.is_some() { 0.008 } else { 0.02 }
        };
        if near && self.moon[0].is_none() {
            self.moon = ["moon", "moon-relief", "moon-height"].map(|name| Texture::map(name, GLOBE_MAP));
        } else if !near {
            self.moon = Default::default();
        }
    }

    /// A refresh of the display: tiles that came since the last picture are
    /// there for the next.
    pub fn refreshed(&mut self) {
        if let (true, None, Some(tiles)) = (self.current_body == Body::Earth, &self.still, self.tiles.as_mut()) {
            tiles.place_arrived();
        }
    }

    /// Something shown is still coarser than it will be.
    fn loading(&self) -> bool {
        self.maps.all().into_iter().chain(&self.maps.snow).chain(&self.maps.next_snow).any(on_its_way)
            || self.globes.iter().flat_map(|maps| [&maps.albedo, &maps.relief]).chain(&self.moon).flatten().any(on_its_way)
            || self.current_body == Body::Earth && self.tiles.as_ref().is_some_and(Tiles::busy)
    }

    /// Everything the first picture needs is there.
    fn can_start(&self) -> bool {
        [Program::Sky, Program::Stars, Program::Globe, Program::Earth, Program::Aurora, Program::Bloom, Program::EarthStill,
            Program::WorldStill, Program::EarthScreen, Program::WorldScreen, Program::Between, Program::Meter].into_iter().all(page::ready)
            && self.maps.all().into_iter().chain(&self.maps.snow).all(|map| map.arrival() != Arrival::Awaited)
    }

    /// What a picture needs before it is drawn: maps and tiles asked for and
    /// placed, the camera's exposure. None while there is nothing to draw
    /// with; else the uniforms completed, the camera and the body's shader id.
    fn prepare(&mut self, mut uniforms: FrameUniforms) -> Option<(FrameUniforms, CameraSettings, f32)> {
        self.sync_globes(&uniforms);
        let day = uniforms.unix_seconds.div_euclid(86_400);
        self.maps.sync_season(day);
        self.maps.sync_snow(day);
        let earth = self.current_body == Body::Earth;
        uniforms.nasa_materials = true;
        uniforms.nasa_clouds = true;
        uniforms.night_log_radiance = true;
        uniforms.live_cloud_unreal = earth;
        uniforms.live_cloud_unreal_vt = earth;
        uniforms.live_snow = earth && usable(&self.maps.snow).is_some();
        let output = self.output.as_mut()?;
        if let (true, Some(tiles)) = (earth, self.tiles.as_mut()) {
            tiles.update(uniforms, OutputDescriptor { viewport: output.viewport, physical_extent: size(output.scene_extent) });
        }
        if let Some((preexposure, moon, min_share)) = output.metering.as_ref() {
            let extent = output.targets.meter_extent;
            if let Some(texels) = page::take_pixels(size(extent)) {
                output.last_meter = read_meter(texels.into_iter(), extent.width as usize, extent.height as usize, *preexposure,
                    moon.as_ref(), *min_share);
                output.metering = None;
            }
        }
        let reading = output.last_meter;
        if !self.started && !self.can_start() {
            return None;
        }
        self.started = true;

        let sunrise = earth && if self.exposure.sunrise {
            sunrise_in_view_within(&uniforms, 0.12, 1.5)
        } else {
            sunrise_in_view(&uniforms)
        };
        self.exposure.sunrise = sunrise;
        self.exposure.planet = (!earth).then(|| {
            if self.current_body == Body::Sun {
                // (vulkan.rs `prepare`: as a solar telescope's filter does.)
                return 46_200.0 / 0.8 * 2.0 * SQRT_2;
            }
            let solar_au = f64::from(uniforms.sun_distance_earth_radii) * crate::sky::GROUND_KM / 149_597_870.7;
            (1.0 / (solar_au * solar_au).max(1.0e-6)) as f32
        });
        if !earth {
            self.exposure.update(reading, None, sunrise, Instant::now());
        } else if let Some(stars) = self.exposure.flight {
            self.exposure.fly(unreal_preexposure().log2(), stars, Instant::now());
        } else {
            self.exposure.frame = self.exposure.frame.wrapping_add(1);
        }
        let body_selector = self.current_body.id();
        let camera = camera_settings(uniforms, body_selector, &self.exposure, earth, uniforms.live_cloud_unreal);
        Some((uniforms, camera, body_selector))
    }

    /// The next picture would not look the same.
    fn wants_another(&self) -> bool {
        self.loading() || self.current_body != Body::Earth
            && (self.exposure.converging() || self.output.as_ref().is_some_and(|output| output.metering.is_some()))
    }

    /// Draws the scene and shows it, now. True: another frame is wanted.
    pub fn render(&mut self, uniforms: FrameUniforms) -> RendererResult<bool> {
        self.close_still()?;
        if self.suspended || self.output.is_none() {
            return Ok(false);
        }
        let Some((uniforms, camera, body_selector)) = self.prepare(uniforms) else { return Ok(true) };
        let Some(area) = self.output.as_ref().map(|output| output.viewport) else { return Ok(false) };
        page::time_begin(Timed::Frame);
        let picture = Picture::new(self, &uniforms, body_selector, &camera, area);
        picture.draw_scene(self, None);
        self.draw_glare();
        self.draw_camera(&uniforms, body_selector, &camera, area, None);
        page::time_end();
        self.read_exposure(&picture, &uniforms, body_selector, &camera);
        page::fence();
        Ok(self.wants_another())
    }

    /// Begins a picture for the moment `at`, kept to make the frames around
    /// that moment from (`show`): this draws its first part, `continue_still`
    /// the others. False: it could not be drawn now.
    pub fn begin_still(&mut self, output_id: u32, uniforms: FrameUniforms, at: f64, plan: StillPlan) -> RendererResult<bool> {
        self.close_still()?;
        if self.output(output_id).is_none() {
            return Ok(false);
        }
        let Some((uniforms, camera, body_selector)) = self.prepare(uniforms) else { return Ok(false) };
        let Some(output) = self.output_mut(output_id) else { return Ok(false) };
        if output.stills.is_empty() {
            output.stills = (0..STILLS).map(|_| {
                let texture = Texture::new(Format::Rgb10a2, output.extent.width, output.extent.height, 1, LINEAR);
                let target = Target::new(&texture, None, 0);
                (texture, target)
            }).collect();
        }
        let aside = if plan.aside {
            output.still_clock = output.still_clock.wrapping_add(1);
            let [x, y] = aside(output.still_clock);
            let step = |output: u32, scene: u32| f64::from(output) / f64::from(scene.max(1));
            [x * step(output.extent.width, output.scene_extent.width), y * step(output.extent.height, output.scene_extent.height)]
        } else {
            [0.0; 2]
        };
        self.still = Some(StillJob {
            uniforms, camera, body_selector,
            shot: Shot { aside, ..Shot::new(at, &uniforms) },
            step: 0,
            plan: StillPlan { steps: plan.steps.clamp(1, MAX_STILL_STEPS), ..plan },
        });
        self.continue_still()
    }

    /// Draws the next part of the still begun, if any.
    pub fn continue_still(&mut self) -> RendererResult<bool> {
        let Some(mut job) = self.still.take() else { return Ok(false) };
        let Some(output) = self.output.as_ref() else { return Ok(false) };
        let (scene_extent, steps) = (output.scene_extent, job.plan.steps);
        let area = job.shot.viewport(output.viewport, output.extent);
        let last = job.step + 1 == steps;
        let strips = (steps - 1).max(1);
        page::time_begin(if last { Timed::LastStillPart } else { Timed::StillPart });
        if job.step < strips {
            let picture = Picture::new(self, &job.uniforms, job.body_selector, &job.camera, area);
            picture.draw_scene(self, Some((scene_strip(scene_extent, job.step, strips), job.step == 0)));
        }
        if last {
            self.draw_glare();
            self.draw_camera(&job.uniforms, job.body_selector, &job.camera, area, Some(job.shot));
        }
        page::time_end();
        if last {
            page::fence();
        } else {
            job.step += 1;
            self.still = Some(job);
        }
        Ok(true)
    }

    /// The output whose still has parts left to draw, and how many.
    pub fn still_in_progress(&self) -> Option<(u32, u32)> {
        Some((self.output.as_ref()?.id, self.still.as_ref().map(|job| job.plan.steps - job.step)?))
    }

    /// The GPU is done with the last picture.
    pub fn picture_finished(&self, output_id: u32) -> bool {
        self.output(output_id).is_some() && page::fence_passed()
    }

    /// Gives up a still begun and not finished.
    pub fn close_still(&mut self) -> RendererResult<()> {
        self.still = None;
        Ok(())
    }

    /// The scene changed: no frame may be made from the stills drawn so far.
    pub fn forget_stills(&mut self, output_id: u32) -> RendererResult<()> {
        self.still = None;
        if let Some(output) = self.output_mut(output_id) {
            output.held.forget();
        }
        Ok(())
    }

    /// The last moment there is a still for.
    pub fn last_still(&self, output_id: u32) -> Option<f64> {
        self.output(output_id)?.held.span().map(|(_, last)| last)
    }

    /// A further still would not replace one that `at` or later needs.
    pub fn still_has_room(&self, output_id: u32, at: f64) -> bool {
        self.output(output_id).is_some_and(|output| output.held.has_room(at))
    }

    /// Shows what `shot` sees, made from the stills.
    pub fn show(&mut self, output_id: u32, shot: &Shot, past: f64) -> RendererResult<Shown> {
        let Some(output) = self.output_mut(output_id) else { return Ok(Shown::Skipped) };
        let Some(around) = output.held.around(shot.at, past) else { return Ok(Shown::NoStill) };
        let [Some(a), Some(b), Some(c)] = around.stills.map(|i| output.held.0[i].shot) else { return Ok(Shown::NoStill) };
        let finish = Finish { encoded: true, step: 1.0 / 255.0, grain: output.still_grain };
        let mut frame = BetweenFrame::new(shot, [&a, &b, &c], around.share, output.viewport, output.extent, finish,
            (output.show_clock % 4096) as f32);
        // The page counts its rows from the bottom.
        frame.rays[1] += output.extent.height as f32 * frame.rays[3];
        frame.rays[3] = -frame.rays[3];
        page::time_begin(Timed::Between);
        page::begin(SCREEN, size(output.extent), false);
        page::block(Block::Between, &frame);
        for (unit, still) in around.stills.into_iter().enumerate() {
            output.stills[still].0.bind(unit as u32);
        }
        page::draw(Program::Between, Blend::None, 3);
        page::time_end();
        output.show_clock = output.show_clock.wrapping_add(1);
        Ok(Shown::Yes)
    }

    pub fn needs_whole_frame(&self) -> bool {
        // (Until the maps are here every frame may be sharper than the last.)
        !self.started
    }

    /// Jump cuts re-meter instead of easing.
    pub fn snap_exposure(&mut self) {
        self.exposure.cut();
    }

    pub fn steer_exposure(&mut self) {
        self.exposure.steer();
    }

    pub fn exposure_ev(&self) -> f32 {
        if self.current_body == Body::Earth { unreal_preexposure().log2() } else { self.exposure.ev }
    }

    pub fn night_ev(&self) -> f32 {
        if self.current_body == Body::Earth { ExposureController::NIGHT_SERIES_EV } else { self.exposure.night_ev }
    }

    fn globe_maps(&self, body: Option<Body>) -> [Option<&Texture>; 2] {
        body.and_then(|body| self.globes.iter().find(|maps| maps.body == body))
            .map_or([None; 2], |maps| [usable(&maps.albedo), usable(&maps.relief)])
    }

    /// The scene's pyramid, and the glare worked out from it.
    fn draw_glare(&self) {
        let Some(targets) = self.output.as_ref().map(|output| &output.targets) else { return };
        targets.scene.make_levels();
        for (index, (_, target, extent)) in targets.glare.iter().enumerate() {
            page::begin(target.id(), size(*extent), false);
            page::block(Block::Bloom, &[if index == 0 { 1.0 } else { 0.0 }, targets.levels as f32, 0.0, 0.0]);
            targets.scene.bind(0);
            if index == 0 { self.maps.black.bind(1) } else { targets.glare[0].0.bind(1) };
            page::draw(Program::Bloom, Blend::None, 3);
        }
    }

    /// The camera stage: from the scene's light to the page, or to a still.
    fn draw_camera(&mut self, uniforms: &FrameUniforms, body_selector: f32, camera: &CameraSettings, area: LogicalRect, still: Option<Shot>) {
        let Some(output) = self.output.as_mut() else { return };
        let mut frame = camera.post;
        frame.projection = [uniforms.tan_half_fov_x, uniforms.tan_half_fov_y, uniforms.focus_x, uniforms.focus_y];
        frame.canvas = [uniforms.canvas.x, uniforms.canvas.y, uniforms.canvas.width, uniforms.canvas.height];
        frame.viewport = [area.x, area.y, area.width, area.height];
        let earth = body_selector < 0.5;
        let program = if let Some(shot) = still {
            // Resampled and blended before it is shown: kept finer than the
            // display, without the noise that belongs to a frame.
            frame.finish = [1.0, 1.0 / 1023.0, SHARPEN, 0.0];
            output.still_grain = if earth { 0.0 } else { frame.tone[3] };
            frame.tone[3] = 0.0;
            let slot = output.held.next();
            page::begin(output.stills[slot].1.id(), size(output.extent), false);
            output.held.drawn(slot, shot, true);
            if earth { Program::EarthStill } else { Program::WorldStill }
        } else {
            frame.finish = [1.0, 1.0 / 255.0, 0.0, 0.0];
            page::begin(SCREEN, size(output.extent), false);
            if earth { Program::EarthScreen } else { Program::WorldScreen }
        };
        page::block(Block::Camera, &frame);
        output.targets.scene.bind(0);
        output.targets.glare[1].0.bind(1);
        page::draw(program, Blend::None, 3);
    }

    /// Asks what the exposure meter sees of another world. (The Earth's look
    /// has a fixed exposure.)
    fn read_exposure(&mut self, picture: &Picture, uniforms: &FrameUniforms, body_selector: f32, camera: &CameraSettings) {
        let Some(output) = self.output.as_ref().filter(|output| output.metering.is_none() && body_selector > 0.5) else { return };
        let (targets, viewport) = (&output.targets, output.viewport);
        let extent = vk::Extent2D { width: targets.meter_extent.width << METER_FINER, height: targets.meter_extent.height << METER_FINER };
        page::begin(targets.meter_target.id(), size(extent), true);
        if let Some(rect) = picture.earth {
            let mut frame = ShaderFrame::from_uniforms(*uniforms, picture.area, body_selector);
            scale_scene_coordinates(&mut frame, output.extent, extent);
            frame.camera_position_distance[3] = camera.preexposure;
            frame.material_state[1] = night_lane(frame.material_state[1], camera.night_ev, camera.preexposure);
            frame.material_state[2] *= aurora_display_gain(nadir_moonlight(&frame));
            page::block(Block::Frame, &frame);
            self.bind_globe(0, uniforms.drawn_body, 1.0, uniforms);
            page::scissor(scaled_render_scissor(rect, output.extent, extent));
            page::draw(Program::Meter, Blend::None, 3);
        }
        targets.meter.make_levels();
        page::ask_pixels(&targets.meter_read, size(targets.meter_extent));
        let distance = uniforms.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt() / REFERENCE_SURFACE_RADIUS;
        let reading = (camera.preexposure, moon_meter(uniforms, viewport, false), 0.02 - 0.019 * smoothstep(12.0, 30.0, distance));
        if let Some(output) = self.output.as_mut() {
            output.metering = Some(reading);
        }
    }

    /// The bodies' block and points for a draw: of the drawn world (slot 0)
    /// or a globe beside it, whose scale is `units`.
    fn write_bodies(&self, slot: usize, look: DrawnBody, units: f32, uniforms: &FrameUniforms) {
        let count = (uniforms.body_point_count as usize).min(MAX_BODY_POINTS);
        let mut points = uniforms.body_points;
        points[..count].iter_mut().for_each(|point| point.sun_direction[3] *= units);
        if count > 0 {
            self.points[slot].put(0, [0, 0, 0], [3, count as u32], &points[..count]);
        }
        // Which maps are here only the renderer knows.
        let [albedo, relief] = self.globe_maps(self.shown[slot]);
        let mut drawn = look;
        drawn.look[0] = f32::from(u8::from(albedo.is_some()));
        drawn.look[3] = f32::from(u8::from(relief.is_some()));
        page::block(Block::Bodies, &Bodies { count: [count as u32, 0, 0, 0], drawn });
    }

    /// What `Program::Globe` reads.
    fn bind_globe(&self, slot: usize, look: DrawnBody, units: f32, uniforms: &FrameUniforms) {
        self.write_bodies(slot, look, units, uniforms);
        let [albedo, relief] = self.globe_maps(self.shown[slot]);
        self.points[slot].bind(0);
        albedo.unwrap_or(&self.maps.black).bind(1);
        relief.unwrap_or(&self.maps.black).bind(2);
        usable(&self.maps.rings).unwrap_or(&self.maps.black).bind(3);
    }
}

/// A globe beside the drawn world, ready to draw.
struct GlobeDraw {
    slot: usize,
    look: DrawnBody,
    units: f32,
    in_front: bool,
    frame: ShaderFrame,
    scissor: vk::Rect2D,
}

/// One picture of the scene, worked out for its size and place.
struct Picture {
    uniforms: FrameUniforms,
    area: LogicalRect,
    extent: vk::Extent2D,
    scene_extent: vk::Extent2D,
    body_selector: f32,
    frame: ShaderFrame,
    stars: StarFrame,
    aurora: bool,
    /// Where the drawn world and its air can be, in the output's pixels.
    earth: Option<vk::Rect2D>,
    globes: Vec<GlobeDraw>,
}

impl Picture {
    fn new(renderer: &Renderer, uniforms: &FrameUniforms, body_selector: f32, camera: &CameraSettings, area: LogicalRect) -> Self {
        let (extent, scene_extent) = renderer.output.as_ref().map_or_else(Default::default, |output| (output.extent, output.scene_extent));
        let earth = body_selector < 1.0;
        let mut frame = ShaderFrame::from_uniforms(*uniforms, area, body_selector);
        scale_scene_coordinates(&mut frame, extent, scene_extent);
        frame.camera_position_distance[3] = camera.preexposure;
        frame.material_state[1] = if earth {
            moonlight_share(uniforms) as f32
        } else {
            night_lane(frame.material_state[1], camera.night_ev, camera.preexposure)
        };
        let aurora = earth && aurora_in_view(uniforms.camera_position, [frame.sun_direction[0], frame.sun_direction[1], frame.sun_direction[2]]);
        if aurora {
            frame.material_state[0] += AURORA_DRAWN;
        }
        // The aurora rides on the night gain; it keeps its display brightness.
        frame.material_state[2] *= aurora_display_gain(nadir_moonlight(&frame)) * aurora_night_compensation(camera.night_ev, camera.preexposure);
        let globes = uniforms.globes_by_distance().into_iter().filter_map(|(slot, globe)| {
            let seen = globe.uniforms(uniforms);
            let scissor = body_scissor(&seen, area, extent, globe.id)?;
            let mut frame = ShaderFrame::from_uniforms(seen, area, globe.id);
            scale_scene_coordinates(&mut frame, extent, scene_extent);
            frame.camera_position_distance[3] = camera.preexposure;
            Some(GlobeDraw {
                slot: 1 + slot,
                look: globe.look,
                units: globe.units,
                in_front: globe.in_front,
                frame,
                scissor: scaled_render_scissor(scissor, extent, scene_extent),
            })
        }).collect();
        Self {
            uniforms: *uniforms,
            area,
            extent,
            scene_extent,
            body_selector,
            stars: StarFrame::from_uniforms(*uniforms, area, extent.width, scene_extent.width, body_selector, camera.preexposure),
            frame,
            aurora,
            earth: body_scissor(uniforms, area, extent, body_selector),
            globes,
        }
    }

    /// Draws the scene's light: all of it, or one strip (and whether it is
    /// the first).
    fn draw_scene(&self, renderer: &Renderer, strip: Option<(vk::Rect2D, bool)>) {
        let Some(targets) = renderer.output.as_ref().map(|output| &output.targets) else { return };
        let maps = &renderer.maps;
        let (strip, first) = strip.unwrap_or((whole(self.scene_extent), true));
        let earth = self.earth.map(|rect| scaled_render_scissor(rect, self.extent, self.scene_extent));

        // Its aurora has a small pass of its own, with the neighbours the
        // Earth pass reads between; drawn with the first strip, for all.
        if let (true, true, Some(rect)) = (self.aurora, first, earth) {
            page::begin(targets.aurora_target.id(), size(targets.aurora_extent), false);
            page::block(Block::Frame, &self.frame);
            let wide = vk::Rect2D {
                offset: vk::Offset2D { x: rect.offset.x - 2, y: rect.offset.y - 2 },
                extent: vk::Extent2D { width: rect.extent.width + 4, height: rect.extent.height + 4 },
            };
            page::scissor(scaled_render_scissor(wide, self.scene_extent, targets.aurora_extent));
            page::draw(Program::Aurora, Blend::None, 3);
        }

        let covered = self.body_selector < 0.5 && earth.is_some() && earth_covers_viewport(&self.uniforms, self.area);
        page::begin(targets.scene_target.id(), size(self.scene_extent), first && covered);
        page::block(Block::Frame, &self.frame);
        page::scissor(strip);
        if !covered {
            renderer.write_bodies(0, self.uniforms.drawn_body, 1.0, &self.uniforms);
            maps.stars.bind(0);
            usable(&renderer.moon[0]).unwrap_or(&maps.moon).bind(1);
            usable(&renderer.moon[1]).unwrap_or(&maps.flat).bind(2);
            usable(&renderer.moon[2]).unwrap_or(&maps.black).bind(3);
            renderer.points[0].bind(4);
            page::draw(Program::Sky, Blend::None, 3);
            if maps.star_count > 0 && self.stars.params[2] > 0.0 {
                page::block(Block::Stars, &self.stars);
                maps.star_catalogue.bind(0);
                page::draw(Program::Stars, Blend::Add, 6 * maps.star_count);
            }
        }
        // The other globes, the far ones first: each over what is behind it.
        self.draw_globes(renderer, strip, false);
        if let Some(rect) = earth.and_then(|rect| intersection(rect, strip)) {
            page::block(Block::Frame, &self.frame);
            page::scissor(rect);
            if self.body_selector < 1.0 {
                self.bind_earth(renderer, targets);
                page::draw(Program::Earth, Blend::Over, 3);
            } else {
                renderer.bind_globe(0, self.uniforms.drawn_body, 1.0, &self.uniforms);
                page::draw(Program::Globe, Blend::Over, 3);
            }
        }
        self.draw_globes(renderer, strip, true);
    }

    fn draw_globes(&self, renderer: &Renderer, strip: vk::Rect2D, in_front: bool) {
        for globe in self.globes.iter().filter(|globe| globe.in_front == in_front) {
            let Some(rect) = intersection(globe.scissor, strip) else { continue };
            page::block(Block::Frame, &globe.frame);
            renderer.bind_globe(globe.slot, globe.look, globe.units, &self.uniforms);
            page::scissor(rect);
            page::draw(Program::Globe, Blend::Over, 3);
        }
    }

    /// The sixteen textures of `Program::Earth` (gl.js PROGRAMS has them in
    /// this order).
    fn bind_earth(&self, renderer: &Renderer, targets: &Targets) {
        let (maps, Some(tiles)) = (&renderer.maps, renderer.tiles.as_ref()) else { return };
        tiles.write_params();
        let [pages, day, relief, night, clouds] = tiles.textures();
        let [front, behind] = if self.aurora { [&targets.aurora[0], &targets.aurora[1]] } else { [&maps.black; 2] };
        [&maps.sky_tables, &maps.day, pages, day, &maps.relief, relief, &maps.cloud_detail, &maps.cloud_masks, &maps.clouds, night, &maps.night,
            &maps.lamps, clouds, usable(&maps.snow).unwrap_or(&maps.black), front, behind].into_iter().enumerate().for_each(|(unit, texture)| texture.bind(unit as u32));
    }
}
