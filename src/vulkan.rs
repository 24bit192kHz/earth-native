use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::CString,
    io::Cursor,
    mem::size_of,
    ptr,
    time::{Duration, Instant},
};

use ash::{util::read_spv, vk, Device, Entry, Instance};

use crate::{
    asset_bundle::{RenderQuality, ValidatedBundle},
    camera::SCENE_EARTH_RADIUS,
    day_color::{
        load_optional_cloud_previews, load_optional_day_color_hemispheres,
        load_optional_desert_cloud_mask, load_optional_night_emission,
        load_optional_moon_preview, load_optional_planet_previews, load_optional_saturn_ring_preview,
        load_optional_tiling_noise, CloudPreviews,
        DayColorHemispheres, DesertCloudMaskPreview, HeightPreview, MoonPreview,
        BlockFormat, NightEmissionPreview, PlanetPreviews, PreviewTexture, RingPreview, SurfaceNormalHemispheres, TilingNoisePreview,
    },
    debug_capture::{self, PixelOrder},
    earthvt::{
        LayerDescriptor, PixelFormat, TextureChannel, TileKey, TileRequest, PADDED_TILE_SIZE,
        LAYER_FLAG_CLAMP_Y, LAYER_FLAG_SRGB, LAYER_FLAG_WRAP_X,
    },
    vt_feedback::{Feedback, OutputDescriptor},
    vt_streamer::{StreamError, StreamKind, UploadJob, VirtualTextureStreamer},
    star_panorama::{
        load_optional_star_panorama, StarPanorama, StarPanoramaFormat, StarPanoramaMip,
    },
};

mod arrival;
mod between;
mod cloud_layer;
mod post;
mod body_points;
pub use between::Shot;
pub use body_points::{BodyPoint, DrawnBody, Globe, MAX_BODY_POINTS, MAX_GLOBES};
use body_points::{BodyPointsBuffer, BodyPointsShared};
mod shader_stats;
mod unreal_vt;

use cloud_layer::{CloudLayer, CloudLayerShared, AURORA_FORMATS, CLOUD_BAKE_FORMAT, CLOUD_LAYER_FORMATS};
use between::{BetweenPipeline, Stills};
use post::{HdrTarget, PostFrame, PostPipeline, HDR_FORMAT};
use unreal_vt::UnrealCloudVt;
use crate::unreal_cloud_vt::{collect_unreal_cloud_tiles, UnrealCloudStreamer, UNREAL_UPLOAD_BATCH};

pub type RendererResult<T> = Result<T, Box<dyn std::error::Error>>;

/// The Vulkan result behind `error` (or any error in its source chain).
/// Vulkan calls propagate with `?`, which boxes the `vk::Result` itself.
fn vk_result(error: &(dyn std::error::Error + 'static)) -> Option<vk::Result> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(&result) = error.downcast_ref::<vk::Result>() {
            return Some(result);
        }
        current = error.source();
    }
    None
}

/// Runs its cleanup when dropped unless `disarm`ed: releases a partially
/// built Vulkan object on every early return of a constructor.
struct OnError<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnError<F> {
    fn new(cleanup: F) -> Self {
        Self(Some(cleanup))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for OnError<F> {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

fn is_device_lost(error: &(dyn std::error::Error + 'static)) -> bool {
    vk_result(error) == Some(vk::Result::ERROR_DEVICE_LOST)
}

/// The Vulkan result of a render error the process cannot recover from: a
/// lost device invalidates every Vulkan object, and a lost surface needs the
/// window-system side recreated. Retrying would leave a frozen background
/// forever, so the caller exits non-zero and the service manager (or the
/// autostart wrapper) starts a fresh renderer.
pub fn unrecoverable_render_error(error: &(dyn std::error::Error + 'static)) -> Option<vk::Result> {
    vk_result(error).filter(|result| {
        matches!(*result, vk::Result::ERROR_DEVICE_LOST | vk::Result::ERROR_SURFACE_LOST_KHR)
    })
}

// The reference actor's bounds are wider than its visible Earth shell. These
// normalized radii are calibrated against the 5.5x main capture on the active
// 4520x2560 desktop: the surface projects to about 1398 pixels and the
// surface remains calibrated while atmosphere height uses physical units.
const REFERENCE_SURFACE_RADIUS: f32 = SCENE_EARTH_RADIUS;
// Physical 100 km atmosphere in the same units as the visible Earth.
const REFERENCE_ATMOSPHERE_RADIUS: f32 = crate::atmosphere::normalized_top_radius(SCENE_EARTH_RADIUS);
const REFERENCE_GLOW_RADIUS: f32 = REFERENCE_ATMOSPHERE_RADIUS;
// NASA A-ring outer edge, conservatively bounded for any axial orientation.
const REFERENCE_RING_RADIUS: f32 = SCENE_EARTH_RADIUS * (140_600.0 / 60_268.0) + 0.002;
// Unreal's raw export preserves its native BGRA8 byte order. This sRGB format
// interprets those bytes directly and returns linear RGB from texture().
const STAR_PANORAMA_FORMAT: vk::Format = vk::Format::B8G8R8A8_SRGB;
const STAR_PANORAMA_BC1_FORMAT: vk::Format = vk::Format::BC1_RGB_SRGB_BLOCK;
const LINEAR_PREVIEW_FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;
/// tools/lamp-map-bake output (assets/lamp-mix.bgra).
const LAMP_MIX_WIDTH: u32 = 512;
const LAMP_MIX_HEIGHT: u32 = 256;
// Offline block-compressed NASA previews (see NativeRenderer/bcn.py).
const PREVIEW_BC3_SRGB_FORMAT: vk::Format = vk::Format::BC3_SRGB_BLOCK;
const PREVIEW_BC3_LINEAR_FORMAT: vk::Format = vk::Format::BC3_UNORM_BLOCK;
const PREVIEW_BC4_FORMAT: vk::Format = vk::Format::BC4_UNORM_BLOCK;
const PREVIEW_BC5_FORMAT: vk::Format = vk::Format::BC5_UNORM_BLOCK;
/// Atmosphere lookup tables (sky.rs). Linear filtering, sampling and transfer
/// of this format are mandatory in Vulkan, so no feature query is needed.
const SKY_LUT_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

fn is_block_compressed(format: vk::Format) -> bool {
    matches!(
        format,
        STAR_PANORAMA_BC1_FORMAT | PREVIEW_BC3_SRGB_FORMAT | PREVIEW_BC3_LINEAR_FORMAT | PREVIEW_BC4_FORMAT
    )
}
const VT_ATLAS_FORMAT: vk::Format = vk::Format::BC7_SRGB_BLOCK;
const VT_PAGE_TABLE_FORMAT: vk::Format = vk::Format::R32_UINT;
const VT_ENV: &str = "EARTH_NATIVE_EARTHVT";
const VT_BUDGET_ENV: &str = "EARTH_NATIVE_EARTHVT_BUDGET_MB";
/// Atlas budgets. A view needs ~70-100 day tiles and ~20-60 static tiles
/// (about one texel per pixel over 3440x1440 + 2560x1080); the budgets hold
/// several times that as cache, and batched streaming refills the rest in a
/// few frames. Native A/B captures and live ISS motion validate the smaller
/// budgets; environment overrides still support larger desktops.
// 40 MB: the 0.3 km day texture (2026-11-06) fills up to 26 MB in a 70-degree
// ISS view at 3440x1440 (the 0.6 km one 16 MB), so 24 MB ran full; 40 keeps
// headroom for ISS motion for ~32 MiB more video memory than 24.
const VT_DEFAULT_BUDGET_MB: u32 = 40;
/// Pixels coarser than this (km at the clouds) never take the cloud volume
/// (shaders/cloud_volume.glsl VOLUME_FAR_KM): without one in view no bake.
const CLOUD_VOLUME_FAR_KM: f32 = 0.13;
// 48 MB (345 tiles of 139 KB): a zoomed night view over a dense lamp field
// on both monitors wanted 296 tiles, past the 172 of 24 MB.
const STATIC_VT_DEFAULT_BUDGET_MB: u64 = 48;
const STATIC_VT_ENV: &str = "EARTH_NATIVE_STATIC_VT";
const STATIC_VT_BUDGET_ENV: &str = "EARTH_NATIVE_STATIC_VT_BUDGET_MB";
const VT_ATLAS_SIZE: u32 = PADDED_TILE_SIZE;
const DEBUG_CAPTURE_INTERVAL: Duration = Duration::from_secs(1);
// GPU frame timing: five timestamp queries per output (frame top, after the
// cloud pre-pass, after the star draw, after the Earth draw and its meter,
// after the camera stage), addressed by output id in a shared pool.
/// Frame top, then after the cloud pre-pass, the stars, the Earth and the
/// camera stage.
const SCENE_QUERIES: u32 = 5;
/// A still is drawn in at most this many submissions, each timed for itself;
/// the last two queries time a frame shown between stills.
const MAX_STILL_STEPS: u32 = 9;
const TIMESTAMP_QUERIES_PER_OUTPUT: u32 = SCENE_QUERIES * MAX_STILL_STEPS + 2;
const TIMESTAMP_OUTPUT_SLOTS: u32 = 32;
/// GPU timing is a diagnostics side channel for the status line, sampled once
/// every so many frames of an output; every one of them when the renderer runs
/// as a benchmark, where a value from many frames ago misleads.
fn timestamp_sample_every() -> u32 {
    if crate::wayland::continuous_rendering() { 1 } else { 30 }
}

/// Free list of the timestamp pool's per-output slots. Output ids are
/// Wayland global names, which keep growing across hotplugs, so
/// `id % TIMESTAMP_OUTPUT_SLOTS` let two live outputs share (and corrupt)
/// one slot; a slot now belongs to one output until it is destroyed.
#[derive(Debug)]
struct TimestampSlots {
    free: Vec<u32>,
}

impl TimestampSlots {
    fn new() -> Self {
        Self { free: (0..TIMESTAMP_OUTPUT_SLOTS).rev().collect() }
    }

    /// The first query index of a free slot.
    fn acquire(&mut self) -> Option<u32> {
        self.free.pop().map(|slot| slot * TIMESTAMP_QUERIES_PER_OUTPUT)
    }

    fn release(&mut self, query_base: u32) {
        let slot = query_base / TIMESTAMP_QUERIES_PER_OUTPUT;
        if slot < TIMESTAMP_OUTPUT_SLOTS && !self.free.contains(&slot) {
            self.free.push(slot);
        }
    }
}
const _: () = assert!(REFERENCE_SURFACE_RADIUS > 0.0);
const _: () = assert!(REFERENCE_SURFACE_RADIUS < REFERENCE_ATMOSPHERE_RADIUS);

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct LogicalRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl LogicalRect {
    pub fn is_valid(self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct FrameUniforms {
    pub unix_seconds: i64,
    pub nasa_materials: bool,
    /// NASA Blue Marble cloud map in place of the authored procedural layers.
    pub nasa_clouds: bool,
    pub weather_valid_unix_utc: i64,
    pub aurora_valid_unix_utc: i64,
    /// Observed (GMGSI) clouds are bound at 12 and current.
    pub live_clouds: bool,
    /// Binding 12 also carries the live GEFS-Aerosols optical depth (B, A).
    pub live_aerosol: bool,
    /// Binding 12 also carries OSI SAF sea-ice concentration (G).
    pub live_sea_ice: bool,
    /// Binding 6 carries the observed clouds' properties (top height,
    /// thickness, ice share; `<clouds>-props.bgra` beside binding 12's file).
    pub live_cloud_props: bool,
    /// The night lights are log2 VIIRS-like radiance (tools/night-viirs-bake),
    /// not the sRGB-coded Black Marble product.
    pub night_log_radiance: bool,
    /// Binding 5 carries the observed sub-8 km cloud structure
    /// (`<clouds>-detail.bc4`, pipeline/cloud_detail.py).
    pub live_cloud_detail: bool,
    /// Binding 14 carries today's snow on land and lake/sea ice (NOAA IMS
    /// 1 km; `<clouds>-snow.bgra`, pipeline/snow_cover.py).
    pub live_snow: bool,
    /// Standalone IncredibleEarth80K max-realism look (bindings 5 & 6 carry
    /// `unreal-clouds.bc4` and `unreal-aux.bgra`; independent of live weather).
    pub live_cloud_unreal: bool,
    /// Dedicated 2D BC4 virtual-texture tile cache for 32K/16K `unreal-clouds.bc4`
    /// is active in set 1 bindings 8 & 9 (clouds_ba holds the 8K mip 2..12 tail).
    pub live_cloud_unreal_vt: bool,
    pub camera_position: [f32; 3],
    pub camera_distance: f32,
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub canvas: LogicalRect,
    pub sun_direction: [f32; 3],
    pub moon_direction: [f32; 3],
    /// From the camera to the Moon's centre in the (mirrored) scene, where
    /// the camera's place is known from the Moon: from an orbit of it the
    /// difference of two places 60 Earth radii out shook by 30 m.
    pub to_moon: Option<[f32; 3]>,
    pub sun_distance_earth_radii: f32,
    pub moon_distance_earth_radii: f32,
    pub sun_radius_earth_radii: f32,
    pub moon_radius_earth_radii: f32,
    pub moon_world_to_body: [[f32; 3]; 3],
    pub greenwich_sidereal_radians: f32,
    pub moon_illuminated_fraction: f32,
    pub moon_phase_angle_radians: f32,
    // Seconds since midnight UTC (mod 86400), driving aurora curtain drift and
    // lightning flash timing. f32 precision at 86400 is ~8 ms, plenty.
    pub time_of_day_seconds: f32,
    pub tan_half_fov_x: f32,
    pub tan_half_fov_y: f32,
    pub focus_x: f32,
    pub focus_y: f32,
    /// Row-major J2000 -> world rotation (precession, nutation, sidereal).
    pub star_eqj_to_world: [[f32; 3]; 3],
    /// Earth's barycentric velocity / c in J2000, for annual aberration.
    pub star_aberration: [f32; 3],
    /// Bodies seen but not drawn by the body pass (body_points.rs).
    #[serde(serialize_with = "serialize_body_points")]
    pub body_points: [BodyPoint; MAX_BODY_POINTS],
    pub body_point_count: u32,
    /// The drawn body's parameters for earth.frag's generic path (ids >= 9).
    pub drawn_body: DrawnBody,
    /// The other globes near enough to show their maps (body_points.rs).
    pub globes: [Globe; MAX_GLOBES],
}

fn serialize_body_points<S: serde::Serializer>(points: &[BodyPoint; MAX_BODY_POINTS], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(points.iter())
}

fn clouds_env_disabled() -> bool {
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| std::env::var_os("EARTH_NATIVE_NO_CLOUDS").is_some())
}

impl Default for FrameUniforms {
    fn default() -> Self {
        Self {
            unix_seconds: 946728000,
            nasa_materials: false,
            nasa_clouds: false,
            weather_valid_unix_utc: 0,
            aurora_valid_unix_utc: 0,
            live_clouds: false,
            live_aerosol: false,
            live_sea_ice: false,
            live_cloud_props: false,
            live_snow: false,
            live_cloud_unreal: false,
            live_cloud_unreal_vt: false,
            night_log_radiance: false,
            live_cloud_detail: false,
            camera_position: [-5.5, 0.0, 0.0],
            camera_distance: 5.5,
            forward: [1.0, 0.0, 0.0],
            right: [0.0, 1.0, 0.0],
            up: [0.0, 0.0, 1.0],
            canvas: LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            sun_direction: [1.0, 0.0, 0.0],
            moon_direction: [-1.0, 0.0, 0.0],
            to_moon: None,
            sun_distance_earth_radii: 23_455.0,
            moon_distance_earth_radii: 60.27,
            sun_radius_earth_radii: 109.076,
            moon_radius_earth_radii: 0.272507,
            moon_world_to_body: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            greenwich_sidereal_radians: 0.0,
            moon_illuminated_fraction: 0.5,
            moon_phase_angle_radians: std::f32::consts::FRAC_PI_2,
            time_of_day_seconds: 0.0,
            tan_half_fov_x: 0.262_3,
            tan_half_fov_y: 0.262_3,
            focus_x: 0.5,
            focus_y: 0.5,
            star_eqj_to_world: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            star_aberration: [0.0; 3],
            body_points: [BodyPoint::default(); MAX_BODY_POINTS],
            body_point_count: 0,
            drawn_body: DrawnBody::default(),
            globes: [Globe::default(); MAX_GLOBES],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderFrame {
    camera_position_distance: [f32; 4],
    camera_forward: [f32; 4],
    camera_right: [f32; 4],
    camera_up: [f32; 4],
    viewport_rect: [f32; 4],
    canvas_rect: [f32; 4],
    sun_direction: [f32; 4],
    projection_tangents: [f32; 4],
    celestial_distances: [f32; 4],
    moon_body_x: [f32; 4],
    moon_body_y: [f32; 4],
    moon_body_z: [f32; 4],
    celestial_state: [f32; 4],
    // Precomputed per-frame celestial geometry, in scene space. The star pass
    // previously recomputed these camera-relative directions, apparent radii,
    // and the sidereal sin/cos pair per fragment; the padding slots of
    // moon_body_x/y/z carry (sidereal sine, sidereal cosine, sun-gate
    // threshold = cos(sun apparent radius * 40)). Moon-disc smoothstep edges
    // use the otherwise unused celestial_state.x and material_state.w lanes.
    celestial_sun_view: [f32; 4],
    celestial_moon_view: [f32; 4],
    material_state: [f32; 4],
}

/// Push constants of the per-star quads (`stars_points.vert`). The camera
/// basis is expressed in J2000 so the vertex shader only needs dot products.
#[repr(C)]
#[derive(Clone, Copy)]
struct StarFrame {
    view_right: [f32; 4],
    view_up: [f32; 4],
    view_forward: [f32; 4],
    projection_tangents: [f32; 4],
    canvas_rect: [f32; 4],
    viewport_rect: [f32; 4],
    params: [f32; 4],
    observer: [f32; 4],
    /// The Moon from the camera in J2000 and the cosine of its apparent
    /// radius: catalogue stars behind its disc are culled (w = 2: none).
    moon: [f32; 4],
}

/// The sky's daylight gate, as `sky_daylight_gate` in stars_textured.frag:
/// 1 when the Sun is at least 20 degrees below the camera's nadir horizon,
/// 0 from 5 degrees below it. `sun` is the Earth-scene Sun (Y-mirrored, as
/// the sky shader reads it).
fn sky_daylight_gate(camera: [f32; 3], sun: [f32; 3]) -> f32 {
    let dot: f32 = (0..3).map(|i| camera[i] * sun[i]).sum();
    let length = |v: [f32; 3]| v.iter().map(|c| c * c).sum::<f32>().sqrt();
    let cosine = dot / (length(camera) * length(sun)).max(1.0e-12);
    let t = ((cosine + 0.0872) / -0.2548).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `sky_gate` in stars_textured.frag: near the Earth the daylight gate,
/// from 3 to 6 Earth radii out the exposure itself (stars only at a night
/// exposure, EV 6-12 and up), so the sky beside a sunlit Moon is black.
fn sky_gate(camera: [f32; 3], sun: [f32; 3], preexposure: f32) -> f32 {
    let near_earth = sky_daylight_gate(camera, sun);
    let by_exposure = smoothstep(6.0, 12.0, preexposure.max(1.0e-6).log2());
    let distance = camera.iter().map(|c| c * c).sum::<f32>().sqrt() / SCENE_EARTH_RADIUS;
    let away = smoothstep(3.0, 6.0, distance);
    near_earth + (by_exposure - near_earth) * away
}

/// The Moon's centre in the camera's (longitude-mirrored) scene frame and
/// its radius, scene units.
fn moon_scene_sphere(uniforms: &FrameUniforms) -> ([f32; 3], f32) {
    let m = uniforms.moon_direction;
    let length = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt().max(1.0e-6);
    let distance = uniforms.moon_distance_earth_radii.max(1.0) * SCENE_EARTH_RADIUS / length;
    ([m[0] * distance, -m[1] * distance, m[2] * distance], uniforms.moon_radius_earth_radii.max(1.0e-4) * SCENE_EARTH_RADIUS)
}

impl StarFrame {
    fn from_uniforms(uniforms: FrameUniforms, viewport: LogicalRect, physical_width: u32, scene_width: u32, body_selector: f32, preexposure: f32) -> Self {
        // world = M * eqj, so a world-space basis vector b is M^T b in J2000.
        // The scene's vectors are longitude-mirrored (Y negated): unmirror
        // them first. Without that the catalogue was the mirror image of the
        // sky about the Greenwich meridian plane, right only when the view
        // lay near it (Regulus 156.7 degrees from the Sun six hours after
        // their 2026-08-23 conjunction).
        let m = uniforms.star_eqj_to_world;
        let to_eqj = |b: [f32; 3]| -> [f32; 3] {
            let b = [b[0], -b[1], b[2]];
            [0, 1, 2].map(|column| (0..3).map(|row| m[row][column] * b[row]).sum())
        };
        let (right, up, forward) = (to_eqj(uniforms.right), to_eqj(uniforms.up), to_eqj(uniforms.forward));
        let observer = to_eqj(uniforms.camera_position);
        let v = uniforms.star_aberration;
        let years = (uniforms.unix_seconds as f64 - crate::star_catalog::EPOCH_UNIX_SECONDS)
            / crate::star_catalog::SECONDS_PER_JULIAN_YEAR;
        // Away from the Earth the camera's exposure alone gates the sky: a
        // sunlit planet in view is shot fast and the stars beside it are
        // black (Voyager, Cassini, Juno frames); a night exposure shows them.
        let gate = if body_selector == 0.0 && uniforms.live_cloud_unreal {
            0.3
        } else if body_selector == 0.0 {
            sky_gate(uniforms.camera_position, [uniforms.sun_direction[0], -uniforms.sun_direction[1], uniforms.sun_direction[2]], preexposure)
        } else {
            smoothstep(6.0, 12.0, preexposure.max(1.0e-6).log2())
        };
        // The Moon hides the stars behind it (Earth only, as it is drawn).
        let moon = if body_selector == 0.0 {
            let (centre, radius) = moon_scene_sphere(&uniforms);
            let offset = [0, 1, 2].map(|c| centre[c] - uniforms.camera_position[c]);
            let distance = offset.iter().map(|c| c * c).sum::<f32>().sqrt();
            if distance > radius {
                let direction = to_eqj(offset.map(|c| c / distance));
                [direction[0], direction[1], direction[2], (1.0 - (radius / distance).powi(2)).sqrt()]
            } else {
                [0.0, 0.0, 1.0, 2.0]
            }
        } else {
            [0.0, 0.0, 1.0, 2.0]
        };
        Self {
            view_right: [right[0], right[1], right[2], v[0]],
            view_up: [up[0], up[1], up[2], v[1]],
            view_forward: [forward[0], forward[1], forward[2], v[2]],
            projection_tangents: [uniforms.tan_half_fov_x, uniforms.tan_half_fov_y, uniforms.focus_x, uniforms.focus_y],
            canvas_rect: [uniforms.canvas.x, uniforms.canvas.y, uniforms.canvas.width, uniforms.canvas.height],
            viewport_rect: [viewport.x, viewport.y, viewport.width, viewport.height],
            params: [years as f32, physical_width as f32 / viewport.width.max(1.0), gate,
                physical_width as f32 / scene_width.max(1) as f32],
            // w: the Earth's air bends the starlight (refraction.glsl).
            observer: [observer[0], observer[1], observer[2], if body_selector == 0.0 { 1.0 } else { 0.0 }],
            moon,
        }
    }
}

impl ShaderFrame {
    fn from_uniforms(uniforms: FrameUniforms, viewport: LogicalRect, body_selector: f32) -> Self {
        // Camera-relative celestial geometry, mirroring the star shader's old
        // per-fragment derivation: scene position = earth-fixed direction *
        // distance * SCENE_EARTH_RADIUS, then direction/apparent radius as
        // seen from the camera. Computed once per frame here instead of once
        // per fragment on both outputs.
        fn normalize3(vector: [f32; 3]) -> [f32; 3] {
            let length = vector
                .iter()
                .map(|component| component * component)
                .sum::<f32>()
                .sqrt()
                .max(1.0e-5);
            [vector[0] / length, vector[1] / length, vector[2] / length]
        }
        fn camera_view(
            earth_direction: [f32; 3],
            distance_earth_radii: f32,
            radius_earth_radii: f32,
            camera_position: [f32; 3],
            scene_units_per_earth_radius: f32,
        ) -> ([f32; 3], f32, f32) {
            let from_earth = normalize3(earth_direction);
            let distance = distance_earth_radii.max(1.0);
            let position = [
                from_earth[0] * distance * scene_units_per_earth_radius,
                from_earth[1] * distance * scene_units_per_earth_radius,
                from_earth[2] * distance * scene_units_per_earth_radius,
            ];
            let camera_to_body = [
                position[0] - camera_position[0],
                position[1] - camera_position[1],
                position[2] - camera_position[2],
            ];
            let camera_distance = camera_to_body
                .iter()
                .map(|component| component * component)
                .sum::<f32>()
                .sqrt()
                .max(1.0e-5);
            let direction = [
                camera_to_body[0] / camera_distance,
                camera_to_body[1] / camera_distance,
                camera_to_body[2] / camera_distance,
            ];
            let angular_radius = (radius_earth_radii * scene_units_per_earth_radius / camera_distance)
                .clamp(0.0, 0.999999)
                .asin();
            (direction, angular_radius, camera_distance)
        }
        // SM_SphereLow UV0 increases U westward, so the Earth day map is a
        // longitude mirror of ECEF. Lighting, the sky disc, and the Moon all
        // use this Y-mirrored vector so the terminator and the Sun stay on
        // the same side of the globe. Other bodies keep the un-mirrored
        // Earth-fixed direction from `body_sun_vector`.
        // Every body's scene is the longitude-mirrored Earth-fixed frame
        // (Y negated), the frame the camera's right = up x forward is
        // screen-right in. Until 2026-11-08 the other planets used the
        // unmirrored frame, which drew them (and their stars) mirrored.
        let (sun_direction, moon_direction) = (
            mirror_earth_texture_longitude(uniforms.sun_direction),
            mirror_earth_texture_longitude(uniforms.moon_direction),
        );
        let body = crate::body::Body::from_index(body_selector as usize).unwrap_or_default();
        let scene_units_per_earth_radius = SCENE_EARTH_RADIUS
            * (crate::astronomy::EARTH_EQUATORIAL_RADIUS_KM / body.equatorial_radius_km()) as f32;
        let mut world_to_body = uniforms.moon_world_to_body;
        // The body frame (the Moon's for the Earth, the planet's otherwise)
        // reads the mirrored scene Y axis.
        for row in &mut world_to_body { row[1] = -row[1]; }
        let (sun_direction_from_camera, sun_angular_radius, _sun_camera_distance) = camera_view(
            sun_direction,
            uniforms.sun_distance_earth_radii,
            uniforms.sun_radius_earth_radii,
            uniforms.camera_position,
            scene_units_per_earth_radius,
        );
        let (moon_direction_from_camera, moon_angular_radius, _moon_camera_distance) =
            camera_view(
                moon_direction,
                uniforms.moon_distance_earth_radii,
                uniforms.moon_radius_earth_radii,
                uniforms.camera_position,
                scene_units_per_earth_radius,
            );
        let (moon_direction_from_camera, moon_angular_radius) = uniforms.to_moon.map_or((moon_direction_from_camera, moon_angular_radius), |to_moon| {
            let distance = to_moon.iter().map(|c| c * c).sum::<f32>().sqrt().max(1.0e-6);
            let radius = uniforms.moon_radius_earth_radii * scene_units_per_earth_radius;
            (to_moon.map(|c| c / distance), (radius / distance).clamp(0.0, 0.999999).asin())
        });
        // Panorama (J2000) orientation: world = M * eqj with M ~ Rz(-angle),
        // so this is sidereal time plus precession in right ascension (the
        // remaining <= 0.15 degree of precession in declination is invisible
        // in the diffuse Milky Way; catalogue stars use the full matrix).
        let m = uniforms.star_eqj_to_world;
        let panorama_angle = m[0][1].atan2(m[0][0]);
        let sidereal_sine = panorama_angle.sin();
        let sidereal_cosine = panorama_angle.cos();
        // Widest corona layer decays over 35 apparent radii; gate the whole
        // stack a little past that. Coherent across the frame, so the branch
        // costs nothing when the Sun is out of view.
        let sun_glow_threshold = (sun_angular_radius * 40.0).cos();
        let moon_disc_edge = moon_angular_radius * 0.05;
        let moon_disc_lo = (moon_angular_radius + moon_disc_edge).cos();
        let moon_disc_hi = (moon_angular_radius - moon_disc_edge).max(0.0).cos();
        Self {
            camera_position_distance: [
                uniforms.camera_position[0],
                uniforms.camera_position[1],
                uniforms.camera_position[2],
                uniforms.camera_distance,
            ],
            // x: 0 authored, 1 NASA surface, 2 NASA surface + NASA cloud map;
            // +4 when observed live clouds are bound (binding 12), +8 when
            // that texture also carries aerosol optical depth, +16 sea ice,
            // +32 clouds off (EARTH_NATIVE_NO_CLOUDS, texture review), +64
            // cloud properties at binding 6, +128 observed cloud structure at
            // binding 5, +256 snow and lake ice at binding 14.
            material_state: [(u32::from(uniforms.nasa_materials) + u32::from(uniforms.nasa_clouds)
                + 4 * u32::from(uniforms.live_clouds)
                + 8 * u32::from(uniforms.live_clouds && uniforms.live_aerosol)
                + 16 * u32::from(uniforms.live_clouds && uniforms.live_sea_ice)
                + 32 * u32::from(clouds_env_disabled())
                + 64 * u32::from(uniforms.live_clouds && uniforms.live_cloud_props)
                + 128 * u32::from(uniforms.live_clouds && uniforms.live_cloud_detail)
                + 256 * u32::from((uniforms.live_clouds || uniforms.live_cloud_unreal) && uniforms.live_snow)
                + 1024 * u32::from(uniforms.live_cloud_unreal)
                + 2048 * u32::from(uniforms.live_cloud_unreal_vt)) as f32,
                u32::from(uniforms.weather_valid_unix_utc > 0) as f32,
                u32::from(uniforms.aurora_valid_unix_utc > 0) as f32, moon_disc_hi],
            camera_forward: [
                uniforms.forward[0],
                uniforms.forward[1],
                uniforms.forward[2],
                moon_direction[0],
            ],
            camera_right: [
                uniforms.right[0],
                uniforms.right[1],
                uniforms.right[2],
                moon_direction[1],
            ],
            camera_up: [
                uniforms.up[0],
                uniforms.up[1],
                uniforms.up[2],
                moon_direction[2],
            ],
            viewport_rect: [viewport.x, viewport.y, viewport.width, viewport.height],
            canvas_rect: [
                uniforms.canvas.x,
                uniforms.canvas.y,
                uniforms.canvas.width,
                uniforms.canvas.height,
            ],
            sun_direction: [
                sun_direction[0],
                sun_direction[1],
                sun_direction[2],
                body_selector,
            ],
            projection_tangents: [
                uniforms.tan_half_fov_x,
                uniforms.tan_half_fov_y,
                uniforms.focus_x,
                uniforms.focus_y,
            ],
            celestial_distances: [
                uniforms.sun_distance_earth_radii,
                uniforms.moon_distance_earth_radii,
                uniforms.sun_radius_earth_radii,
                uniforms.moon_radius_earth_radii,
            ],
            moon_body_x: [
                world_to_body[0][0],
                world_to_body[0][1],
                world_to_body[0][2],
                sidereal_sine,
            ],
            moon_body_y: [
                world_to_body[1][0],
                world_to_body[1][1],
                world_to_body[1][2],
                sidereal_cosine,
            ],
            moon_body_z: [
                world_to_body[2][0],
                world_to_body[2][1],
                world_to_body[2][2],
                sun_glow_threshold,
            ],
            celestial_state: [
                moon_disc_lo,
                uniforms.moon_illuminated_fraction,
                uniforms.moon_phase_angle_radians,
                uniforms.time_of_day_seconds,
            ],
            celestial_sun_view: [
                sun_direction_from_camera[0],
                sun_direction_from_camera[1],
                sun_direction_from_camera[2],
                sun_angular_radius,
            ],
            celestial_moon_view: [
                moon_direction_from_camera[0],
                moon_direction_from_camera[1],
                moon_direction_from_camera[2],
                moon_angular_radius,
            ],
        }
    }
}

/// The native window a Vulkan output presents to.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(windows, allow(dead_code))]
pub enum SurfaceSource {
    /// A window of this process on Windows.
    #[cfg(windows)]
    Win32 { window: vk::HWND },
    /// A wlr-layer-shell background surface.
    Wayland { display: *mut vk::wl_display, surface: *mut vk::wl_surface },
    /// An Xorg desktop-type window on an XCB connection.
    Xcb { connection: *mut vk::xcb_connection_t, window: vk::xcb_window_t },
}

fn mirror_earth_texture_longitude(direction: [f32; 3]) -> [f32; 3] {
    [direction[0], -direction[1], direction[2]]
}

#[cfg(test)]
fn projected_sphere_half_ndc(
    camera_distance: f32,
    radius: f32,
    tan_half_fov_x: f32,
    tan_half_fov_y: f32,
) -> Option<(f32, f32)> {
    if !camera_distance.is_finite()
        || !radius.is_finite()
        || !tan_half_fov_x.is_finite()
        || !tan_half_fov_y.is_finite()
        || camera_distance <= radius
        || radius <= 0.0
        || tan_half_fov_x <= 0.0
        || tan_half_fov_y <= 0.0
    {
        return None;
    }
    let tangent = radius / (camera_distance * camera_distance - radius * radius).sqrt();
    let half_ndc_x = tangent / tan_half_fov_x;
    let half_ndc_y = tangent / tan_half_fov_y;
    (half_ndc_x.is_finite() && half_ndc_y.is_finite()).then_some((half_ndc_x, half_ndc_y))
}

/// Screen bounds of a sphere (scene `centre`, `radius`) as the frame's
/// camera sees it, in global canvas units: [left, right, top, bottom]. Each
/// axis comes from the two planes through the camera's other screen axis
/// that touch the sphere. None when it is wholly out of view; the whole
/// canvas when the camera is inside it.
fn projected_sphere_rect(uniforms: &FrameUniforms, centre: [f32; 3], radius: f32) -> Option<[f32; 4]> {
    let c = [0, 1, 2].map(|i| f64::from(centre[i]) - f64::from(uniforms.camera_position[i]));
    let along = |axis: [f32; 3]| c[0] * f64::from(axis[0]) + c[1] * f64::from(axis[1]) + c[2] * f64::from(axis[2]);
    let (x, y, z) = (along(uniforms.right), along(uniforms.up), along(uniforms.forward));
    let r = f64::from(radius);
    let canvas = uniforms.canvas;
    let whole = [canvas.x, canvas.x + canvas.width, canvas.y, canvas.y + canvas.height];
    if !(x.is_finite() && y.is_finite() && z.is_finite() && r > 0.0) || x * x + y * y + z * z <= r * r {
        return Some(whole);
    }
    let limit = std::f64::consts::FRAC_PI_2 - 1.0e-3;
    // NDC interval along one screen axis (offset `a` on it, `z` forward).
    let interval = |a: f64, tan_half: f64| -> Option<(f64, f64)> {
        let d = (a * a + z * z).sqrt();
        if d <= r {
            return Some((f64::NEG_INFINITY, f64::INFINITY));
        }
        let middle = a.atan2(z);
        let half = (r / d).asin();
        let (low, high) = (middle - half, middle + half);
        if low >= limit || high <= -limit {
            return None;
        }
        let ndc = |angle: f64| angle.tan() / tan_half.max(1.0e-9);
        Some((if low <= -limit { f64::NEG_INFINITY } else { ndc(low) }, if high >= limit { f64::INFINITY } else { ndc(high) }))
    };
    let (x0, x1) = interval(x, f64::from(uniforms.tan_half_fov_x))?;
    let (y0, y1) = interval(y, f64::from(uniforms.tan_half_fov_y))?;
    let (half_width, half_height) = (f64::from(canvas.width) * 0.5, f64::from(canvas.height) * 0.5);
    let clamp_x = |v: f64| v.clamp(f64::from(whole[0]), f64::from(whole[1])) as f32;
    let clamp_y = |v: f64| v.clamp(f64::from(whole[2]), f64::from(whole[3])) as f32;
    let (focus_x, focus_y) = (f64::from(uniforms.focus_x), f64::from(uniforms.focus_y));
    Some([
        clamp_x(focus_x + x0 * half_width),
        clamp_x(focus_x + x1 * half_width),
        clamp_y(focus_y - y1 * half_height),
        clamp_y(focus_y - y0 * half_height),
    ])
}

pub struct Renderer {
    // Keeps libvulkan loaded until every instance-owned object is destroyed.
    _entry: Entry,
    instance: Instance,
    surface_loader: ash::khr::surface::Instance,
    wayland_surface_loader: Option<ash::khr::wayland_surface::Instance>,
    xcb_surface_loader: Option<ash::khr::xcb_surface::Instance>,
    #[cfg(windows)]
    win32_surface_loader: ash::khr::win32_surface::Instance,
    device: Option<DeviceState>,
    outputs: HashMap<u32, OutputTarget>,
    suspended_outputs: HashSet<u32>,
    // A CPU-side descriptor kept only until its one-time, device-local upload.
    star_panorama: Option<StarPanorama>,
    // Stage-three fixed-resolution source previews. Production uses `.earthvt`
    // atlases, but these make the analytical material path testable now.
    day_color: Option<DayColorHemispheres>,
    night_emission: Option<NightEmissionPreview>,
    cloud_previews: Option<CloudPreviews>,
    tiling_noise: Option<TilingNoisePreview>,
    desert_cloud_mask: Option<DesertCloudMaskPreview>,
    moon_preview: Option<MoonPreview>,
    planet_previews: PlanetPreviews,
    saturn_ring_preview: Option<RingPreview>,
    vt_config: Option<(LayerDescriptor, u32)>,
    vt_streamer: Option<VirtualTextureStreamer>,
    /// Static VT (night lights, NASA cloud map, relief): config, streamer and
    /// the upload batch in flight.
    static_vt_config: Option<(LayerDescriptor, u32)>,
    static_streamer: Option<VirtualTextureStreamer>,
    static_pending_jobs: Vec<UploadJob>,
    /// Tiles the last feedback pass wanted (working sets, for `status`).
    vt_wanted_tiles: (usize, usize),
    vt_feedback: Feedback,
    vt_frame: u64,
    /// Tiles of the upload batch in flight.
    vt_pending_jobs: Vec<UploadJob>,
    /// Background I/O streamer for 32K/16K `unreal-clouds.bc4` tiles.
    unreal_cloud_streamer: Option<UnrealCloudStreamer>,
    /// Queued ready tiles waiting for the GPU upload fence.
    unreal_cloud_ready: Vec<(TileKey, Vec<u8>)>,
    /// Frame and view of the last CPU feedback pass (see `VT_FEEDBACK_INTERVAL`).
    vt_feedback_frame: u64,
    vt_feedback_view: Option<[f32; 7]>,
    /// Last logged streaming error of the day and static VT, so a repeating
    /// one is reported once.
    vt_errors: [Option<String>; 2],
    debug_screenshots: bool,
    debug_scene_name: String,
    weather: Option<crate::weather::WeatherState>,
    pending_weather: Option<crate::weather::WeatherState>,
    /// Clouds made in memory for a date far from now (wayland/control.rs):
    /// the cover file's BGRA with a new R, and optionally the matching
    /// properties, waiting to replace the observed ones.
    pending_cloud_cover: Option<(Vec<u8>, Option<Vec<u8>>)>,
    /// The bound cover is that synthetic one (today's observed structure is
    /// then off, and today's properties unless synthetic ones came along).
    synthetic_clouds: bool,
    synthetic_props: bool,
    nasa_materials: bool,
    nasa_clouds: bool,
    render_quality: RenderQuality,
    channels_label: String,
    textures_label: &'static str,
    star_format: &'static str,
    current_body: crate::body::Body,
    exposure: ExposureController,
    /// The GMGSI cloud texture occupies binding 12.
    live_clouds_bound: bool,
    cloud_props_bound: bool,
    cloud_detail_bound: bool,
    snow_bound: bool,
    /// The max look's ground of today is to be read (again): the look was
    /// switched to, or the pipeline has news.
    pending_ground: bool,
    /// When the white map on screen was written, and the day its season is of.
    ground_today: (Option<std::time::SystemTime>, i64),
    cloud_look: crate::cloud_look::CloudLook,
    unreal_assets: Option<crate::cloud_look::UnrealAssets>,
    unreal_bound: bool,
    pending_look_sync: bool,
    /// The still being drawn (one at a time, over all outputs).
    still: Option<StillJob>,
    /// 10-bit swapchains (`set_deep_colour`).
    deep_colour: bool,
}

/// Camera auto-exposure, like an ISS photographer's: sunlit scenes, even
/// dark ocean, are shot near one "sunny 16" exposure (pre-exposure 1-1.9); night
/// series are long high-ISO exposures that render moonlit cloud nearly as
/// bright as daylight while city lights saturate (Earth Observation night
/// frames are ~15-19 stops above day frames).
struct ExposureController {
    ev: f32,
    target_ev: f32,
    last_update: Option<Instant>,
    snap_frames: u32,
    /// Frames after a cut whose meter reading still describes the view
    /// before it.
    stale_frames: u32,
    frame: u32,
    /// After a cut, allow fast closing while delayed meter frames settle.
    /// Otherwise a last night-class key in snap_frames can strand a new
    /// twilight view several stops too bright behind the continuous limiter.
    cut_settle_seconds: f32,
    /// While the user steers the camera (drag, look/fly keys, zoom) the
    /// subject itself changes: adapt at the camera's own pace, not the
    /// twilight limiter's, which took ~35 s to open onto the night side and
    /// left a pan from night onto dusk-lit ground up to 15 stops too bright.
    steering_seconds: f32,
    /// The night series' own exposure (EV, at most 16) and its target.
    night_ev: f32,
    night_target_ev: f32,
    /// The sunrise arc as last classified (`sunrise_in_view` with hysteresis).
    sunrise: bool,
    /// Another body than the Earth is the subject, under this much sunlight
    /// (relative to 1 AU): exposed as a photographer would there, sunny 16
    /// scaled by the sunlight (log2 of 1/irradiance stops: Jupiter +4.7,
    /// Neptune +9.8) with up to 1.5 stops more for a dark subject and one
    /// less for a snow-bright one (the photographer's snow rule: Enceladus,
    /// Europa, Venus's clouds, which at sunny 16 clipped white). Metered
    /// to the day key outright, dark Mercury came out white like Venus.
    planet: Option<f32>,
    /// On a flight between two bodies: how far the camera has opened up to
    /// the stars, from 0 (one of them fills the view and is exposed for) to
    /// 1 (both are points).
    flight: Option<f32>,
}

impl ExposureController {
    const DAY_LUMINANCE_LOG2: f32 = -1.32; // 85th percentile of a sunlit scene ~0.4
    const ADAPTATION: f32 = 1.0;
    const MIN_EV: f32 = -1.5;
    const MAX_EV: f32 = 19.0;
    const TIME_CONSTANT_S: f32 = 0.9;

    fn new() -> Self {
        Self { ev: 0.0, target_ev: 0.0, last_update: None, snap_frames: 4, stale_frames: 0, frame: 0, cut_settle_seconds: 2.0, steering_seconds: 0.0,
            night_ev: Self::NIGHT_SERIES_EV, night_target_ev: Self::NIGHT_SERIES_EV, sunrise: false, planet: None, flight: None }
    }

    /// Daylight scenes, even dark ocean, are shot near the "sunny 16"
    /// exposure: within this many stops of the day key the camera opens up
    /// by only part of the deficit (a low Sun or open ocean is lifted as
    /// the footage's auto exposure does, and stays darker than noon desert).
    const DAY_LATITUDE_STOPS: f32 = 1.5;
    /// The Moon's exposure, a stop over the Earth's sunny-16 day key (EV 0).
    const MOON_EV: f32 = 1.0;
    /// Between the planets, with both of them points: a star field exposure
    /// (the sky gate opens from EV 6 to 12).
    const DEEP_SPACE_EV: f32 = 13.0;
    /// Stops between the day key and the crew's Moon exposure at their key.
    const MOON_KEY_OFFSET: f32 = 2.88;
    const DAY_COMPENSATION: f32 = 0.6;
    const DAY_MAX_LIFT_STOPS: f32 = 0.9;
    /// Beyond that latitude a sunlit key (a low Sun, dusk) opens up by half
    /// its deficit: the footage's camera keeps near the day exposure while
    /// the ground darkens (L 0.12 -> 0.03-0.05 at dusk), where full
    /// compensation lifted a dusk view to daylight (L 0.10 with the Sun 3
    /// degrees up at nadir). A night key still opens fully, and a key
    /// partly raised by a crescent in between (`MeterReading::sunlit`).
    const DUSK_COMPENSATION: f32 = 0.5;

    /// The night series' exposure ceiling: EV 16, unless the night side's
    /// own key needs less.
    const NIGHT_SERIES_EV: f32 = 16.0;

    /// With the Sen look the day lift is off: Sen's live ISS camera holds
    /// its daylight exposure as the Sun sinks (07 Nov 09:33 UTC, Sun 13
    /// degrees up: its frame matched ours at the high-Sun exposure, where
    /// the 0.9-stop lift left ours 1.5x brighter than Sen's).
    fn day_compensation() -> f32 {
        if sen_exposure() { 0.0 } else { Self::DAY_COMPENSATION }
    }

    fn target_for(log2_luminance: f32, sunlit: f32, city: f32) -> f32 {
        let delta = log2_luminance - Self::DAY_LUMINANCE_LOG2;
        let ev = if delta < 0.0 {
            let beyond = -Self::ADAPTATION * delta - Self::DAY_LATITUDE_STOPS;
            let beyond = beyond * (1.0 - (1.0 - Self::DUSK_COMPENSATION) * sunlit);
            beyond.max((-Self::day_compensation() * delta).min(Self::DAY_MAX_LIFT_STOPS))
        } else {
            -delta
        };
        // Night series keep moonlit land dark (~3 % grey) and let cloud and
        // lights carry the frame: ~1.5 stops below a full "normal" exposure.
        // A frame whose key is city light is exposed for the lights instead,
        // as through a long lens: Chicago at 170 mm (ISS075-E-106201) holds
        // its 85th-percentile 500 m block at 0.19 of white, where the night
        // offset put the city ~1.6 stops darker.
        let night = ((ev - 4.0) / 8.0).clamp(0.0, 1.0);
        (ev - 1.6 * night * night * (3.0 - 2.0 * night) * (1.0 - city.clamp(0.0, 1.0))).clamp(Self::MIN_EV, Self::MAX_EV)
    }

    /// Log-space contrast of the photographic grade, 1.22 by day and night.
    /// An extra 0.13 at night (until 2026-11-06), pivoting at 0.18, pushed
    /// city lights into the film shoulder and moonlit ground below the
    /// pivot darker than cosma.'s ISS night stills (moonlit Arabia 0.110
    /// against 0.15-0.165 sRGB; 0.133 without it). At 1.55 the faint
    /// lights of villages and roads fell into the toe (9.8 % of northern
    /// India's ground lit against ~35 % in 2024-26 ISS footage), and the
    /// Milky Way and the 630 nm airglow band with them.
    fn contrast(&self) -> f32 {
        1.22 + Self::NIGHT_EXTRA_CONTRAST * self.night_weight()
    }

    /// How far the exposure is into the night series (EV 4 -> 12, eased):
    /// post.frag's night-only grading (lamp colours kept, cores held below
    /// clipping) follows it, sent as the fraction above 1 of the grade lane.
    fn night_weight(&self) -> f32 {
        let night = ((self.ev - 4.0) / 8.0).clamp(0.0, 1.0);
        night * night * (3.0 - 2.0 * night)
    }

    const NIGHT_EXTRA_CONTRAST: f32 = 0.0;

    /// Light adaptation (toward a lower exposure) is fast, as for the eye
    /// and a camera's highlight protection; dark adaptation keeps the slow
    /// constant. Symmetric easing left the daylit Earth white for seconds
    /// after a look at the night sky (EV 17 -> 0 at ~1 stop per second).
    const LIGHT_TIME_CONSTANT_S: f32 = 0.12;
    const MAX_OVEREXPOSURE_STOPS: f32 = 1.5;
    // At the twilight/night metering boundary the decoded key can fall by
    // several stops in one frame. A camera opening onto darkness should
    // not visibly jump with that classification. Keep the existing easing
    // near the target, but bound changes during a continuous twilight shot.
    // Explicit camera/time cuts still snap to their newly metered exposure.
    const MAX_TWILIGHT_STOPS_PER_S: f32 = 0.5;
    // A key within the ordinary day lift plus highlight-protection latitude
    // is bright enough to require fast closing instead of twilight easing.
    const TWILIGHT_MIN_EV: f32 = Self::DAY_MAX_LIFT_STOPS + Self::MAX_OVEREXPOSURE_STOPS;
    // Unlimited adaptation outlasts the steering input by this much: ~2
    // dark-adaptation time constants, so a pan ends near its new exposure.
    const STEERING_HOLD_S: f32 = 2.0;

    fn steer(&mut self) {
        self.steering_seconds = Self::STEERING_HOLD_S;
    }

    /// A cut to another view. The readings of the next frames were metered
    /// on the old view: a night exposure carried into a daylit view was a
    /// white flash. Until the new view has been metered the cut is shown at
    /// the daylight exposure, where sunlit ground is right or dark and the
    /// night side (which has its own exposure) looks as it will.
    fn cut(&mut self) {
        self.sunrise = false;
        self.snap_frames = 8;
        self.stale_frames = 2;
        self.ev = 0.0;
        self.target_ev = 0.0;
        self.night_ev = Self::NIGHT_SERIES_EV;
        self.night_target_ev = Self::NIGHT_SERIES_EV;
        self.last_update = None;
        self.cut_settle_seconds = 2.0;
    }

    fn update(&mut self, reading: Option<post::MeterReading>, sun_cap: Option<f32>, sunrise_in_view: bool, now: Instant) {
        let reading = if self.stale_frames > 0 {
            self.stale_frames -= 1;
            None
        } else {
            reading
        };
        if let Some(reading) = reading {
            let (log2_luminance, sunlit, city) = match reading.band_log2 {
                Some(band) if sunrise_in_view => (band, 0.0, 0.0),
                _ => (reading.log2_luminance, reading.sunlit, reading.city),
            };
            self.target_ev = if let Some(sunlight) = self.planet {
                // The Earth's floor (MIN_EV) is not a planet's: at Mercury
                // (10x the sunlight, sunny 16 at -3.4) it held the camera
                // 0.4 stop over its own cap.
                let sunny_16 = -sunlight.max(1.0e-6).log2();
                (Self::DAY_LUMINANCE_LOG2 - reading.log2_luminance).clamp(sunny_16 - 1.0, sunny_16 + 1.5).min(Self::MAX_EV)
            } else {
                Self::target_for(log2_luminance, sunlit, city)
            };
            // A near Moon is shot as the Artemis II crew shot it: 1/1000 s at
            // f/8, ISO 400 (EV100 14, a stop over sunny 16, "Looney 11"):
            // at their Earthset frames (Moon key 2^-5.2) exactly that, so the
            // sunlit far side seen at a high phase angle is as dark as in
            // them (85th percentile sRGB 0.29 against 0.30); metering it to
            // the day key had put it 3.3 stops over. Never less (full Moon:
            // Looney 11); toward a thin crescent the camera opens a stop for
            // each stop the key falls, as a photographer does, by 3 at most.
            if let Some((moon_log2, share)) = reading.moon {
                let moon_ev = (Self::DAY_LUMINANCE_LOG2 - moon_log2 - Self::MOON_KEY_OFFSET)
                    .clamp(Self::MOON_EV, Self::MOON_EV + 3.0);
                self.target_ev += (moon_ev - self.target_ev) * smoothstep(0.2, 0.6, share);
            }
            self.night_target_ev = reading.night_log2
                .map_or(Self::NIGHT_SERIES_EV, |night| Self::target_for(night, 0.0, reading.night_city))
                .min(Self::NIGHT_SERIES_EV);
        }
        if let Some(stars) = self.flight {
            // Between the subject's exposure and the stars' as the subject
            // shrinks and grows, both ways at the pace of the flight.
            if reading.is_none() {
                if let Some(sunlight) = self.planet {
                    self.target_ev = -sunlight.max(1.0e-6).log2();
                }
            }
            let subject = self.target_ev;
            self.fly(subject, stars, now);
            return;
        }
        // A photographer never shoots a night exposure with the Sun in the
        // frame: its glare (added after metering) would white it out.
        if let Some(cap) = sun_cap {
            self.target_ev = self.target_ev.min(cap.max(Self::MIN_EV));
        }
        let dt = self.last_update.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
        self.last_update = Some(now);
        if self.snap_frames > 0 {
            // Readings lag a frame or two behind the cut; keep snapping (and
            // drawing, see `converging`) until they describe the new view.
            self.snap_frames -= 1;
            self.ev = self.target_ev;
            self.night_ev = self.night_target_ev;
        } else if self.target_ev < self.ev {
            if self.target_ev > Self::TWILIGHT_MIN_EV && sun_cap.is_none() && !sunrise_in_view
                && self.cut_settle_seconds <= 0.0 && self.steering_seconds <= 0.0 {
                // The same twilight key can alternate between the two
                // meter classes as texels average across the cut. Bound
                // closing as well as opening there. A daylit subject or
                // visible Sun keeps fast highlight protection below.
                let closing = (self.ev - self.target_ev) * (1.0 - (-dt / Self::LIGHT_TIME_CONSTANT_S).exp());
                self.ev -= closing.min(Self::MAX_TWILIGHT_STOPS_PER_S * dt);
            } else {
                self.ev = self.ev.min(self.target_ev + Self::MAX_OVEREXPOSURE_STOPS);
                self.ev += (self.target_ev - self.ev) * (1.0 - (-dt / Self::LIGHT_TIME_CONSTANT_S).exp());
            }
        } else {
            let opening = (self.target_ev - self.ev) * (1.0 - (-dt / Self::TIME_CONSTANT_S).exp());
            self.ev += if self.steering_seconds > 0.0 { opening } else { opening.min(Self::MAX_TWILIGHT_STOPS_PER_S * dt) };
        }
        if self.snap_frames == 0 {
            // The night series adapts like the camera, both ways at its pace.
            self.night_ev += (self.night_target_ev - self.night_ev) * (1.0 - (-dt / Self::TIME_CONSTANT_S).exp());
        }
        self.cut_settle_seconds = (self.cut_settle_seconds - dt).max(0.0);
        self.steering_seconds = (self.steering_seconds - dt).max(0.0);
        self.frame = self.frame.wrapping_add(1);
    }

    /// The exposure on a flight: `subject`'s own, opened up to the stars by
    /// `stars` (0 to 1).
    fn fly(&mut self, subject: f32, stars: f32, now: Instant) {
        let dt = self.last_update.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
        self.last_update = Some(now);
        self.snap_frames = 0;
        let ease = 1.0 - (-dt / Self::LIGHT_TIME_CONSTANT_S).exp();
        self.ev += (subject + (Self::DEEP_SPACE_EV - subject) * stars - self.ev) * ease;
        self.night_ev += (self.night_target_ev - self.night_ev) * ease;
        self.frame = self.frame.wrapping_add(1);
    }

    fn converging(&self) -> bool {
        self.snap_frames > 0 || (self.target_ev - self.ev).abs() > 0.03
    }
}

/// The Sun on or up to 10 degrees above the Earth's limb (half set counts),
/// in or near the frame: the sunrise and sunset arc, which the meter then
/// exposes for (post.rs `band_log2`). Before sunrise the footage keeps the
/// night exposure, aurora and lights bright beside the blue limb. The uniforms' Sun has the opposite Y
/// sign to the camera vectors (the shader frame mirrors it).
fn sunrise_in_view(uniforms: &FrameUniforms) -> bool {
    sunrise_in_view_within(uniforms, 0.0, 0.0)
}

/// `sunrise_in_view` with the window widened by `extra_reach` (radians off
/// the axis) and `extra_limb` (degrees over the limb at either end).
fn sunrise_in_view_within(uniforms: &FrameUniforms, extra_reach: f64, extra_limb: f64) -> bool {
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let p = uniforms.camera_position.map(f64::from);
    let f = uniforms.forward.map(f64::from);
    let s = [uniforms.sun_direction[0], -uniforms.sun_direction[1], uniforms.sun_direction[2]].map(f64::from);
    let (pn, fn_, sn) = (dot(p, p).sqrt(), dot(f, f).sqrt(), dot(s, s).sqrt());
    let radius = f64::from(SCENE_EARTH_RADIUS);
    if pn <= radius || fn_ == 0.0 || sn == 0.0 {
        return false;
    }
    let elevation = (dot(p, s) / (pn * sn)).clamp(-1.0, 1.0).asin();
    let dip = (radius / pn).clamp(-1.0, 1.0).acos();
    let over_limb = (elevation + dip).to_degrees();
    let off_axis = (dot(f, s) / (fn_ * sn)).clamp(-1.0, 1.0).acos();
    let reach = f64::from(uniforms.tan_half_fov_x).atan() + 0.17 + extra_reach;
    (-1.0 - extra_limb..10.0 + extra_limb).contains(&over_limb) && off_axis < reach
}

/// Fraction of a luminous disc's light reaching the camera per channel, and
/// the direction its light comes from: nine rays across the disc, each
/// blocked by the ground or dimmed and reddened by the air (the Sun rising
/// through the limb). The air also bends them (sky.rs `apparent_direction`):
/// the disc is seen lifted off the limb and squeezed, a degree before it
/// rises geometrically.
fn disc_visibility(camera_km: [f64; 3], direction: [f64; 3], angular_radius: f64, air: bool) -> ([f64; 3], [f64; 3]) {
    let d = {
        let length = direction.iter().map(|v| v * v).sum::<f64>().sqrt().max(1.0e-9);
        direction.map(|v| v / length)
    };
    let reference = if d[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0] };
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let normalize = |v: [f64; 3]| {
        let length = v.iter().map(|c| c * c).sum::<f64>().sqrt().max(1.0e-12);
        v.map(|c| c / length)
    };
    let u = normalize(cross(reference, d));
    let v = cross(d, u);
    let mut sum = [0.0; 3];
    let mut count = 0.0;
    let mut seen_sum = [0.0; 3];
    let mut add = |offset_u: f64, offset_v: f64| {
        let ray = normalize([0, 1, 2].map(|c| d[c] + u[c] * offset_u + v[c] * offset_v));
        let t = if air {
            match crate::sky::apparent_direction(camera_km, ray) {
                Some((seen, squeeze)) => {
                    let t = crate::sky::ray_transmittance(camera_km, seen).map(|t| t * squeeze);
                    let weight = t[0] + t[1] + t[2];
                    for c in 0..3 {
                        seen_sum[c] += seen[c] * weight;
                    }
                    t
                }
                None => [0.0; 3],
            }
        } else {
            // Another body: only its globe hides the Sun.
            let b = (0..3).map(|c| camera_km[c] * ray[c]).sum::<f64>();
            let c = camera_km.iter().map(|v| v * v).sum::<f64>() - crate::sky::GROUND_KM * crate::sky::GROUND_KM;
            let disc = b * b - c;
            if disc > 0.0 && -b - disc.sqrt() > 0.0 { [0.0; 3] } else { [1.0; 3] }
        };
        for c in 0..3 {
            sum[c] += t[c];
        }
        count += 1.0;
    };
    add(0.0, 0.0);
    for k in 0..8 {
        let a = k as f64 * std::f64::consts::FRAC_PI_4;
        add(0.72 * angular_radius * a.cos(), 0.72 * angular_radius * a.sin());
    }
    let seen_length = seen_sum.iter().map(|v| v * v).sum::<f64>().sqrt();
    (sum.map(|value| value / count), if seen_length > 1.0e-9 { seen_sum.map(|v| v / seen_length) } else { d })
}

impl Renderer {
    /// Switch which body the procedural material renders. Earth keeps the full
    /// pipeline; Jupiter forces the procedural gas-giant path (there is no
    /// Jupiter virtual-texture bundle).
    pub fn set_body(&mut self, body: crate::body::Body) {
        if body != self.current_body {
            self.exposure.cut();
        }
        self.current_body = body;
    }

    /// Switch the drawn body without a cut: a flight hands over from one
    /// body to the next while both are a pixel or less across.
    pub fn set_body_in_flight(&mut self, body: crate::body::Body) {
        self.current_body = body;
    }

    /// How far the camera opens up to the stars on a flight between two
    /// bodies (0 to 1), None off one.
    pub fn set_flight_exposure(&mut self, stars: Option<f32>) {
        let exposure = &mut self.exposure;
        if self.cloud_look == crate::cloud_look::CloudLook::Unreal && self.current_body == crate::body::Body::Earth && stars.is_some() != exposure.flight.is_some() {
            // That look has an exposure of its own (camera_settings): the
            // flight takes over from it.
            exposure.ev = unreal_preexposure().log2();
        }
        exposure.flight = stars;
    }

    pub fn body(&self) -> crate::body::Body {
        self.current_body
    }

    /// The loaded weather/aurora manifest, if any.
    pub fn weather_state(&self) -> Option<&crate::weather::WeatherState> {
        self.weather.as_ref()
    }

    pub fn has_weather_animation(&self) -> bool {
        self.cloud_look != crate::cloud_look::CloudLook::Unreal
            && self.weather.is_some()
            && self.current_body == crate::body::Body::Earth
    }

    /// The last measured frame's GPU time, summed over outputs (ms; 0 before
    /// the first): what each present costs, for the motion cadence's cap.
    pub fn last_gpu_ms(&self) -> f32 {
        self.gpu_stage_ms().iter().sum::<f64>() as f32
    }

    /// GPU time of the last measured frame by stage, summed over the outputs
    /// that still render (each renders its own frame; a suspended one keeps
    /// its last timings), in ms: cloud pre-pass, stars, Earth, camera stage
    /// (mip pyramid, glare, tone curve).
    fn gpu_stage_ms(&self) -> [f64; 4] {
        let Some(device) = self.device.as_ref() else {
            return [0.0; 4];
        };
        let mut ticks = [0u64; 4];
        for (_, target) in self.outputs.iter().filter(|(id, _)| !self.suspended_outputs.contains(id)) {
            ticks.iter_mut().zip(target.last_gpu_ticks).for_each(|(sum, stage)| *sum += stage);
        }
        let period = f64::from(device.timestamp_period_ns) / 1_000_000.0;
        ticks.map(|value| value as f64 * period)
    }
}

struct DeviceState {
    physical_device: vk::PhysicalDevice,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    queue_family: u32,
    device: Device,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    // Shared GPU timing pool; each OutputTarget owns TIMESTAMP_QUERIES_PER_OUTPUT
    // queries from a slot handed out by `timestamp_slots`.
    timestamp_pool: vk::QueryPool,
    timestamp_slots: TimestampSlots,
    timestamp_period_ns: f32,
    swapchain_loader: ash::khr::swapchain::Device,
    /// VK_KHR_incremental_present: a partial frame can say what it changed.
    incremental_present: bool,
    /// Swapchains take 10 bits a channel where the surface offers them.
    deep_colour: bool,
    shader_stats: Option<ash::khr::pipeline_executable_properties::Device>,
    pipeline: Option<Pipeline>,
    star_texture: Option<PinnedStarTexture>,
    // This set-0 material stays resident even when previews are absent. The
    // VT day-colour path is set 1 and can therefore be enabled independently.
    day_color_textures: Option<PinnedDayColorTextures>,
    virtual_texture: Option<VirtualTexture>,
    static_texture: Option<VirtualTexture>,
    unreal_cloud_vt: Option<UnrealCloudVt>,
    /// Atmosphere tables bound at 17..=19 of the Earth set.
    sky_luts: Vec<PinnedBgraTexture>,
}

struct Pipeline {
    color_format: vk::Format,
    layout: vk::PipelineLayout,
    star_descriptor_set_layout: vk::DescriptorSetLayout,
    star_descriptor_pool: vk::DescriptorPool,
    vt_descriptor_set_layout: vk::DescriptorSetLayout,
    vt_descriptor_pool: vk::DescriptorPool,
    stars_procedural: vk::Pipeline,
    stars_textured: vk::Pipeline,
    earth_procedural: vk::Pipeline,
    earth_textured: vk::Pipeline,
    /// Specialized Earth pipeline for standalone Unreal mode (CLOUD_LOOK=1),
    /// dead-code-eliminating >1,100 lines of unreachable Live weather/cloud/OVATION paths.
    earth_textured_unreal: vk::Pipeline,
    meter: MeterPipelines,
    /// Set 2 of `layout` and the cloud pre-pass drawn before the scene
    /// (shaders/cloud_layer.frag) into each output's CloudLayer.
    cloud_shared: CloudLayerShared,
    /// Set 3 of `layout`: the bodies the star pass draws (body_points.rs).
    body_points_shared: BodyPointsShared,
    cloud_layer: vk::Pipeline,
    /// The pre-pass with the zoomed cloud volume (specialised in), drawn
    /// after its bake (shaders/cloud_bake.frag).
    cloud_layer_volume: vk::Pipeline,
    cloud_bake: vk::Pipeline,
    /// The max look's aurora (shaders/aurora_layer.frag), drawn before the
    /// Earth when `aurora_in_view`.
    aurora_layer: vk::Pipeline,
    /// One additive quad per catalogue star, with its own push-constant block.
    star_points_layout: vk::PipelineLayout,
    star_points: vk::Pipeline,
    /// Camera stage: HDR scene target -> swapchain.
    post: PostPipeline,
    /// The frames shown between stills -> swapchain.
    between: BetweenPipeline,
}

/// The exposure meter's draws (post.rs `read_meter`): each Earth material
/// specialised to scene luminance with its night side (index 0) and
/// without it (1).
struct MeterPipelines {
    textured: [vk::Pipeline; 2],
    procedural: [vk::Pipeline; 2],
}

impl MeterPipelines {
    fn create(
        device: &Device,
        vertex_module: vk::ShaderModule,
        textured_module: vk::ShaderModule,
        procedural_module: vk::ShaderModule,
        layout: vk::PipelineLayout,
        night_log: bool,
    ) -> RendererResult<Self> {
        let mut created = Vec::with_capacity(4);
        for (module, mode, log) in [(textured_module, 1, night_log), (textured_module, 2, night_log), (procedural_module, 1, false), (procedural_module, 2, false)] {
            match create_graphics_pipeline_with_flags(device, vertex_module, module, layout, HDR_FORMAT,
                Blend::Transmittance, vk::PipelineCreateFlags::empty(), mode, log, 0)
            {
                Ok(pipeline) => created.push(pipeline),
                Err(error) => {
                    unsafe {
                        for pipeline in created {
                            device.destroy_pipeline(pipeline, None);
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok(Self { textured: [created[0], created[1]], procedural: [created[2], created[3]] })
    }

    unsafe fn destroy(&self, device: &Device) {
        for pipeline in self.textured.iter().chain(&self.procedural) {
            device.destroy_pipeline(*pipeline, None);
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct VtParams {
    base_dimensions_mip_count_enabled: [u32; 4],
    page_table_dimensions_slots_tile_size: [u32; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MoonResidency {
    None,
    /// 256x128 BC1 mip tail + 1x1 flat relief (0.02 MiB VRAM) when the Moon is
    /// a ~0.5 deg disc from Earth orbit; promotes automatically to `Full` if large.
    Thumbnail,
    Full,
}

/// A native-resolution equirectangular panorama kept resident for the entire
/// renderer lifetime. The source uses explicit BGRA8 sRGB sidecar metadata.
struct PinnedStarTexture {
    texture: PinnedBgraTexture,
    /// Hipparcos catalogue (binding 16), drawn as `star_count` quads.
    catalog: PinnedBgraTexture,
    star_count: u32,
    moon: PinnedBgraTexture,
    /// The Moon's LOLA relief normals (binding 21) and heights (binding 22),
    /// or flat 1x1 stand-ins.
    moon_relief: [PinnedBgraTexture; 2],
    moon_residency: MoonResidency,
    /// The full maps on their way, during a flight.
    moon_coming: Option<arrival::Fetch>,
    planets: PinnedPlanetTextures,
    descriptor_set: vk::DescriptorSet,
}

/// One globe's maps in VRAM: its albedo and, where there is one, its relief.
struct GlobeMaps {
    albedo: Option<PinnedBgraTexture>,
    relief: Option<PinnedBgraTexture>,
}

/// The maps of the drawn body and of the globes beside it (`Globe`), in VRAM
/// only while they are shown: each is tens of MB. Every binding without one
/// carries a 1x1 stand-in, so the descriptor sets always hold valid samplers.
struct PinnedPlanetTextures {
    resident: Vec<(crate::body::Body, GlobeMaps)>,
    /// The body each set shows: the star pass's own set (the drawn body's),
    /// then `globe_sets`. None: the stand-ins.
    bound: [Option<crate::body::Body>; 1 + MAX_GLOBES],
    globe_sets: [vk::DescriptorSet; MAX_GLOBES],
    /// Maps on their way. A globe shows its mean colour until its map is there.
    coming: Vec<(crate::body::Body, arrival::Fetch)>,
    courier: arrival::Courier,
    /// Saturn's rings, in every set from the start (a strip 1 texel high).
    ring: Option<PinnedBgraTexture>,
    /// 1x1 stand-in.
    fallback: PinnedBgraTexture,
    resources: StarTextureResources,
}

/// Two fixed-resolution source hemispheres, used only until the virtual
/// texture streamer owns the day-colour channel.
struct PinnedDayColorTextures {
    resources: StarTextureResources,
    east: PinnedBgraTexture,
    west: PinnedBgraTexture,
    normal_east: PinnedBgraTexture,
    normal_west: PinnedBgraTexture,
    // A 1x1 black texture occupies this slot when the optional reference map
    // is absent, so the textured material always has a complete descriptor.
    night: PinnedBgraTexture,
    cloud_a: PinnedBgraTexture,
    cloud_ba: PinnedBgraTexture,
    tiling_noise: PinnedBgraTexture,
    desert_cloud_mask: PinnedBgraTexture,
    height: PinnedBgraTexture,
    atmosphere: PinnedBgraTexture,
    weather_fields: Option<PinnedBgraTexture>,
    cloud_height: Option<PinnedBgraTexture>,
    /// Observed cloud properties (binding 6, in the slot of the authored
    /// desert mask, unused by the NASA material).
    cloud_props: Option<PinnedBgraTexture>,
    /// Observed sub-8 km cloud structure (binding 5, in the slot of the
    /// authored cloud map's second layer, unused by the NASA material).
    cloud_detail: Option<PinnedBgraTexture>,
    /// Today's snow on land (R) and ice on lakes and seas (G), NOAA IMS 1 km
    /// (binding 14); in the max look its polar map of both (`ground_today`).
    snow: Option<PinnedBgraTexture>,
    /// Sodium share of street lighting per country (binding 13, static,
    /// tools/lamp-map-bake).
    lamp_mix: PinnedBgraTexture,
    /// False while a non-Earth body is selected: bindings 1-9/11/12 carry
    /// 1x1 fallbacks; the procedural path never binds this set off-Earth.
    earth_resident: bool,
    descriptor_set: vk::DescriptorSet,
}

/// The observed clouds' properties live beside their cover: `clouds.bgra`
/// -> `clouds-props.bgra` (also for renamed copies, e.g. render-isolated's).
fn cloud_props_path(clouds: &std::path::Path) -> Option<std::path::PathBuf> {
    let stem = clouds.file_stem()?.to_str()?;
    Some(clouds.with_file_name(format!("{stem}-props.bgra")))
}

/// The observed clouds' structure from 1 km geostationary imagery, beside
/// the cover: `clouds.bgra` -> `clouds-detail.bc4`.
fn snow_cover_path(clouds: &std::path::Path) -> Option<std::path::PathBuf> {
    let stem = clouds.file_stem()?.to_str()?;
    Some(clouds.with_file_name(format!("{stem}-snow.bgra")))
}

/// the cover: `clouds.bgra` -> `clouds-detail.bc4`.
fn cloud_detail_path(clouds: &std::path::Path) -> Option<std::path::PathBuf> {
    let stem = clouds.file_stem()?.to_str()?;
    Some(clouds.with_file_name(format!("{stem}-detail.bc4")))
}

fn uses_textured_celestial_pass(has_panorama: bool, has_moon: bool) -> bool {
    has_panorama || has_moon
}

struct PinnedBgraTexture {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    sampler: vk::Sampler,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VtSlotState {
    Free,
    Pending(TileKey),
    Resident(TileKey),
    Evicting(TileKey),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtSlotAllocation {
    pub slot: u32,
    pub evicted: Option<TileKey>,
}

#[derive(Debug)]
pub struct VtSlotAllocator {
    slots: Vec<VtSlotState>,
    last_used: Vec<u64>,
    clock: u64,
}

impl VtSlotAllocator {
    pub fn states(&self) -> &[VtSlotState] { &self.slots }

    pub fn new(slot_budget: u32) -> RendererResult<Self> {
        if slot_budget == 0 {
            return Err("virtual-texture slot budget must be non-zero".into());
        }
        Ok(Self {
            slots: vec![VtSlotState::Free; slot_budget as usize],
            last_used: vec![0; slot_budget as usize],
            clock: 0,
        })
    }

    /// Whether `key` already owns a slot (uploaded, or upload in flight).
    pub fn holds(&self, key: TileKey) -> bool {
        self.slots.iter().any(|state| matches!(state, VtSlotState::Resident(k) | VtSlotState::Pending(k) if *k == key))
    }

    /// Refresh recency for resident tiles the current view still samples, so
    /// eviction takes tiles that left the view rather than the oldest upload
    /// (which evicted the always-visible coarse mips and thrashed).
    pub fn touch_visible(&mut self, visible: &std::collections::HashSet<TileKey>) {
        if visible.is_empty() {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        for (slot, state) in self.slots.iter().enumerate() {
            if let VtSlotState::Resident(key) = state {
                if visible.contains(key) {
                    self.last_used[slot] = self.clock;
                }
            }
        }
    }

    pub fn request(&mut self, key: TileKey) -> Option<VtSlotAllocation> {
        if let Some(slot) = self
            .slots
            .iter()
            .position(|state| *state == VtSlotState::Resident(key))
        {
            self.clock = self.clock.saturating_add(1);
            self.last_used[slot] = self.clock;
            return None;
        }
        if self.slots.contains(&VtSlotState::Pending(key)) {
            return None;
        }
        let slot = self.slots.iter().position(|state| *state == VtSlotState::Free)
            .or_else(|| self.slots.iter().enumerate()
                .filter(|(_, state)| matches!(state, VtSlotState::Resident(_)))
                .min_by_key(|(index, _)| (self.last_used[*index], *index))
                .map(|(index, _)| index))?;
        let evicted = match self.slots[slot] {
            VtSlotState::Resident(old) => {
                self.slots[slot] = VtSlotState::Evicting(old);
                Some(old)
            }
            _ => None,
        };
        self.slots[slot] = VtSlotState::Pending(key);
        self.clock = self.clock.saturating_add(1);
        self.last_used[slot] = self.clock;
        Some(VtSlotAllocation { slot: slot as u32, evicted })
    }

    pub fn mark_resident(&mut self, slot: u32, key: TileKey) -> bool {
        let Some(state) = self.slots.get_mut(slot as usize) else { return false };
        if *state != VtSlotState::Pending(key) && *state != VtSlotState::Evicting(key) { return false; }
        *state = VtSlotState::Resident(key);
        true
    }

    fn cancel_pending(&mut self, slot: u32, key: TileKey, evicted: Option<TileKey>) {
        if let Some(state) = self.slots.get_mut(slot as usize) {
            *state = evicted.map(VtSlotState::Resident).unwrap_or(VtSlotState::Free);
            if matches!(*state, VtSlotState::Resident(_)) {
                self.last_used[slot as usize] = self.clock;
            }
        }
        let _ = key;
    }
}

/// Which virtual texture an instance is: the monthly 500 m day colour, or
/// the static layers (night lights, NASA cloud map, relief normals) whose
/// three finest levels stream and whose tails stay resident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VtKind {
    Day,
    Static,
}

/// Levels of the static layers that stream (32K, 16K, 8K); coarser ones are
/// the resident tails.
/// Width of the static layers' resident tails (tools/earth-bake static-vt,
/// tools/night-viirs-bake): the virtual texture streams every finer level,
/// three at 32768 wide, four at 65536.
const STATIC_TAIL_WIDTH: u32 = 4096;

/// Never ask for more tiles than the pool holds. Past it every upload
/// evicted a tile still on screen, which the next feedback asked for again:
/// the night lights over a zoomed India swapped between sharp and blurry
/// chunks. The least-covered tiles (`requests` sorted by coverage, coarse
/// parents first) wait; their area keeps the next coarser level, steadily.
fn fit_requests_to_slots(requests: &mut Vec<TileRequest>, slots: usize) {
    requests.truncate(slots.saturating_sub(slots / 10).max(1));
}

fn static_vt_mips(layer: LayerDescriptor) -> u16 {
    let levels = (layer.base_width / STATIC_TAIL_WIDTH).max(1).ilog2() as u16;
    layer.mip_count.min(levels.max(1))
}

impl VtKind {
    /// Atlas formats in payload order (one per layer).
    fn atlas_formats(self) -> &'static [vk::Format] {
        match self {
            Self::Day => &[VT_ATLAS_FORMAT],
            Self::Static => &[vk::Format::BC4_UNORM_BLOCK, vk::Format::BC4_UNORM_BLOCK, vk::Format::BC5_UNORM_BLOCK],
        }
    }

    fn pixel_formats(self) -> &'static [PixelFormat] {
        match self {
            Self::Day => &[PixelFormat::Bc7],
            Self::Static => &[PixelFormat::Bc4, PixelFormat::Bc4, PixelFormat::Bc5],
        }
    }

    /// Bytes of one tile across all layers.
    fn tile_bytes(self) -> u64 {
        self.pixel_formats().iter().map(|format| format.encoded_tile_bytes()).sum()
    }

    /// Set-1 bindings: page table, parameters, atlases.
    fn bindings(self) -> (u32, u32, &'static [u32]) {
        match self {
            Self::Day => (1, 2, &[0]),
            Self::Static => (3, 4, &[5, 6, 7]),
        }
    }

    fn accepts(self, layer: LayerDescriptor) -> bool {
        match self {
            Self::Day => layer.channel == TextureChannel::DayColor && layer.format == PixelFormat::Bc7
                && layer.flags & (LAYER_FLAG_SRGB | LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y)
                    == (LAYER_FLAG_SRGB | LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y),
            Self::Static => layer.channel == TextureChannel::NightEmission && layer.format == PixelFormat::Bc4
                && layer.flags & (LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y) == (LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y),
        }
    }

    /// Levels the page table addresses.
    fn streamed_mips(self, layer: LayerDescriptor) -> u16 {
        match self {
            Self::Day => layer.mip_count,
            Self::Static => static_vt_mips(layer),
        }
    }
}

struct VirtualTexture {
    kind: VtKind,
    /// One packed 2D atlas per layer (eliminates ~1.88x NVIDIA 2D-array slice padding).
    atlases: Vec<(ImageAllocation, vk::ImageView)>,
    atlas_cols: u32,
    atlas_rows: u32,
    /// For `VtKind::Static`, false while Unreal mode shrinks the unused NASA
    /// cloud atlas (index 1, binding 6) to a 4x4 dummy.
    static_clouds_active: bool,
    atlas_sampler: vk::Sampler,
    page_table: ImageAllocation,
    page_table_view: vk::ImageView,
    page_table_sampler: vk::Sampler,
    params_buffer: vk::Buffer,
    params_memory: vk::DeviceMemory,
    descriptor_set: vk::DescriptorSet,
    params: VtParams,
    layer: Option<LayerDescriptor>,
    allocator: VtSlotAllocator,
    staging: Option<VtUploadStaging>,
    /// Staging bytes per tile: all layers' payloads, then the page-table
    /// words (eviction marker, new slot), 16-byte aligned.
    tile_stride: u64,
}

struct VtUploadStaging {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    command_buffer: vk::CommandBuffer,
    fence: vk::Fence,
    /// Tiles of the batch in flight (empty when the staging is free).
    pending: Vec<VtPendingUpload>,
}

/// Tiles uploaded per batch (one command buffer, one fence). One tile per
/// frame capped streaming at 30 tiles/s (15 on the globe), so a new view
/// visibly sharpened chunk by chunk for seconds; 48 x 70 KB is 3.3 MB.
const VT_UPLOAD_BATCH: usize = 48;
/// Frames between CPU feedback passes when the view moves smoothly.
const VT_FEEDBACK_INTERVAL: u64 = 6;

#[derive(Clone, Copy, Debug)]
struct VtPendingUpload {
    key: TileKey,
    slot: u32,
    evicted: Option<TileKey>,
}

impl VirtualTexture {
    /// Create the atlases, page table and parameters of `kind` (1x1 and
    /// disabled without `config`) and bind them in set 1: in `descriptor_set`
    /// when given (the static VT shares the day VT's set), else a new one.
    #[allow(clippy::too_many_arguments)]
    fn create_disabled(
        device: &Device,
        instance: &Instance,
        physical_device: vk::PhysicalDevice,
        queue: vk::Queue,
        command_pool: vk::CommandPool,
        descriptor_pool: vk::DescriptorPool,
        descriptor_set_layout: vk::DescriptorSetLayout,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        config: Option<(LayerDescriptor, u32)>,
        kind: VtKind,
        descriptor_set: Option<vk::DescriptorSet>,
    ) -> RendererResult<Self> {
        let required_transfer = vk::FormatFeatureFlags::TRANSFER_DST | vk::FormatFeatureFlags::SAMPLED_IMAGE;
        let supports = |format| unsafe { instance.get_physical_device_format_properties(physical_device, format) }
            .optimal_tiling_features.contains(required_transfer);
        if !kind.atlas_formats().iter().all(|&format| supports(format)) || !supports(VT_PAGE_TABLE_FORMAT) {
            return Err("GPU does not support the required virtual-texture atlas/page-table formats".into());
        }
        let (base_width, base_height, mip_count, requested_slots, layer) = match config {
            Some((layer, budget)) if kind.accepts(layer)
                && layer.base_width > 0 && layer.base_height > 0 && layer.mip_count > 0
                && budget > 0 => (layer.base_width, layer.base_height, kind.streamed_mips(layer), budget, Some(layer)),
            _ => (1, 1, 1, 1, None),
        };
        let max_dim = unsafe { instance.get_physical_device_properties(physical_device).limits.max_image_dimension2_d };
        let max_grid = (max_dim / VT_ATLAS_SIZE).max(1);
        let max_slots = max_grid.saturating_mul(max_grid);
        let slot_budget = requested_slots.min(max_slots).max(1);
        let atlas_cols = if slot_budget <= 1 { 1 } else { (slot_budget as f64).sqrt().ceil() as u32 }.min(max_grid).max(1);
        let atlas_rows = if slot_budget <= 1 { 1 } else { slot_budget.div_ceil(atlas_cols) }.min(max_grid).max(1);
        let atlas_width = if layer.is_some() { atlas_cols * VT_ATLAS_SIZE } else { 4 };
        let atlas_height = if layer.is_some() { atlas_rows * VT_ATLAS_SIZE } else { 4 };
        let page_width = layer.map(|layer| layer.tile_grid(0).map(|grid| grid.0).unwrap_or(1)).unwrap_or(1);
        let page_height = layer.map(|layer| layer.tile_grid(0).map(|grid| grid.1).unwrap_or(1)).unwrap_or(1);
        let tile_stride = (kind.tile_bytes() + 8).div_ceil(16) * 16;
        // Handles start null (destroying a null handle is a no-op), so any
        // failure below can release whatever was created so far.
        let mut vt = Self {
            kind,
            atlases: Vec::new(),
            atlas_cols,
            atlas_rows,
            static_clouds_active: true,
            atlas_sampler: vk::Sampler::null(),
            page_table: ImageAllocation { image: vk::Image::null(), memory: vk::DeviceMemory::null() },
            page_table_view: vk::ImageView::null(),
            page_table_sampler: vk::Sampler::null(),
            params_buffer: vk::Buffer::null(),
            params_memory: vk::DeviceMemory::null(),
            descriptor_set: descriptor_set.unwrap_or_default(),
            params: VtParams {
                base_dimensions_mip_count_enabled: [base_width, base_height, u32::from(mip_count), u32::from(layer.is_some())],
                page_table_dimensions_slots_tile_size: [page_width, page_height, slot_budget, VT_ATLAS_SIZE],
            },
            layer,
            allocator: VtSlotAllocator::new(slot_budget)?,
            staging: None,
            tile_stride,
        };
        let built = (|| -> RendererResult<()> {
            unsafe {
                for &format in kind.atlas_formats() {
                    let atlas = ImageAllocation::create_array(device, memory_properties, format, atlas_width, atlas_height, 1, vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)?;
                    let view = create_image_view(device, atlas.image, format, vk::ImageViewType::TYPE_2D, 1);
                    let view = match view {
                        Ok(view) => view,
                        Err(error) => { atlas.destroy(device); return Err(error); }
                    };
                    vt.atlases.push((atlas, view));
                }
                vt.page_table = ImageAllocation::create_array(device, memory_properties, VT_PAGE_TABLE_FORMAT, page_width, page_height, u32::from(mip_count), vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)?;
                vt.page_table_view = create_image_view(device, vt.page_table.image, VT_PAGE_TABLE_FORMAT, vk::ImageViewType::TYPE_2D_ARRAY, u32::from(mip_count))?;
                vt.atlas_sampler = device.create_sampler(&vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0), None)?;
                vt.page_table_sampler = device.create_sampler(&vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST).min_filter(vk::Filter::NEAREST)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE), None)?;
                let params_size = size_of::<VtParams>() as u64;
                vt.params_buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(params_size).usage(vk::BufferUsageFlags::UNIFORM_BUFFER).sharing_mode(vk::SharingMode::EXCLUSIVE), None)?;
                let requirements = device.get_buffer_memory_requirements(vt.params_buffer);
                let memory_type = find_memory_type(memory_properties, requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)?;
                vt.params_memory = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(memory_type), None)?;
                device.bind_buffer_memory(vt.params_buffer, vt.params_memory, 0)?;
                let mapped = device.map_memory(vt.params_memory, 0, params_size, vk::MemoryMapFlags::empty())?;
                ptr::copy_nonoverlapping((&vt.params as *const VtParams).cast::<u8>(), mapped.cast::<u8>(), size_of::<VtParams>());
                device.unmap_memory(vt.params_memory);
                if descriptor_set.is_none() {
                    let layouts = [descriptor_set_layout];
                    vt.descriptor_set = device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(descriptor_pool).set_layouts(&layouts))?.remove(0);
                }
                let (page_binding, params_binding, atlas_bindings) = kind.bindings();
                let atlas_infos: Vec<_> = vt.atlases.iter().map(|(_, view)| [vk::DescriptorImageInfo::default().sampler(vt.atlas_sampler).image_view(*view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]).collect();
                let page_info = [vk::DescriptorImageInfo::default().sampler(vt.page_table_sampler).image_view(vt.page_table_view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let buffer_info = [vk::DescriptorBufferInfo::default().buffer(vt.params_buffer).offset(0).range(params_size)];
                let mut writes = vec![
                    vk::WriteDescriptorSet::default().dst_set(vt.descriptor_set).dst_binding(page_binding).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&page_info),
                    vk::WriteDescriptorSet::default().dst_set(vt.descriptor_set).dst_binding(params_binding).descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&buffer_info),
                ];
                for (binding, info) in atlas_bindings.iter().zip(&atlas_infos) {
                    writes.push(vk::WriteDescriptorSet::default().dst_set(vt.descriptor_set).dst_binding(*binding).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(info));
                }
                device.update_descriptor_sets(&writes, &[]);
                let atlas_images: Vec<_> = vt.atlases.iter().map(|(atlas, _)| atlas.image).collect();
                initialize_vt_images(device, queue, command_pool, &atlas_images, 1, vt.page_table.image, u32::from(mip_count))?;
                vt.staging = Some(create_vt_staging(device, memory_properties, command_pool, tile_stride * VT_UPLOAD_BATCH as u64)?);
            }
            Ok(())
        })();
        if let Err(error) = built {
            unsafe { vt.destroy(device, command_pool) };
            return Err(error);
        }
        Ok(vt)
    }

    /// Submit up to `VT_UPLOAD_BATCH` already-encoded tiles (each payload is
    /// every layer's 264x264 tile, concatenated) in one command buffer.
    /// Returns the indices of `tiles` that were admitted (a key that already
    /// owns a slot is skipped). Another batch is rejected until `poll_upload`
    /// observes the fence, bounding staging and residency.
    unsafe fn submit_tiles(&mut self, device: &Device, queue: vk::Queue, tiles: &[(TileKey, &[u8])]) -> RendererResult<Vec<usize>> {
        let Some(layer) = self.layer else { return Err("virtual texture is disabled".into()); };
        let tile_bytes = self.kind.tile_bytes();
        if tiles.len() > VT_UPLOAD_BATCH {
            return Err("VT upload batch is larger than its staging".into());
        }
        if tiles.iter().any(|(key, payload)| !layer.contains_key(*key) || key.mip >= self.kind.streamed_mips(layer) || payload.len() as u64 != tile_bytes) {
            return Err("VT tile key or payload size is invalid".into());
        }
        let Some(mut staging) = self.staging.take() else {
            return Err("VT staging must be initialized by the renderer integration hook".into());
        };
        if !staging.pending.is_empty() {
            self.staging = Some(staging);
            return Err("VT upload staging is busy".into());
        }
        let mut admitted = Vec::new();
        let mut uploads = Vec::new();
        for (index, (key, payload)) in tiles.iter().enumerate() {
            let Some(allocation) = self.allocator.request(*key) else { continue };
            let offset = self.tile_stride * uploads.len() as u64;
            ptr::copy_nonoverlapping(payload.as_ptr(), staging.mapped.add(offset as usize), payload.len());
            ptr::copy_nonoverlapping(u32::MAX.to_ne_bytes().as_ptr(), staging.mapped.add((offset + tile_bytes) as usize), 4);
            ptr::copy_nonoverlapping(allocation.slot.to_ne_bytes().as_ptr(), staging.mapped.add((offset + tile_bytes + 4) as usize), 4);
            uploads.push((VtPendingUpload { key: *key, slot: allocation.slot, evicted: allocation.evicted }, offset));
            admitted.push(index);
        }
        if uploads.is_empty() {
            self.staging = Some(staging);
            return Ok(admitted);
        }
        let layer_bytes: Vec<u64> = self.kind.pixel_formats().iter().map(|format| format.encoded_tile_bytes()).collect();
        let result = (|| -> RendererResult<()> {
            device.reset_fences(&[staging.fence])?;
            device.reset_command_buffer(staging.command_buffer, vk::CommandBufferResetFlags::empty())?;
            device.begin_command_buffer(staging.command_buffer, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            let color = |base_layer: u32, layer_count: u32| vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).base_array_layer(base_layer).layer_count(layer_count);
            let page_layers = u32::from(self.kind.streamed_mips(layer));
            let barrier = |image: vk::Image, range: vk::ImageSubresourceRange, to_transfer: bool| {
                let (old, new, src, dst) = if to_transfer {
                    (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::SHADER_READ, vk::AccessFlags::TRANSFER_WRITE)
                } else {
                    (vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ)
                };
                vk::ImageMemoryBarrier::default().old_layout(old).new_layout(new).src_access_mask(src).dst_access_mask(dst).image(image).subresource_range(range)
            };
            let barriers = |to_transfer: bool| -> Vec<vk::ImageMemoryBarrier> {
                let mut list: Vec<_> = self.atlases.iter().enumerate()
                    .filter(|(idx, _)| !(self.kind == VtKind::Static && !self.static_clouds_active && *idx == 1))
                    .map(|(_, (atlas, _))| barrier(atlas.image, color(0, 1), to_transfer)).collect();
                list.push(barrier(self.page_table.image, color(0, page_layers), to_transfer));
                list
            };
            device.cmd_pipeline_barrier(staging.command_buffer, vk::PipelineStageFlags::FRAGMENT_SHADER, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &barriers(true));
            let page_copy = |offset: u64, mip: u16, x: u32, y: u32| vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).base_array_layer(u32::from(mip)).layer_count(1))
                .image_offset(vk::Offset3D { x: x as i32, y: y as i32, z: 0 })
                .image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 });
            for (upload, offset) in &uploads {
                // Invalidate the evicted tile's page before this tile claims
                // its slot; a later tile in the batch never takes a pending slot.
                if let Some(evicted) = upload.evicted {
                    let (old_x, old_y) = key_page(layer, evicted);
                    device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.page_table.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[page_copy(offset + tile_bytes, evicted.mip, old_x, old_y)]);
                }
                let col = upload.slot % self.atlas_cols;
                let row = upload.slot / self.atlas_cols;
                let mut layer_offset = *offset;
                for (idx, ((atlas, _), bytes)) in self.atlases.iter().zip(&layer_bytes).enumerate() {
                    if !(self.kind == VtKind::Static && !self.static_clouds_active && idx == 1) {
                        let copy = vk::BufferImageCopy::default().buffer_offset(layer_offset)
                            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).base_array_layer(0).layer_count(1))
                            .image_offset(vk::Offset3D { x: (col * VT_ATLAS_SIZE) as i32, y: (row * VT_ATLAS_SIZE) as i32, z: 0 })
                            .image_extent(vk::Extent3D { width: VT_ATLAS_SIZE, height: VT_ATLAS_SIZE, depth: 1 });
                        device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, atlas.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[copy]);
                    }
                    layer_offset += bytes;
                }
                let (page_x, page_y) = key_page(layer, upload.key);
                device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.page_table.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[page_copy(offset + tile_bytes + 4, upload.key.mip, page_x, page_y)]);
            }
            device.cmd_pipeline_barrier(staging.command_buffer, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &barriers(false));
            device.end_command_buffer(staging.command_buffer)?;
            let command_buffers = [staging.command_buffer];
            device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&command_buffers)], staging.fence)?;
            Ok(())
        })();
        if let Err(error) = result {
            for (upload, _) in &uploads {
                self.allocator.cancel_pending(upload.slot, upload.key, upload.evicted);
            }
            self.staging = Some(staging);
            return Err(error);
        }
        staging.pending = uploads.into_iter().map(|(upload, _)| upload).collect();
        self.staging = Some(staging);
        Ok(admitted)
    }

    /// Poll the batch fence. Returns the committed uploads when ready.
    unsafe fn poll_upload(&mut self, device: &Device) -> RendererResult<Option<Vec<VtPendingUpload>>> {
        let Some(staging) = self.staging.as_mut() else { return Ok(None); };
        if staging.pending.is_empty() {
            return Ok(None);
        }
        match device.get_fence_status(staging.fence) {
            Ok(true) => {
                let pending = std::mem::take(&mut staging.pending);
                for upload in &pending {
                    if !self.allocator.mark_resident(upload.slot, upload.key) {
                        return Err("VT upload fence completed for an unexpected allocator state".into());
                    }
                }
                Ok(Some(pending))
            }
            Ok(false) | Err(vk::Result::NOT_READY) => Ok(None),
            Err(error) => {
                for upload in std::mem::take(&mut staging.pending) {
                    self.allocator.cancel_pending(upload.slot, upload.key, upload.evicted);
                }
                Err(error.into())
            }
        }
    }

    /// For `VtKind::Static`, shrinks the unused NASA clouds atlas (binding 6)
    /// to a 4x4 dummy while `CloudLook::Unreal` is active, freeing ~12-22 MiB VRAM.
    /// Caller must ensure no output command buffer is reading set 1.
    unsafe fn set_static_clouds_active(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        queue: vk::Queue,
        command_pool: vk::CommandPool,
        active: bool,
    ) -> RendererResult<()> {
        if self.kind != VtKind::Static || self.layer.is_none() || self.static_clouds_active == active || self.atlases.len() < 2 {
            return Ok(());
        }
        if let Some(staging) = self.staging.as_ref() {
            let _ = device.wait_for_fences(&[staging.fence], true, u64::MAX);
        }
        let (w, h) = if active { (self.atlas_cols * VT_ATLAS_SIZE, self.atlas_rows * VT_ATLAS_SIZE) } else { (4, 4) };
        let format = vk::Format::BC4_UNORM_BLOCK;
        let atlas = ImageAllocation::create_array(
            device, memory_properties, format, w, h, 1,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
        )?;
        let view = match create_image_view(device, atlas.image, format, vk::ImageViewType::TYPE_2D, 1) {
            Ok(v) => v,
            Err(err) => { atlas.destroy(device); return Err(err); }
        };
        let command = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))?[0];
        let fence = device.create_fence(&vk::FenceCreateInfo::default(), None)?;
        let init = (|| -> RendererResult<()> {
            device.begin_command_buffer(command, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
            let barrier = vk::ImageMemoryBarrier::default()
                .old_layout(vk::ImageLayout::UNDEFINED).new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_access_mask(vk::AccessFlags::empty()).dst_access_mask(vk::AccessFlags::SHADER_READ)
                .image(atlas.image).subresource_range(range);
            device.cmd_pipeline_barrier(command, vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
            device.end_command_buffer(command)?;
            device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&[command])], fence)?;
            device.wait_for_fences(&[fence], true, u64::MAX)?;
            Ok(())
        })();
        device.destroy_fence(fence, None);
        device.free_command_buffers(command_pool, &[command]);
        if let Err(err) = init {
            device.destroy_image_view(view, None);
            atlas.destroy(device);
            return Err(err);
        }
        let (old_atlas, old_view) = std::mem::replace(&mut self.atlases[1], (atlas, view));
        device.destroy_image_view(old_view, None);
        old_atlas.destroy(device);
        let info = [vk::DescriptorImageInfo::default()
            .sampler(self.atlas_sampler).image_view(self.atlases[1].1)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        device.update_descriptor_sets(&[vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set).dst_binding(6)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)], &[]);
        self.static_clouds_active = active;
        Ok(())
    }

    unsafe fn destroy(&mut self, device: &Device, command_pool: vk::CommandPool) {
        if let Some(staging) = self.staging.take() { device.unmap_memory(staging.memory); device.destroy_fence(staging.fence, None); device.free_command_buffers(command_pool, &[staging.command_buffer]); device.destroy_buffer(staging.buffer, None); device.free_memory(staging.memory, None); }
        device.destroy_sampler(self.atlas_sampler, None);
        for (atlas, view) in self.atlases.drain(..) {
            device.destroy_image_view(view, None);
            atlas.destroy(device);
        }
        device.destroy_sampler(self.page_table_sampler, None); device.destroy_image_view(self.page_table_view, None); device.destroy_image(self.page_table.image, None); device.free_memory(self.page_table.memory, None);
        device.destroy_buffer(self.params_buffer, None); device.free_memory(self.params_memory, None);
    }
}

/// Commit a finished upload batch, then submit the next one (up to
/// `VT_UPLOAD_BATCH` tiles the I/O worker has read).
fn pump_vt_uploads(
    streamer: &mut VirtualTextureStreamer,
    texture: &mut VirtualTexture,
    pending: &mut Vec<UploadJob>,
    device: &Device,
    queue: vk::Queue,
) -> RendererResult<()> {
    if let Some(completed) = unsafe { texture.poll_upload(device)? } {
        let jobs = std::mem::take(pending);
        if jobs.len() != completed.len() || jobs.iter().zip(&completed).any(|(job, upload)| job.key != upload.key) {
            return Err("VT upload batch completed for the wrong tiles".into());
        }
        let now = Instant::now();
        // Commit the whole batch even if one record fails: it is on the GPU.
        let mut first_error = None;
        for (job, upload) in jobs.iter().zip(&completed) {
            if let Some(evicted) = upload.evicted {
                streamer.residency_mut().remove(evicted);
            }
            if let Err(error) = streamer.mark_uploaded(job, now) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            return Err(error.into());
        }
    }
    let mut closed = None;
    if pending.is_empty() {
        // A tile can be requested again while its first upload is still
        // on the GPU; drop such duplicates instead of failing the frame.
        // A closed worker still lets the tiles already read upload.
        let mut batch: Vec<UploadJob> = Vec::new();
        while batch.len() < VT_UPLOAD_BATCH {
            let job = match streamer.poll_one() {
                Ok(Some(job)) => job,
                Ok(None) => break,
                Err(error) => {
                    closed = Some(error);
                    break;
                }
            };
            if !texture.allocator.holds(job.key) && !batch.iter().any(|queued| queued.key == job.key) {
                batch.push(job);
            }
        }
        if !batch.is_empty() {
            let tiles: Vec<(TileKey, &[u8])> = batch.iter().map(|job| (job.key, job.payload.as_slice())).collect();
            let admitted = unsafe { texture.submit_tiles(device, queue, &tiles)? };
            drop(tiles);
            let mut admitted = admitted.into_iter().peekable();
            *pending = batch.into_iter().enumerate()
                .filter_map(|(index, job)| admitted.next_if_eq(&index).is_some().then_some(job))
                .collect();
        }
    }
    match closed {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

fn key_page(layer: LayerDescriptor, key: TileKey) -> (u32, u32) {
    let (tiles_x, tiles_y) = layer.tile_grid(key.mip).unwrap_or((1, 1));
    (key.x.min(tiles_x.saturating_sub(1)), key.y.min(tiles_y.saturating_sub(1)))
}

unsafe fn create_vt_staging(
    device: &Device,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    command_pool: vk::CommandPool,
    capacity: vk::DeviceSize,
) -> RendererResult<VtUploadStaging> {
    let buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(capacity).usage(vk::BufferUsageFlags::TRANSFER_SRC).sharing_mode(vk::SharingMode::EXCLUSIVE), None)?;
    let requirements = device.get_buffer_memory_requirements(buffer);
    let memory_type = match find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) {
        Ok(index) => index,
        Err(error) => { device.destroy_buffer(buffer, None); return Err(error); }
    };
    let memory = match device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(memory_type), None) {
        Ok(memory) => memory,
        Err(error) => { device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    if let Err(error) = device.bind_buffer_memory(buffer, memory, 0) {
        device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into());
    }
    let mapped = match device.map_memory(memory, 0, capacity, vk::MemoryMapFlags::empty()) {
        Ok(mapped) => mapped.cast::<u8>(),
        Err(error) => { device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    let command_buffer = match device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1)) {
        Ok(mut buffers) => buffers.remove(0),
        Err(error) => { device.unmap_memory(memory); device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    let fence = match device.create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None) {
        Ok(fence) => fence,
        Err(error) => { device.unmap_memory(memory); device.free_command_buffers(command_pool, &[command_buffer]); device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    Ok(VtUploadStaging { buffer, memory, mapped, command_buffer, fence, pending: Vec::new() })
}

fn create_image_view(device: &Device, image: vk::Image, format: vk::Format, view_type: vk::ImageViewType, layers: u32) -> RendererResult<vk::ImageView> {
    let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(layers);
    Ok(unsafe { device.create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(view_type).format(format).subresource_range(range), None)? })
}

unsafe fn initialize_vt_images(
    device: &Device,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    atlases: &[vk::Image],
    atlas_layers: u32,
    page_table: vk::Image,
    page_layers: u32,
) -> RendererResult<()> {
    let command = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))?[0];
    let fence = device.create_fence(&vk::FenceCreateInfo::default(), None)?;
    let result = (|| -> RendererResult<()> {
        device.begin_command_buffer(command, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
        let atlas_range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(atlas_layers);
        let page_range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(page_layers);
        let transition = |image: vk::Image, range: vk::ImageSubresourceRange, old, new, src, dst| vk::ImageMemoryBarrier::default()
            .old_layout(old).new_layout(new).src_access_mask(src).dst_access_mask(dst).image(image).subresource_range(range);
        let mut to_transfer: Vec<_> = atlases.iter().map(|&atlas| transition(atlas, atlas_range, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE)).collect();
        to_transfer.push(transition(page_table, page_range, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE));
        device.cmd_pipeline_barrier(command, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &to_transfer);
        let page_clear = vk::ClearColorValue { uint32: [u32::MAX, 0, 0, 0] };
        device.cmd_clear_color_image(command, page_table, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &page_clear, &[page_range]);
        let mut to_sampled: Vec<_> = atlases.iter().map(|&atlas| transition(atlas, atlas_range, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ)).collect();
        to_sampled.push(transition(page_table, page_range, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ));
        device.cmd_pipeline_barrier(command, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &to_sampled);
        device.end_command_buffer(command)?;
        let commands = [command];
        device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&commands)], fence)?;
        device.wait_for_fences(&[fence], true, u64::MAX)?;
        Ok(())
    })();
    device.destroy_fence(fence, None);
    device.free_command_buffers(command_pool, &[command]);
    result
}

struct StagingBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
}

struct ImageAllocation {
    image: vk::Image,
    memory: vk::DeviceMemory,
}

#[derive(Clone, Copy)]
struct StarTextureResources {
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    max_image_dimension: u32,
    srgb_format_features: vk::FormatFeatureFlags,
    bc1_format_features: vk::FormatFeatureFlags,
    bc3_format_features: vk::FormatFeatureFlags,
    bc4_format_features: vk::FormatFeatureFlags,
    linear_format_features: vk::FormatFeatureFlags,
    /// 0 when sampler anisotropy is unavailable.
    max_anisotropy: f32,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    descriptor_pool: vk::DescriptorPool,
    descriptor_set_layout: vk::DescriptorSetLayout,
}

// A fence or acquire wait that takes longer than this is anomalous: a healthy
// idle frame finishes in ~0.2 ms of CPU time and its fence clears long before
// the next frame's wait begins. Everything between this threshold and the 3 s
// bounded cap used to be a silent zone - the compositor or driver could starve
// the sync object for multi-second bursts (observed on NVIDIA + Hyprland
// explicit sync: no pending GPU work, fence signals late, restart fixes it)
// and leave no trace. Slow waits are now logged, and a run of them forces a
// swapchain rebuild so the session self-heals the way a restart would.
const SLOW_WAIT_THRESHOLD_MS: f32 = 250.0;
const SELF_HEAL_CONSECUTIVE_SLOW_WAITS: u32 = 3;

#[derive(Debug, Default)]
struct SlowWaitTracker {
    consecutive_slow: u32,
    // Set when the tracker trips; render() recreates the swapchain once and
    // clears it.
    self_heal_requested: bool,
}

impl SlowWaitTracker {
    /// Returns true when this individual wait exceeded the slow threshold.
    fn record(&mut self, wait_ms: f32) -> bool {
        let slow = wait_ms >= SLOW_WAIT_THRESHOLD_MS;
        if slow {
            self.consecutive_slow += 1;
            if self.consecutive_slow >= SELF_HEAL_CONSECUTIVE_SLOW_WAITS {
                self.self_heal_requested = true;
            }
        } else {
            self.consecutive_slow = 0;
        }
        slow
    }

    fn take_self_heal(&mut self) -> bool {
        std::mem::take(&mut self.self_heal_requested)
    }
}

/// How much of an output the next frame has to draw.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum OutputView {
    /// Everything (also the state of an output nothing is known about).
    #[default]
    Full,
    /// Only these rectangles (output pixels, x y width height): the rest
    /// lies under opaque windows and keeps the last complete frame.
    Region(Vec<[i32; 4]>),
    /// Nothing can be seen: the frame is skipped.
    Hidden,
}

/// EARTH_NATIVE_DEBUG_VIEW="x,y,w,h;x,y,w,h": every output redraws only
/// these rectangles (output pixels) on most frames, whatever windows cover
/// it. For tests of the partial frame: a still scene must come out exactly
/// as when drawn whole, with no seam where fresh and kept pixels meet.
fn forced_view() -> Option<&'static [[i32; 4]]> {
    static VIEW: std::sync::OnceLock<Option<Vec<[i32; 4]>>> = std::sync::OnceLock::new();
    VIEW.get_or_init(|| {
        let text = env::var("EARTH_NATIVE_DEBUG_VIEW").ok()?;
        let rects: Vec<[i32; 4]> = text.split(';').filter_map(|rect| {
            let values: Vec<i32> = rect.split(',').filter_map(|value| value.trim().parse().ok()).collect();
            <[i32; 4]>::try_from(values).ok()
        }).collect();
        (!rects.is_empty()).then_some(rects)
    }).as_deref()
}
/// As on a desktop, where what windows cover is redrawn once a second.
const FORCED_VIEW_WHOLE_EVERY: u32 = 30;

/// More rectangles than this are drawn as their bounding box.
const MAX_VIEW_RECTS: usize = 24;
/// Drawn around each visible rectangle: the edge pixels' neighbours (bloom
/// and the bilinear scene sampler read them) stay fresh as well.
const VIEW_RECT_MARGIN_PX: i32 = 8;

/// The scene-raster scissors of a partial frame: the visible rectangles, each
/// widened by `margin`, clipped to `bounds` (scene pixels). No two of them
/// overlap: the Earth pass adds its light to the sky, and what it drew twice
/// (the aurora where the gaps beside and below a window meet) shone twice as
/// bright, in every frame but the whole one of each second.
fn view_scissors(rects: &[[i32; 4]], margin: i32, output: vk::Extent2D, scene: vk::Extent2D, bounds: vk::Rect2D) -> Vec<vk::Rect2D> {
    let clip = |rect: vk::Rect2D| {
        let left = rect.offset.x.max(bounds.offset.x);
        let top = rect.offset.y.max(bounds.offset.y);
        let right = (rect.offset.x + rect.extent.width as i32).min(bounds.offset.x + bounds.extent.width as i32);
        let bottom = (rect.offset.y + rect.extent.height as i32).min(bounds.offset.y + bounds.extent.height as i32);
        (right > left && bottom > top).then(|| vk::Rect2D {
            offset: vk::Offset2D { x: left, y: top },
            extent: vk::Extent2D { width: (right - left) as u32, height: (bottom - top) as u32 },
        })
    };
    let widened = |[x, y, width, height]: [i32; 4]| vk::Rect2D {
        offset: vk::Offset2D { x: x - margin, y: y - margin },
        extent: vk::Extent2D {
            width: (width + 2 * margin).max(0) as u32,
            height: (height + 2 * margin).max(0) as u32,
        },
    };
    let mut scissors: Vec<vk::Rect2D> = if rects.len() > MAX_VIEW_RECTS {
        let left = rects.iter().map(|r| r[0]).min().unwrap_or(0);
        let top = rects.iter().map(|r| r[1]).min().unwrap_or(0);
        let right = rects.iter().map(|r| r[0] + r[2]).max().unwrap_or(0);
        let bottom = rects.iter().map(|r| r[1] + r[3]).max().unwrap_or(0);
        vec![widened([left, top, right - left, bottom - top])]
    } else {
        rects.iter().copied().map(widened).collect()
    };
    scissors.iter_mut().for_each(|rect| *rect = scaled_render_scissor(*rect, output, scene));
    disjoint(&scissors.into_iter().filter_map(clip).collect::<Vec<_>>())
}

/// The same area as `rects`, in rectangles that do not overlap.
fn disjoint(rects: &[vk::Rect2D]) -> Vec<vk::Rect2D> {
    let sides = |rect: &vk::Rect2D| {
        let vk::Rect2D { offset, extent } = *rect;
        (offset.x, offset.y, offset.x + extent.width as i32, offset.y + extent.height as i32)
    };
    let mut edges: Vec<i32> = rects.iter().map(sides).flat_map(|(_, top, _, bottom)| [top, bottom]).collect();
    edges.sort_unstable();
    edges.dedup();
    let mut out: Vec<vk::Rect2D> = Vec::with_capacity(rects.len());
    for band in edges.windows(2) {
        let (top, bottom) = (band[0], band[1]);
        let mut spans: Vec<(i32, i32)> = rects.iter().map(sides)
            .filter(|&(_, y0, _, y1)| y0 <= top && y1 >= bottom)
            .map(|(x0, _, x1, _)| (x0, x1))
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<(i32, i32)> = Vec::with_capacity(spans.len());
        for (left, right) in spans {
            match merged.last_mut() {
                Some(last) if left <= last.1 => last.1 = last.1.max(right),
                _ => merged.push((left, right)),
            }
        }
        for (left, right) in merged {
            // Grow the rectangle above when it spans the same columns.
            match out.iter_mut().find(|above| { let (x0, _, x1, y1) = sides(above); (x0, x1, y1) == (left, right, top) }) {
                Some(above) => above.extent.height += (bottom - top) as u32,
                None => out.push(vk::Rect2D {
                    offset: vk::Offset2D { x: left, y: top },
                    extent: vk::Extent2D { width: (right - left) as u32, height: (bottom - top) as u32 },
                }),
            }
        }
    }
    out
}

struct OutputTarget {
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
    /// Internal scene resolution; the camera stage still fills `extent`.
    scene_extent: vk::Extent2D,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    command_buffers: Vec<vk::CommandBuffer>,
    image_available: vk::Semaphore,
    // Presentation may still be waiting on a binary semaphore after the
    // graphics fence signals. Associate each signal semaphore with one image
    // and only reuse it after that image has been acquired again.
    render_finished: Vec<vk::Semaphore>,
    in_flight: vk::Fence,
    needs_recreate: bool,
    viewport: LogicalRect,
    debug_capture: Option<DebugCapture>,
    output_name: String,
    capture_supported: bool,
    // Slot in DeviceState::timestamp_pool owned by this output.
    query_base: Option<u32>,
    /// Raw ticks each stage of the last measured picture took: cloud
    /// pre-pass, stars, Earth, camera stage.
    /// Multiply by DeviceState::timestamp_period_ns.
    last_gpu_ticks: [u64; 4],
    // Sample every N submissions, read after that submission's fence signals.
    query_clock: u32,
    /// Submissions of the picture being timed (0: none).
    query_pending: u32,
    slow_waits: SlowWaitTracker,
    /// Scene-referred radiance target of the camera stage (created on first
    /// render, once the pipeline exists; rebuilt with the extent).
    hdr: Option<HdrTarget>,
    /// The cloud pre-pass's layer at the scene raster (rebuilt with it).
    cloud: Option<CloudLayer>,
    /// The bodies the star pass draws this frame and the drawn body's
    /// parameters (set 3), then the same for each other globe.
    bodies: Vec<BodyPointsBuffer>,
    /// Exposure metering of the last completed frame.
    last_meter: Option<post::MeterReading>,
    /// The failure last logged for this output, so a persistent error is
    /// reported once per change instead of every frame.
    failure: Option<String>,
    /// The last failure was VK_ERROR_SURFACE_LOST_KHR.
    surface_lost: bool,
    /// What of this output can be seen (`Renderer::set_output_view`).
    view: OutputView,
    /// The scene target holds a complete earlier frame, so a frame may
    /// redraw only part of it.
    scene_complete: bool,
    /// Scene pixels the last frame drew, of the scene raster's total.
    drawn_share: f32,
    /// Earliest next swapchain rebuild after a failed one.
    retry_at: Option<Instant>,
    /// Bits a channel of the monitor (`Renderer::set_output_depth`).
    depth: u32,
    /// Finished pictures and what shows the moments between them
    /// (between.rs); None until the first still is asked for.
    stills: Option<Stills>,
    /// One command buffer per submission of a still.
    still_commands: Vec<vk::CommandBuffer>,
    /// What the still being drawn covers (None: all of it), and how far
    /// around each rectangle.
    still_view: Option<Vec<[i32; 4]>>,
    still_margin: i32,
    /// Sensor noise the stills leave to the frames shown.
    still_grain: f32,
    /// Stills begun aside from the pixels' centres so far.
    still_clock: u32,
    /// The frames shown between stills, each with its own sync objects.
    shows: Vec<ShowSlot>,
    show_clock: u32,
    /// The slot whose frame carries a timing, and the last one read (ticks).
    show_timed: Option<usize>,
    last_show_ticks: u64,
    /// Swapchain images that must be drawn whole before a part of them may.
    stale_images: Vec<bool>,
}

/// A frame shown between stills: its commands, and the semaphore and fence
/// it waits for and signals.
struct ShowSlot {
    commands: vk::CommandBuffer,
    acquired: vk::Semaphore,
    done: vk::Fence,
}

/// Where a rendered picture goes.
#[derive(Clone, Copy)]
enum Goal {
    /// To the screen, at once.
    Screen,
    /// Into one of the output's stills, in `steps` submissions of which this
    /// is number `step`: a strip of the scene each and, when there is more
    /// than one, the camera stage last. Between them the frames on show and
    /// the compositor get their turn on the GPU.
    Still { shot: Shot, step: u32, plan: StillPlan },
}

/// How a still is to be drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StillPlan {
    /// Submissions it is split into.
    pub steps: u32,
    /// All of it, also what windows cover.
    pub whole: bool,
    /// Sampled a fraction of a pixel aside from its neighbours, for frames
    /// made of several (`between::aside`).
    pub aside: bool,
    /// How far the picture moves while this still is in use (px): drawn that
    /// much further around what shows.
    pub reach_px: f32,
}

/// A still being drawn (`Renderer::begin_still`).
struct StillJob {
    output_id: u32,
    uniforms: FrameUniforms,
    camera: CameraSettings,
    body_selector: f32,
    shot: Shot,
    step: u32,
    plan: StillPlan,
}

/// What became of a frame asked for with `Renderer::show`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// It is on its way to the screen.
    Yes,
    /// No still covers that moment, or all of what is to be seen of it: draw
    /// one first.
    NoStill,
    /// The compositor or the GPU was not ready for another frame.
    Skipped,
}

/// How long to wait for the compositor to hand back a swapchain image (see
/// `OutputTarget::acquire`).
const ACQUIRE_TIMEOUT_NS: u64 = 2_000_000;
/// Frames between stills that may be queued on the GPU at once.
const SHOW_SLOTS: u32 = 4;

/// Back-off between swapchain rebuild attempts of a failing output.
const OUTPUT_RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// Per-frame camera state shared by every output.
#[derive(Clone, Copy)]
struct CameraSettings {
    preexposure: f32,
    /// The night series' exposure in EV (ExposureController::night_ev),
    /// packed beside the weather flag (`night_lane`).
    night_ev: f32,
    post: PostFrame,
}

/// The aurora's display gain (material_state.z; earth_textured.frag
/// aurora_display_gain). It stands for the long exposures of moonless aurora
/// photography, which the camera's EV 19 cap cannot reach: with no Moon a
/// storm fills the frame green (ISS075-E-236701, Kp 7, new Moon). Under a
/// high Moon the camera is exposed for moonlit cloud and the aurora takes
/// about its physical share: ISS075-E-35551 (Kp 5.7, gibbous Moon 32 degrees
/// up) shows bright cloud under a green tint ~1/10 of the limb band, where
/// the full gain buried the cloud under a uniform green glow. It falls with
/// the moonlight at the camera's nadir (sunlight units) to x3 there.
const AURORA_GAIN: f32 = 150.0;
const AURORA_MOONLIT_REFERENCE: f32 = 8.4e-9;

/// Bit of `material_state.x`: the max look's aurora layers hold this picture's.
const AURORA_DRAWN: f32 = 4096.0;
/// The geomagnetic pole in the shaders' frame, how far from it the oval comes
/// (sine) and the height the curtains end at, as in unreal_aurora.glsl.
const AURORA_DIPOLE: [f32; 3] = [0.04677, 0.15109, 0.98741];
const AURORA_REACH: f32 = 0.49;
const AURORA_TOP_KM: f32 = 321.0;

/// Whether the max look's aurora can be in a picture taken from `camera`: over
/// the night side (`unreal_aurora_recorded`), with a part of either oval above
/// the horizon. Without one the picture skips the aurora's pass.
fn aurora_in_view(camera: [f32; 3], sun: [f32; 3]) -> bool {
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let distance = dot(camera, camera).sqrt().max(1.0e-6);
    let sun_height = dot(camera, sun) / (distance * dot(sun, sun).sqrt().max(1.0e-6));
    if sun_height >= 0.08 {
        return false;
    }
    let dip = |radii: f32| (1.0 / radii.max(1.0)).acos();
    let reach = AURORA_REACH.asin()
        + dip(distance / REFERENCE_SURFACE_RADIUS)
        + dip(1.0 + AURORA_TOP_KM / crate::atmosphere::EARTH_RADIUS_KM);
    let from_pole = (dot(camera, AURORA_DIPOLE).abs() / distance).min(1.0).acos();
    from_pole < reach
}

fn aurora_display_gain(nadir_moonlight: f32) -> f32 {
    (AURORA_GAIN / (1.0 + nadir_moonlight.max(0.0) / AURORA_MOONLIT_REFERENCE)).max(2.0)
}

/// Moonlight at the camera's nadir from a shader frame, as the shader sees
/// it (moonlight_scale x the Moon's elevation there).
fn nadir_moonlight(frame: &ShaderFrame) -> f32 {
    let camera = [frame.camera_position_distance[0], frame.camera_position_distance[1], frame.camera_position_distance[2]];
    let moon = [frame.camera_forward[3], frame.camera_right[3], frame.camera_up[3]];
    let length = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1.0e-9);
    let mu = (camera[0] * moon[0] + camera[1] * moon[1] + camera[2] * moon[2]) / (length(camera) * length(moon));
    let a = frame.celestial_state[2].to_degrees();
    let phase_law = 10f32.powf(-0.4 * (0.026 * a + 4.0e-9 * a.powi(4)));
    let distance_ratio = 60.27 / frame.celestial_distances[1].max(1.0);
    2.5e-6 * phase_law * distance_ratio * distance_ratio * mu.max(0.0)
}

/// The night side drawn under the night series, as cosma.'s "Orbit" shows
/// it in a view like the user's ISS camera (~38 degrees down, horizon near
/// the top; 2026-11-06): its moonlit desert read 0.118-0.125 sRGB (green)
/// where this drew 0.16-0.17, its lit pixels' median 0.15-0.23 against
/// 0.25-0.43, with the lights-to-ground ratio already alike (0.075-0.106
/// against 0.074). Half a stop, on ground, cloud, city light and lightning;
/// the aurora is compensated (`aurora_display_gain`'s lane) and the airglow
/// and stars have their own gains, so the sky is unchanged. A night series
/// keyed by city light (a city filling a long lens: Chicago at 12 degrees,
/// night EV 13.7, matched to ISS075-E-106201) keeps its full brightness.
const NIGHT_SIDE_SCALE: f32 = 0.7;

fn night_side_scale(night_ev: f32) -> f32 {
    let t = (night_ev - 14.0).clamp(0.0, 1.0);
    1.0 + (NIGHT_SIDE_SCALE - 1.0) * t * t * (3.0 - 2.0 * t)
}

/// How far past the night series the camera may open before the night side
/// is held: a moonless frame meters on black ground and opens to EV 19,
/// which drove every light 3 stops over a moonlit frame's into the shoulder
/// (the Nile valley a solid white band where "The Blue Pearl III" shows a
/// string of villages). Held at 0.5 stop past the series (EV 16.5): the
/// video's moonless India and Nile sequences are exposed a stop under the
/// former EV 17.5 hold (lit median 0.044-0.052 and 0.12 against 0.134 and
/// 0.34 here), their cores below the film shoulder (brightest 0.5 % ~15x the
/// 95th percentile, here 8x), so villages stand apart (3-10 % of the peak:
/// 9-11 % of pixels, here 21 %). Moonlit frames (EV 15.4-16.5) are not held.
const NIGHT_HOLD: f32 = 1.4;
/// The hold before 2026-11-06 (EV 17.5), which the aurora keeps.
const AURORA_NIGHT_HOLD: f32 = 2.8;

/// material_state.y: the night side's display gain over the camera's
/// exposure (earth_textured.frag night_gain), its sign the weather-valid
/// flag: the night series over the camera, held `NIGHT_HOLD` past it (as
/// lightning always was), times `night_side_scale`.
fn night_lane(weather_flag: f32, night_ev: f32, preexposure: f32) -> f32 {
    let ratio = (night_ev.exp2() / preexposure.max(1.0e-6)).clamp(1.0e-6, 1.0e9);
    let gain = ratio.max(1.0) * (NIGHT_HOLD * ratio).min(1.0) * night_side_scale(night_ev);
    if weather_flag > 0.5 { gain } else { -gain }
}

/// The aurora rides on the night gain (earth_textured.frag night_sky) but
/// keeps the display brightness it was calibrated with: this factor on its
/// lane undoes the night-side scale and the lower hold.
fn aurora_night_compensation(night_ev: f32, preexposure: f32) -> f32 {
    let ratio = (night_ev.exp2() / preexposure.max(1.0e-6)).clamp(1.0e-6, 1.0e9);
    (AURORA_NIGHT_HOLD * ratio).min(1.0) / ((NIGHT_HOLD * ratio).min(1.0) * night_side_scale(night_ev))
}

struct DebugCapture {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    capacity: vk::DeviceSize,
    monitor_name: String,
    output_name: String,
    pixel_order: PixelOrder,
    /// The buffer holds `DEEP_FORMAT` pixels.
    deep: bool,
    pending: bool,
    last_written: Option<Instant>,
    periodic: bool,
    resume_scene: Option<String>,
}

/// `DEEP_FORMAT` pixels as 8-bit RGBA.
fn narrowed(pixels: &[u8]) -> Vec<u8> {
    pixels.chunks_exact(4).flat_map(|pixel| {
        let packed = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
        let channel = |shift: u32| (((packed >> shift & 0x3ff) * 255 + 511) / 1023) as u8;
        [channel(0), channel(10), channel(20), 255]
    }).collect()
}

impl DebugCapture {
    fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
        format: vk::Format,
        monitor_name: &str,
        scene_name: &str,
    ) -> RendererResult<Self> {
        let pixel_order = match format {
            vk::Format::B8G8R8A8_SRGB | vk::Format::B8G8R8A8_UNORM => PixelOrder::Bgra,
            vk::Format::R8G8B8A8_SRGB | vk::Format::R8G8B8A8_UNORM => PixelOrder::Rgba,
            // Ten bits a channel, red lowest: narrowed when it is written.
            DEEP_FORMAT => PixelOrder::Rgba,
            _ => return Err("debug screenshot readback requires an 8 or 10-bit RGB swapchain".into()),
        };
        let capacity = u64::from(extent.width)
            .checked_mul(u64::from(extent.height))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("debug screenshot buffer size overflows")?;
        let buffer = unsafe {
            device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(capacity)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?
        };
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let memory_type = match find_readback_memory_type(
            memory_properties,
            requirements.memory_type_bits,
        ) {
            Ok(memory_type) => memory_type,
            Err(error) => {
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(error);
            }
        };
        let memory = match unsafe {
            device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(memory_type),
                None,
            )
        } {
            Ok(memory) => memory,
            Err(error) => {
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(error.into());
            }
        };
        if let Err(error) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
            }
            return Err(error.into());
        }
        Ok(Self {
            buffer,
            memory,
            capacity,
            monitor_name: monitor_name.to_owned(),
            output_name: format!("scene-{scene_name}-{monitor_name}"),
            pixel_order,
            deep: format == DEEP_FORMAT,
            pending: true,
            last_written: None,
            periodic: true,
            resume_scene: None,
        })
    }

    fn is_due(&self) -> bool {
        self.pending || (self.periodic && self.last_written
            .map(|last_written| last_written.elapsed() >= DEBUG_CAPTURE_INTERVAL)
            .unwrap_or(true))
    }

    fn set_scene(&mut self, scene_name: &str) {
        self.output_name = format!("scene-{scene_name}-{}", self.monitor_name);
        self.pending = true;
        self.last_written = None;
    }

    unsafe fn write_jpeg(
        &mut self,
        device: &Device,
        extent: vk::Extent2D,
        scene_extent: vk::Extent2D,
        uniforms: FrameUniforms,
        body_selector: f32,
        viewport: LogicalRect,
    ) -> RendererResult<bool> {
        let mapped = device.map_memory(
            self.memory,
            0,
            self.capacity,
            vk::MemoryMapFlags::empty(),
        )?;
        let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), self.capacity as usize);
        let pixels = if self.deep { narrowed(bytes) } else { bytes.to_vec() };
        device.unmap_memory(self.memory);
        if !debug_capture::submit_frame(&self.output_name, extent.width, extent.height,
            pixels, self.pixel_order, serde_json::json!({"uniforms": uniforms,
                "body_id": body_selector, "viewport": viewport,
                // The internal scene raster (EARTH_NATIVE_RENDER_SCALE).
                "scene_extent": [scene_extent.width, scene_extent.height],
                "body_radius_km": crate::body::Body::from_index(body_selector as usize).unwrap_or_default().equatorial_radius_km(),
                "camera_altitude_km": (uniforms.camera_distance as f64 / SCENE_EARTH_RADIUS as f64 - 1.0)
                    * crate::body::Body::from_index(body_selector as usize).unwrap_or_default().equatorial_radius_km(),
                "pixel_order": format!("{:?}", self.pixel_order),
                "scene_surface_radius": SCENE_EARTH_RADIUS,
                "cloud_altitude_km": crate::atmosphere::CLOUD_ALTITUDE_KM,
                "solar_irradiance_w_m2": crate::astronomy::solar_irradiance_w_m2(
                    uniforms.sun_distance_earth_radii as f64 * crate::astronomy::EARTH_EQUATORIAL_RADIUS_KM),
                "earth_radius_km": crate::astronomy::EARTH_EQUATORIAL_RADIUS_KM}))? {
            return Ok(false);
        }
        self.pending = false;
        self.last_written = Some(Instant::now());
        Ok(true)
    }

    unsafe fn destroy(&self, device: &Device) {
        device.destroy_buffer(self.buffer, None);
        device.free_memory(self.memory, None);
    }
}

impl Renderer {
    /// Read back the next rendered frame on every output without entering debug mode.
    /// Normal operation allocates no capture buffer; successful one-shot buffers
    /// are released only after their submission fence has signaled.
    pub fn capture_frame(&mut self) -> RendererResult<serde_json::Value> {
        let device = self.device.as_ref().ok_or("no Vulkan device")?;
        if self.outputs.is_empty() { return Err("no configured outputs".into()); }
        if self.all_outputs_suspended() { return Err("all outputs are asleep".into()); }
        if self.outputs.iter().filter(|(id, _)| !self.suspended_outputs.contains(id)).any(|(_, target)| !target.capture_supported || !target.is_live()
            || target.debug_capture.as_ref().is_some_and(|capture| !capture.periodic)) {
            return Err("capture unavailable or already pending".into());
        }
        // Never replace a debug buffer that a timed-out submission still owns.
        for (output_id, target) in &self.outputs {
            if self.suspended_outputs.contains(output_id) {
                continue;
            }
            if target.debug_capture.is_some() && !unsafe { device.device.get_fence_status(target.in_flight)? } {
                return Err("previous debug readback is in flight; retry capture".into());
            }
        }
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let mut captures = Vec::new();
        for (&output_id, target) in &self.outputs {
            if self.suspended_outputs.contains(&output_id) {
                continue;
            }
            match DebugCapture::create(&device.device, device.memory_properties,
                target.extent, target.format, &target.output_name, &format!("capture-{id}")) {
                Ok(mut capture) => {
                    capture.periodic = false;
                    capture.resume_scene = self.debug_screenshots.then(|| self.debug_scene_name.clone());
                    captures.push((output_id, capture));
                }
                Err(error) => {
                    for (_, capture) in captures { unsafe { capture.destroy(&device.device); } }
                    return Err(error);
                }
            }
        }
        let mut images = Vec::new();
        for (output_id, capture) in captures {
            images.push(debug_capture::output_path(&capture.output_name));
            let target = self.outputs.get_mut(&output_id).unwrap();
            if let Some(old) = target.debug_capture.replace(capture) {
                // A debug readback can still be in flight following a timeout.
                unsafe { old.destroy(&device.device); }
            }
        }
        Ok(serde_json::json!({"status": "queued", "id": id.to_string(), "images": images}))
    }

    pub fn new(
        debug_screenshots: bool,
        render_quality: RenderQuality,
        bundle: Option<ValidatedBundle>,
    ) -> RendererResult<Self> {
        let vt_streamer = match env::var_os(VT_ENV) {
            Some(path) => {
                let budget_mb = env::var(VT_BUDGET_ENV)
                    .ok()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(VT_DEFAULT_BUDGET_MB);
                let budget_bytes = u64::from(budget_mb)
                    .checked_mul(1024 * 1024)
                    .ok_or("virtual-texture budget is too large")?;
                Some(VirtualTextureStreamer::spawn(path, budget_bytes)?)
            }
            None => None,
        };
        let vt_config = vt_streamer.as_ref().and_then(|streamer| {
            streamer.layer_for_channel(TextureChannel::DayColor).map(|layer| {
                let budget_mb = env::var(VT_BUDGET_ENV)
                    .ok()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(VT_DEFAULT_BUDGET_MB);
                let budget_bytes = u64::from(budget_mb) * 1024 * 1024;
                let tile_bytes = PixelFormat::Bc7.encoded_tile_bytes();
                let slots = (budget_bytes / tile_bytes).clamp(1, u64::from(u32::MAX)) as u32;
                (layer, slots)
            })
        });
        // The static layers stream their three finest levels; their tails
        // (data_dir.rs points the night, cloud and relief maps at them) stay
        // resident and stand in until a tile arrives.
        let static_budget_mb = env::var(STATIC_VT_BUDGET_ENV).ok().and_then(|value| value.parse::<u64>().ok()).unwrap_or(STATIC_VT_DEFAULT_BUDGET_MB);
        let static_streamer = env::var_os(STATIC_VT_ENV).and_then(|path| {
            VirtualTextureStreamer::spawn_kind(path, static_budget_mb * 1024 * 1024, StreamKind::Static)
                .map_err(|error| eprintln!("earth-native: static virtual texture disabled: {error}"))
                .ok()
        });
        let static_vt_config = static_streamer.as_ref()
            .and_then(|streamer| streamer.layer_for_channel(TextureChannel::NightEmission))
            .map(|layer| (layer, (static_budget_mb * 1024 * 1024 / VtKind::Static.tile_bytes()).clamp(1, u64::from(u32::MAX)) as u32));
        let star_panorama = load_optional_star_panorama()?;
        let star_format = match star_panorama.as_ref().map(StarPanorama::format) {
            Some(StarPanoramaFormat::Bgra8Srgb) => "bgra8",
            Some(StarPanoramaFormat::Bc1Srgb) => "bc1",
            None => "procedural",
        };
        // The fixed-resolution day map stays loaded with a virtual texture:
        // it fills pages that are not resident yet, and the other Earth
        // layers (lights, clouds, relief) load only alongside it.
        let day_color = load_optional_day_color_hemispheres()?;
        let night_emission = load_optional_night_emission(day_color.is_some())?;
        let cloud_previews = load_optional_cloud_previews(day_color.is_some())?;
        let tiling_noise = load_optional_tiling_noise(cloud_previews.is_some())?;
        let desert_cloud_mask = load_optional_desert_cloud_mask(cloud_previews.is_some())?;
        let moon_preview = load_optional_moon_preview()?;
        let planet_previews = load_optional_planet_previews()?;
        let saturn_ring_preview = load_optional_saturn_ring_preview()?;
        let entry = unsafe { Entry::load() }
            .map_err(|error| format!("Vulkan is missing, it comes with the graphics driver ({error})"))?;
        let application_name = CString::new("earth-native")?;
        let engine_name = CString::new("earth-native")?;
        let application_info = vk::ApplicationInfo::default()
            .application_name(&application_name)
            .application_version(vk::make_api_version(0, 0, 1, 0))
            .engine_name(&engine_name)
            .engine_version(vk::make_api_version(0, 0, 1, 0))
            .api_version(vk::API_VERSION_1_3);
        // Enable whichever window-system surface extensions the loader offers:
        // Wayland (layer-shell) and XCB (Xorg desktop windows).
        let available = unsafe { entry.enumerate_instance_extension_properties(None)? };
        let has_extension = |name: &std::ffi::CStr| {
            available.iter().any(|property| property.extension_name_as_c_str() == Ok(name))
        };
        let has_wayland = has_extension(vk::KHR_WAYLAND_SURFACE_NAME);
        let has_xcb = has_extension(vk::KHR_XCB_SURFACE_NAME);
        #[cfg(windows)]
        if !has_extension(vk::KHR_WIN32_SURFACE_NAME) {
            return Err("the Vulkan driver does not draw into windows (no VK_KHR_win32_surface)".into());
        }
        #[cfg(unix)]
        if !has_wayland && !has_xcb {
            return Err("Vulkan loader offers neither VK_KHR_wayland_surface nor VK_KHR_xcb_surface".into());
        }
        let mut extensions = vec![vk::KHR_SURFACE_NAME.as_ptr()];
        #[cfg(windows)]
        extensions.push(vk::KHR_WIN32_SURFACE_NAME.as_ptr());
        if has_wayland {
            extensions.push(vk::KHR_WAYLAND_SURFACE_NAME.as_ptr());
        }
        if has_xcb {
            extensions.push(vk::KHR_XCB_SURFACE_NAME.as_ptr());
        }
        let create_info = vk::InstanceCreateInfo::default()
            .application_info(&application_info)
            .enabled_extension_names(&extensions);
        let instance = unsafe { entry.create_instance(&create_info, None)? };
        let surface_loader = ash::khr::surface::Instance::new(&entry, &instance);
        let wayland_surface_loader =
            has_wayland.then(|| ash::khr::wayland_surface::Instance::new(&entry, &instance));
        let xcb_surface_loader =
            has_xcb.then(|| ash::khr::xcb_surface::Instance::new(&entry, &instance));
        #[cfg(windows)]
        let win32_surface_loader = ash::khr::win32_surface::Instance::new(&entry, &instance);

        // Process-lifetime status labels, computed once: the bundle moves into
        // the struct below, and the env is fixed at startup.
        let channels_label = match bundle.as_ref().map(|bundle| bundle.channels.as_slice()) {
            None | Some([]) => "preview".to_owned(),
            Some(channels) => channels.iter().map(|channel| format!("{channel:?}").to_lowercase()).collect::<Vec<_>>().join(","),
        };
        let textures_label: &'static str = if std::env::var_os("EARTH_NATIVE_NASA_DATA").is_some() { "NASA" } else { "reference" };
        Ok(Self {
            _entry: entry,
            instance,
            surface_loader,
            wayland_surface_loader,
            xcb_surface_loader,
            #[cfg(windows)]
            win32_surface_loader,
            device: None,
            outputs: HashMap::new(),
            suspended_outputs: HashSet::new(),
            vt_config,
            vt_streamer,
            static_vt_config,
            static_streamer,
            static_pending_jobs: Vec::new(),
            vt_wanted_tiles: (0, 0),
            vt_feedback: Feedback::default(),
            vt_frame: 0,
            vt_pending_jobs: Vec::new(),
            unreal_cloud_streamer: None,
            unreal_cloud_ready: Vec::new(),
            vt_feedback_frame: 0,
            vt_feedback_view: None,
            vt_errors: [None, None],
            star_panorama,
            day_color,
            night_emission,
            cloud_previews,
            tiling_noise,
            desert_cloud_mask,
            moon_preview,
            planet_previews,
            saturn_ring_preview,
            debug_scene_name: "day-earth".to_owned(),
            weather: None,
            pending_cloud_cover: None,
            synthetic_clouds: false,
            synthetic_props: false,
            pending_weather: if std::env::var_os("EARTH_NATIVE_NASA_DATA").is_some() {
                crate::weather::WeatherState::load().unwrap_or_else(|error| {
                    eprintln!("weather unavailable; rendering without live fields: {error}"); None
                })
            } else { None },
            nasa_materials: std::env::var_os("EARTH_NATIVE_NASA_DATA").is_some(),
            nasa_clouds: std::env::var_os("EARTH_NATIVE_NASA_DATA").is_some()
                && std::env::var_os("EARTH_NATIVE_NASA_CLOUDS").is_some(),
            debug_screenshots,
            render_quality,
            channels_label,
            textures_label,
            star_format,
            current_body: crate::body::from_environment(),
            exposure: ExposureController::new(),
            live_clouds_bound: false,
            cloud_props_bound: false,
            snow_bound: false,
            pending_ground: false,
            ground_today: (None, 0),
            cloud_detail_bound: false,
            cloud_look: crate::cloud_look::CloudLook::Live,
            unreal_assets: None,
            unreal_bound: false,
            pending_look_sync: false,
            still: None,
            deep_colour: false,
        })
    }

    pub fn status_fields(&self) -> String {
        let channels = self.channels_label.as_str();
        let vt_bytes = self.vt_streamer.as_ref().map(|streamer| streamer.residency().resident_bytes()).unwrap_or(0);
        // GPU frame timing from the timestamp queries, summed over outputs
        // (each renders its own frame): cloud pre-pass, stars, Earth, camera
        // stage (mip pyramid, glare, tone curve). The total counts the
        // pre-pass, which took over work the Earth pass did before.
        let [gpu_cloud_ms, gpu_star_ms, gpu_earth_ms, gpu_post_ms] = self.gpu_stage_ms();
        let gpu_total_ms = gpu_cloud_ms + gpu_star_ms + gpu_earth_ms + gpu_post_ms;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let weather = self.weather.as_ref().map(|state| format!("{} weather_utc={} weather_age_hours={:.1} aurora=NOAA-OVATION aurora_utc={} lightning={}",
            state.age_label(now), state.valid_unix_utc, (now - state.valid_unix_utc) as f64 / 3600.0, state.aurora_unix_utc,
            // One word: the status line is split on spaces.
            state.lightning.as_deref().filter(|source| !source.is_empty() && !source.contains(char::is_whitespace)).unwrap_or("simulated"))).unwrap_or_else(|| "unavailable".to_owned());
        let textures = self.textures_label;
        let live = self.weather.as_ref().filter(|_| self.live_clouds_bound);
        let clouds = if self.cloud_look == crate::cloud_look::CloudLook::Unreal && self.unreal_bound {
            "IncredibleEarth80K"
        } else {
            match live {
                Some(state) if state.live_clouds(now).is_some() => "NOAA-GMGSI",
                _ if self.nasa_clouds => "NASA",
                _ => "authored",
            }
        };
        let aerosol = match live {
            Some(state) if state.live_clouds(now).is_some() && state.live_aerosol(now) => "NOAA-GEFS",
            _ => "climatology",
        };
        let sea_ice = match live {
            Some(state) if state.live_clouds(now).is_some() && state.live_sea_ice(now) => "OSI-SAF",
            _ => "none",
        };
        let cloud_look = self.cloud_look.as_str();
        format!("vt_tiles={} static_tiles={} suspended_outputs={} hidden_outputs={} drawn_share={} body={} quality={} hdr={} stars={} textures={textures} cloud_look={cloud_look} clouds={clouds} aerosol={aerosol} sea_ice={sea_ice} star_map=reference weather={weather} vt_vram_mb={:.1} channels={channels} gpu_ms={gpu_total_ms:.2}(star={gpu_star_ms:.2},earth={gpu_earth_ms:.2},post={gpu_post_ms:.2}) gpu_cloud_ms={gpu_cloud_ms:.2}", self.vt_wanted_tiles.0, self.vt_wanted_tiles.1, self.outputs.keys().filter(|id| self.suspended_outputs.contains(id)).count(),
            self.outputs.values().filter(|target| target.view == OutputView::Hidden).count(),
            // (A hidden output draws nothing, whatever its last frame covered.)
            self.outputs.values().map(|target| format!("{:.3}", if target.view == OutputView::Hidden { 0.0 } else { target.drawn_share })).collect::<Vec<_>>().join("/"),
            self.current_body.name(), self.render_quality.name(), "swapchain-sdr", self.star_format, vt_bytes as f64 / (1024.0 * 1024.0))
    }

    pub unsafe fn configure_output(
        &mut self,
        output_id: u32,
        source: SurfaceSource,
        extent: vk::Extent2D,
        viewport: LogicalRect,
        output_name: &str,
    ) -> RendererResult<()> {
        if extent.width == 0 || extent.height == 0 || !viewport.is_valid() {
            return Ok(());
        }

        if self.outputs.contains_key(&output_id) {
            self.recreate_output(output_id, extent, viewport)?;
            return Ok(());
        }

        let surface = match source {
            SurfaceSource::Wayland { display, surface } => {
                let loader = self
                    .wayland_surface_loader
                    .as_ref()
                    .ok_or("Vulkan loader lacks VK_KHR_wayland_surface")?;
                let create_info = vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(display)
                    .surface(surface);
                loader.create_wayland_surface(&create_info, None)?
            }
            #[cfg(windows)]
            SurfaceSource::Win32 { window } => {
                let create_info = vk::Win32SurfaceCreateInfoKHR::default()
                    .hinstance(windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as vk::HINSTANCE)
                    .hwnd(window);
                self.win32_surface_loader.create_win32_surface(&create_info, None)?
            }
            SurfaceSource::Xcb { connection, window } => {
                let loader = self
                    .xcb_surface_loader
                    .as_ref()
                    .ok_or("Vulkan loader lacks VK_KHR_xcb_surface")?;
                let create_info = vk::XcbSurfaceCreateInfoKHR::default()
                    .connection(connection)
                    .window(window);
                loader.create_xcb_surface(&create_info, None)?
            }
        };
        // Until the output is stored, an early return must release the
        // surface (and the swapchain once it exists): a leaked one makes the
        // retry on the same window fail with NATIVE_WINDOW_IN_USE.
        let surface_loader = self.surface_loader.clone();
        let surface_guard = OnError::new(move || unsafe { surface_loader.destroy_surface(surface, None) });
        self.ensure_device(surface)?;
        let device = self
            .device
            .as_ref()
            .expect("device initialized for a Vulkan surface");
        let debug_output_name = self.debug_screenshots.then_some(output_name);
        let mut target = OutputTarget::create(
            &self.surface_loader,
            device,
            surface,
            extent,
            viewport,
            debug_output_name,
            &self.debug_scene_name,
        )?;
        target.output_name = output_name.to_owned();
        if let Err(error) = self.ensure_pipeline(target.format) {
            let device = self.device.as_ref().expect("device initialized for a Vulkan surface");
            target.destroy(&device.device, device.command_pool, &device.swapchain_loader);
            return Err(error);
        }
        let device = self.device.as_mut().expect("device initialized for a Vulkan surface");
        target.query_base = device.timestamp_slots.acquire();
        self.outputs.insert(output_id, target);
        surface_guard.disarm();
        Ok(())
    }

    pub fn set_viewport(&mut self, output_id: u32, viewport: LogicalRect) {
        if let Some(target) = self.outputs.get_mut(&output_id) {
            target.viewport = viewport;
        }
    }

    pub fn destroy_output(&mut self, output_id: u32) {
        self.suspended_outputs.remove(&output_id);
        let Some(device) = self.device.as_mut() else {
            return;
        };
        let Some(target) = self.outputs.remove(&output_id) else {
            return;
        };
        if let Some(query_base) = target.query_base {
            device.timestamp_slots.release(query_base);
        }
        unsafe {
            let _ = device.device.device_wait_idle();
            let surface = target.surface;
            target.destroy(
                &device.device,
                device.command_pool,
                &device.swapchain_loader,
            );
            self.surface_loader.destroy_surface(surface, None);
        }
    }

    /// Release every WSI surface before the Wayland connection goes away.
    ///
    /// `calloop` owns that connection, so application shutdown must call this
    /// while its event loop is still in scope. Doing it from `Drop` is too late.
    pub fn destroy_outputs(&mut self) {
        let output_ids: Vec<_> = self.outputs.keys().copied().collect();
        for output_id in output_ids {
            self.destroy_output(output_id);
        }
    }

    /// What of an output is on show this frame (the frontend knows which
    /// parts opaque windows cover). Unknown outputs are ignored.
    pub fn set_output_view(&mut self, output_id: u32, view: OutputView) {
        if let Some(target) = self.outputs.get_mut(&output_id) {
            target.view = view;
        }
    }

    /// An output has a readback waiting for its next frame.
    pub fn capture_pending(&self, output_id: u32) -> bool {
        self.outputs.get(&output_id)
            .and_then(|target| target.debug_capture.as_ref())
            .is_some_and(|capture| capture.pending)
    }

    /// Power events may arrive before the output's first configure.
    pub fn set_output_suspended(&mut self, output_id: u32, suspended: bool) -> bool {
        if suspended {
            self.suspended_outputs.insert(output_id)
        } else {
            self.suspended_outputs.remove(&output_id)
        }
    }

    pub fn output_suspended(&self, output_id: u32) -> bool {
        self.suspended_outputs.contains(&output_id)
    }

    pub fn all_outputs_suspended(&self) -> bool {
        !self.outputs.is_empty()
            && self.outputs.keys().all(|id| self.suspended_outputs.contains(id))
    }

    pub fn output_is_active(&self, output_id: u32) -> bool {
        !self.output_suspended(output_id)
            && self.outputs.get(&output_id).is_none_or(|target| {
                target.view != OutputView::Hidden
                    || target.debug_capture.as_ref().is_some_and(|c| c.pending)
            })
    }

    /// Replaces the observed clouds with ones made in memory: `cover` has
    /// the observed cover file's size and layout (BGRA, cover in R), `props`
    /// the properties file's (None: the shader's one mid-level layer).
    pub fn set_synthetic_clouds(&mut self, cover: Vec<u8>, props: Option<Vec<u8>>) {
        self.pending_cloud_cover = Some((cover, props));
    }

    /// Whether synthetic clouds are bound or about to be.
    pub fn synthetic_clouds_shown(&self) -> bool {
        self.synthetic_clouds || self.pending_cloud_cover.is_some()
    }

    /// Back to the observed clouds (re-uploads the current weather).
    pub fn clear_synthetic_cloud_cover(&mut self) {
        self.pending_cloud_cover = None;
        if self.synthetic_clouds && self.pending_weather.is_none() {
            self.pending_weather = self.weather.clone();
        }
    }

    fn apply_cloud_cover(&mut self) -> RendererResult<()> {
        if self.pending_weather.is_some() || self.pending_cloud_cover.is_none() {
            return Ok(());
        }
        let Some(path) = self.weather.as_ref().and_then(|w| w.clouds_texture.clone()) else {
            self.pending_cloud_cover = None;
            return Ok(());
        };
        let Some(device) = self.device.as_mut() else { return Ok(()); };
        // Descriptor updates cannot race any output's submitted command buffer.
        for target in self.outputs.values() {
            if !unsafe { device.device.get_fence_status(target.in_flight)? } { return Ok(()); }
        }
        let Some(textures) = device.day_color_textures.as_mut() else { return Ok(()); };
        // The bytes go only once both files' layouts are known to fit, so a
        // failure drops this one upload (the caller sees it not shown).
        let (cover, props) = self.pending_cloud_cover.take().unwrap_or_default();
        let source = crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST", path.clone().into_os_string(),
            crate::day_color::PreviewColorSpace::Linear)?;
        if source.block_format().is_some() || cover.len() != (source.extent().0 * source.extent().1 * 4) as usize {
            return Err("synthetic cloud cover does not match the observed cover's layout".into());
        }
        let props_source = match (&props, cloud_props_path(&path)) {
            (Some(bytes), Some(props_path)) => {
                let props_source = crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST",
                    props_path.into_os_string(), crate::day_color::PreviewColorSpace::Linear)?;
                if props_source.block_format().is_some() || bytes.len() != (props_source.extent().0 * props_source.extent().1 * 4) as usize {
                    return Err("synthetic cloud properties do not match the observed layout".into());
                }
                Some(props_source)
            }
            _ => None,
        };
        let texture = PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE, &source, &cover, "synthetic clouds")?;
        let props_texture = match (props_source, props) {
            (Some(props_source), Some(bytes)) => Some(PinnedBgraTexture::create_from_preview(&device.device, &textures.resources,
                LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, &props_source, &bytes, "synthetic cloud properties")?),
            _ => None,
        };
        let info = [vk::DescriptorImageInfo::default().sampler(texture.sampler)
            .image_view(texture.view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default().dst_set(textures.descriptor_set).dst_binding(12)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)];
        unsafe {
            device.device.update_descriptor_sets(&write, &[]);
            if let Some(previous) = textures.cloud_height.take() {
                previous.destroy(&device.device);
            }
        }
        textures.cloud_height = Some(texture);
        self.synthetic_props = props_texture.is_some();
        if let Some(props_texture) = props_texture {
            let previous = textures.cloud_props.replace(props_texture);
            textures.write_core_binding(&device.device, 6, textures.binding_six());
            if let Some(previous) = previous {
                unsafe { previous.destroy(&device.device) };
            }
            self.cloud_props_bound = true;
        }
        self.synthetic_clouds = true;
        Ok(())
    }

    pub fn cloud_look(&self) -> crate::cloud_look::CloudLook {
        self.cloud_look
    }

    /// Queue a switch between synced live clouds and standalone IncredibleEarth80K
    /// max-realism mode. The actual Vulkan texture swap happens safely on the next
    /// render frame once every live output's in-flight fence is signaled.
    pub fn set_cloud_look(
        &mut self,
        look: crate::cloud_look::CloudLook,
        assets: Option<crate::cloud_look::UnrealAssets>,
    ) {
        self.cloud_look = look;
        if assets.is_some() {
            self.unreal_assets = assets;
        }
        self.pending_look_sync = true;
        self.snap_exposure();
        if look == crate::cloud_look::CloudLook::Live
            && self.weather.is_some()
            && self.pending_weather.is_none()
        {
            self.pending_weather = self.weather.clone();
        }
    }

    fn sync_cloud_look(&mut self) -> RendererResult<()> {
        if !self.pending_look_sync {
            return Ok(());
        }
        let Some(device) = self.device.as_mut() else { return Ok(()); };
        for target in self.outputs.values().filter(|target| target.is_live()) {
            if !unsafe { device.device.get_fence_status(target.in_flight)? } {
                return Ok(());
            }
        }
        let Some(textures) = device.day_color_textures.as_mut() else { return Ok(()); };
        match self.cloud_look {
            crate::cloud_look::CloudLook::Unreal => {
                let Some(assets) = self.unreal_assets.clone() else {
                    self.unreal_bound = false;
                    self.pending_look_sync = false;
                    return Err("offline max-realism cloud assets are not installed; run `python3 pipeline/unreal_pack.py --from-data <data_dir>` (see docs/DATA.md)".into());
                };
                if !self.unreal_bound {
                    // Free live-only textures, CloudLayer RTs, unused static clouds,
                    // and tiling_noise BEFORE allocating Unreal resources so mode
                    // switches never cause a transient VRAM peak.
                    let prev_detail = textures.cloud_detail.take();
                    let prev_props = textures.cloud_props.take();
                    let prev_weather = textures.weather_fields.take();
                    let prev_height = textures.cloud_height.take();
                    let prev_snow = textures.snow.take();
                    // Mid grey: no cloud detail, and lamps at their mean (1/4 of
                    // LAMP_RANGE), until the tile cut from the cloud map below
                    // takes its place.
                    let no_detail = PinnedBgraTexture::create(
                        &device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                        vk::SamplerAddressMode::REPEAT, 1, 1, &[128, 128, 128, 64], "cloud detail dummy",
                    )?;
                    let dummy_cloud_a = PinnedBgraTexture::create(
                        &device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                        vk::SamplerAddressMode::REPEAT, 1, 1, &[0, 0, 0, 255], "cloud A dummy",
                    )?;
                    let prev_noise = std::mem::replace(&mut textures.tiling_noise, no_detail);
                    let prev_cloud_a = std::mem::replace(&mut textures.cloud_a, dummy_cloud_a);
                    textures.write_core_binding(&device.device, 0, &textures.tiling_noise);
                    textures.write_core_binding(&device.device, 4, &textures.cloud_a);
                    textures.write_core_binding(&device.device, 5, textures.binding_five());
                    textures.write_core_binding(&device.device, 6, textures.binding_six());
                    textures.bind_environment_fields(&device.device);
                    unsafe {
                        if let Some(t) = prev_detail { t.destroy(&device.device); }
                        if let Some(t) = prev_props { t.destroy(&device.device); }
                        if let Some(t) = prev_weather { t.destroy(&device.device); }
                        if let Some(t) = prev_height { t.destroy(&device.device); }
                        if let Some(t) = prev_snow { t.destroy(&device.device); }
                        prev_noise.destroy(&device.device);
                        prev_cloud_a.destroy(&device.device);
                        if let Some(static_vt) = device.static_texture.as_mut() {
                            let _ = static_vt.set_static_clouds_active(
                                &device.device, device.memory_properties, device.queue, device.command_pool, false,
                            );
                        }
                        for target in self.outputs.values_mut() {
                            if let Some(cloud) = target.cloud.as_mut() {
                                let _ = cloud.shrink_to_dummy(&device.device, device.memory_properties);
                            }
                        }
                    }

                    let clouds_src = crate::day_color::load_preview_texture(
                        "EARTH_NATIVE_CLOUD_LOOK",
                        assets.clouds_bc4.clone().into_os_string(),
                        crate::day_color::PreviewColorSpace::Linear,
                    )?;
                    let clouds_resident = std::env::var_os("EARTH_NATIVE_UNREAL_CLOUDS_RESIDENT")
                        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    let clouds_16k = std::env::var_os("EARTH_NATIVE_UNREAL_CLOUDS_16K")
                        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    let can_tile_stream = !clouds_resident
                        && clouds_src.block_format() == Some(crate::day_color::BlockFormat::Bc4)
                        && clouds_src.mips().len() >= 3
                        && clouds_src.mips()[0].width == 32768
                        && clouds_src.mips()[0].height == 16384
                        && device.unreal_cloud_vt.is_some()
                        && device.virtual_texture.is_some();
                    let clouds_tex = if can_tile_stream {
                        // Upload ONLY the 8K mip 2..end tail (21.3 MiB) via read_exact_at
                        // (no 341 MiB mmap!) and page visible 32K/16K tiles on demand.
                        let mips = &clouds_src.mips()[2..];
                        let base_offset = mips[0].byte_offset;
                        let tail_len = (clouds_src.payload_bytes() - base_offset) as usize;
                        let tail_bytes = clouds_src.read_slice(base_offset, tail_len)?;
                        let shifted: Vec<crate::star_panorama::StarPanoramaMip> = mips
                            .iter()
                            .map(|m| crate::star_panorama::StarPanoramaMip {
                                byte_offset: m.byte_offset - base_offset,
                                width: m.width,
                                height: m.height,
                            })
                            .collect();
                        let tex = PinnedBgraTexture::create_mipped(
                            &device.device,
                            &textures.resources,
                            PREVIEW_BC4_FORMAT,
                            vk::SamplerAddressMode::REPEAT,
                            shifted[0].width,
                            shifted[0].height,
                            &shifted,
                            &tail_bytes,
                            "IncredibleEarth80K clouds 8K tail",
                        )?;
                        if let Some(tile) = crate::cloud_detail_tile::bake(&tail_bytes, &shifted) {
                            let side = crate::cloud_detail_tile::SIZE as u32;
                            let detail = PinnedBgraTexture::create_mipped(
                                &device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                                vk::SamplerAddressMode::REPEAT, side, side, &tile.mips, &tile.bytes, "cloud detail",
                            )?;
                            let dummy = std::mem::replace(&mut textures.tiling_noise, detail);
                            textures.write_core_binding(&device.device, 0, &textures.tiling_noise);
                            unsafe { dummy.destroy(&device.device); }
                        }
                        let set1 = device.virtual_texture.as_ref().map(|vt| vt.descriptor_set);
                        if let (Some(uvt), Some(set1)) = (device.unreal_cloud_vt.as_mut(), set1) {
                            uvt.enable(&device.device, device.memory_properties, device.queue, device.command_pool, set1)?;
                        }
                        let stream_mips = [clouds_src.mips()[0], clouds_src.mips()[1]];
                        self.unreal_cloud_streamer = UnrealCloudStreamer::spawn(clouds_src.payload_path(), stream_mips).ok();
                        self.unreal_cloud_ready.clear();
                        self.vt_feedback_view = None;
                        tex
                    } else if clouds_16k
                        && clouds_src.block_format() == Some(crate::day_color::BlockFormat::Bc4)
                        && clouds_src.mips().len() > 1
                    {
                        let mips = &clouds_src.mips()[1..];
                        let base_offset = mips[0].byte_offset;
                        let slice = clouds_src.read_slice(base_offset, (clouds_src.payload_bytes() - base_offset) as usize)?;
                        let shifted: Vec<crate::star_panorama::StarPanoramaMip> = mips
                            .iter()
                            .map(|m| crate::star_panorama::StarPanoramaMip {
                                byte_offset: m.byte_offset - base_offset,
                                width: m.width,
                                height: m.height,
                            })
                            .collect();
                        PinnedBgraTexture::create_mipped(
                            &device.device,
                            &textures.resources,
                            PREVIEW_BC4_FORMAT,
                            vk::SamplerAddressMode::REPEAT,
                            shifted[0].width,
                            shifted[0].height,
                            &shifted,
                            &slice,
                            "IncredibleEarth80K clouds (16K mip-capped)",
                        )?
                    } else {
                        let clouds_mapped = clouds_src.map_payload()?;
                        PinnedBgraTexture::create_from_preview(
                            &device.device,
                            &textures.resources,
                            LINEAR_PREVIEW_FORMAT,
                            vk::SamplerAddressMode::REPEAT,
                            &clouds_src,
                            clouds_mapped.bytes(),
                            "IncredibleEarth80K clouds",
                        )?
                    };
                    let aux_src = crate::day_color::load_preview_texture(
                        "EARTH_NATIVE_CLOUD_LOOK",
                        assets.aux_bgra.into_os_string(),
                        crate::day_color::PreviewColorSpace::Linear,
                    )?;
                    // 2x box-downsampled 2K aux masks streamed 2 rows at a time
                    // (no 64 MiB mmap, no unused GPU mip chain = 16.0 MiB VRAM).
                    let aux_full = std::env::var_os("EARTH_NATIVE_UNREAL_AUX_FULL")
                        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    let aux_tex = {
                        let (w, h) = aux_src.extent();
                        let created = if !aux_full && aux_src.block_format().is_none() && w > 2048 && h > 2048 && w % 2 == 0 && h % 2 == 0 {
                            let down = aux_src.read_downsampled_bgra_2x()?;
                            PinnedBgraTexture::create(
                                &device.device,
                                &textures.resources,
                                LINEAR_PREVIEW_FORMAT,
                                vk::SamplerAddressMode::REPEAT,
                                w / 2,
                                h / 2,
                                &down,
                                "IncredibleEarth80K aux masks (2K no-mip)",
                            )
                        } else {
                            let aux_mapped = aux_src.map_payload()?;
                            PinnedBgraTexture::create_from_preview(
                                &device.device,
                                &textures.resources,
                                LINEAR_PREVIEW_FORMAT,
                                vk::SamplerAddressMode::REPEAT,
                                &aux_src,
                                aux_mapped.bytes(),
                                "IncredibleEarth80K aux masks (no-mip)",
                            )
                        };
                        match created {
                            Ok(tex) => tex,
                            Err(error) => {
                                unsafe { clouds_tex.destroy(&device.device) };
                                return Err(error);
                            }
                        }
                    };
                    textures.cloud_detail = Some(clouds_tex);
                    textures.cloud_props = Some(aux_tex);
                    textures.write_core_binding(&device.device, 5, textures.binding_five());
                    textures.write_core_binding(&device.device, 6, textures.binding_six());
                    self.live_clouds_bound = false;
                    self.cloud_props_bound = false;
                    self.cloud_detail_bound = false;
                    self.snow_bound = false;
                    self.synthetic_clouds = false;
                    self.synthetic_props = false;
                    self.unreal_bound = true;
                    self.pending_ground = true;
                    self.ground_today = (None, 0);
                }
                if let Some(state) = self.pending_weather.take() {
                    self.weather = Some(state);
                }
                self.pending_look_sync = false;
                Ok(())
            }
            crate::cloud_look::CloudLook::Live => {
                if self.unreal_bound {
                    self.unreal_cloud_streamer = None;
                    self.unreal_cloud_ready.clear();
                    let set1 = device.virtual_texture.as_ref().map(|vt| vt.descriptor_set);
                    if let (Some(uvt), Some(set1)) = (device.unreal_cloud_vt.as_mut(), set1) {
                        let _ = uvt.disable(&device.device, device.memory_properties, device.queue, device.command_pool, set1);
                    }
                    let prev_detail = textures.cloud_detail.take();
                    let prev_props = textures.cloud_props.take();
                    let prev_white = textures.snow.take();
                    textures.write_core_binding(&device.device, 5, textures.binding_five());
                    textures.write_core_binding(&device.device, 6, textures.binding_six());
                    textures.bind_environment_fields(&device.device);
                    unsafe {
                        if let Some(t) = prev_detail { t.destroy(&device.device); }
                        if let Some(t) = prev_props { t.destroy(&device.device); }
                        if let Some(t) = prev_white { t.destroy(&device.device); }
                        if let Some(static_vt) = device.static_texture.as_mut() {
                            let _ = static_vt.set_static_clouds_active(
                                &device.device, device.memory_properties, device.queue, device.command_pool, true,
                            );
                        }
                    }
                    // Restore tiling_noise and cloud_a for Live mode.
                    if let Some(preview) = self.tiling_noise.as_ref() {
                        if let Ok(mapped) = preview.texture().map_payload() {
                            if let Ok(tex) = PinnedBgraTexture::create_from_preview(
                                &device.device, &textures.resources, STAR_PANORAMA_FORMAT,
                                vk::SamplerAddressMode::REPEAT, preview.texture(), mapped.bytes(), "cloud tiling-noise preview",
                            ) {
                                let old = std::mem::replace(&mut textures.tiling_noise, tex);
                                textures.write_core_binding(&device.device, 0, &textures.tiling_noise);
                                unsafe { old.destroy(&device.device); }
                            }
                        }
                    }
                    if let Some(previews) = self.cloud_previews.as_ref() {
                        if let Ok(mapped) = previews.a().map_payload() {
                            if let Ok(tex) = PinnedBgraTexture::create_from_preview(
                                &device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                                vk::SamplerAddressMode::REPEAT, previews.a(), mapped.bytes(), "cloud A preview",
                            ) {
                                let old = std::mem::replace(&mut textures.cloud_a, tex);
                                textures.write_core_binding(&device.device, 4, &textures.cloud_a);
                                textures.bind_environment_fields(&device.device);
                                unsafe { old.destroy(&device.device); }
                            }
                        }
                    }
                    self.unreal_bound = false;
                    if self.weather.is_some() && self.pending_weather.is_none() {
                        self.pending_weather = self.weather.clone();
                    }
                }
                self.pending_look_sync = false;
                Ok(())
            }
        }
    }

    pub fn reload_weather(&mut self) -> RendererResult<()> {
        if !self.nasa_materials {
            return Err("weather requires the NASA data material".into());
        }
        // In standalone Unreal mode, skip synchronous 37.7 MB disk reads and
        // SHA-256 hashing on the main render thread; Live switch reloads on demand.
        // Only the ground's snow and season follow the day.
        if self.cloud_look == crate::cloud_look::CloudLook::Unreal {
            self.pending_ground = true;
            return Ok(());
        }
        let state = crate::weather::WeatherState::load()?.ok_or("weather manifest is not configured")?;
        if self.weather.as_ref().map_or(true, |old| old.sha256 != state.sha256) {
            self.pending_weather = Some(state);
        } else {
            self.weather = Some(state);
        }
        Ok(())
    }

    /// The max look's ground as it is today (`ground_today`): the daily map of
    /// snow and ice, once it is another one, and the season's green, once a
    /// day. Without either file the ground stays the map's summer.
    fn sync_ground(&mut self, day: i64) -> RendererResult<()> {
        // The season follows the clock shown; a week of it is not seen.
        let season_due = (day - self.ground_today.1).abs() >= 7;
        if !(self.pending_ground || season_due) || !self.unreal_bound {
            return Ok(());
        }
        let Some(device) = self.device.as_mut() else { return Ok(()); };
        for target in self.outputs.values().filter(|target| target.is_live()) {
            if !unsafe { device.device.get_fence_status(target.in_flight)? } { return Ok(()); }
        }
        let Some(textures) = device.day_color_textures.as_mut() else { return Ok(()); };
        self.pending_ground = false;
        let mut replaced = Vec::new();
        if season_due {
            let lamp_mix = PinnedDayColorTextures::lamp_mix_texture(&device.device, &textures.resources, Some(day))?;
            replaced.push(std::mem::replace(&mut textures.lamp_mix, lamp_mix));
            self.ground_today.1 = day;
        }
        let white = crate::ground_today::white_path()
            .and_then(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)));
        if let Some((written, path)) = white.filter(|(written, _)| self.ground_today.0 != Some(*written)) {
            let upload = crate::day_color::load_preview_texture("EARTH_NATIVE_GROUND_WHITE", path.into_os_string(),
                    crate::day_color::PreviewColorSpace::Linear)
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
                .and_then(|source| {
                    if !source.polar {
                        return Err("not a polar map".into());
                    }
                    let mapped = source.map_payload()?;
                    PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                        vk::SamplerAddressMode::CLAMP_TO_EDGE, &source, mapped.bytes(), "snow and ice of the day")
                });
            match upload {
                Ok(texture) => {
                    replaced.extend(textures.snow.replace(texture));
                    self.ground_today.0 = Some(written);
                }
                Err(error) => eprintln!("earth-native: today's snow and ice unavailable: {error}"),
            }
        }
        textures.bind_environment_fields(&device.device);
        for texture in replaced {
            unsafe { texture.destroy(&device.device) };
        }
        Ok(())
    }

    fn apply_weather(&mut self) -> RendererResult<()> {
        if self.cloud_look == crate::cloud_look::CloudLook::Unreal {
            if let Some(state) = self.pending_weather.take() {
                self.weather = Some(state);
            }
            return Ok(());
        }
        let Some(state) = self.pending_weather.as_ref() else { return Ok(()); };
        let Some(device) = self.device.as_mut() else { return Ok(()); };
        // Descriptor updates cannot race any output's submitted command buffer.
        for target in self.outputs.values().filter(|target| target.is_live()) {
            if !unsafe { device.device.get_fence_status(target.in_flight)? } { return Ok(()); }
        }
        let Some(textures) = device.day_color_textures.as_mut() else { return Ok(()); };
        let source = crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST",
            state.texture.clone().into_os_string(), crate::day_color::PreviewColorSpace::Linear)?;
        let mapped = source.map_payload()?;
        let replacement = PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, &source, mapped.bytes(), "NOAA weather and aurora")?;
        let info = [vk::DescriptorImageInfo::default().sampler(replacement.sampler)
            .image_view(replacement.view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default().dst_set(textures.descriptor_set).dst_binding(11)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)];
        unsafe {
            device.device.update_descriptor_sets(&write, &[]);
            if let Some(previous) = textures.weather_fields.take() {
                previous.destroy(&device.device);
            }
        }
        textures.weather_fields = Some(replacement);
        // Observed clouds (binding 12, in the slot of the authored cloud
        // height map, unused by the NASA material).
        let clouds = state.clouds_texture.clone();
        self.live_clouds_bound = false;
        self.synthetic_clouds = false;
        self.synthetic_props = false;
        self.cloud_props_bound = false;
        self.cloud_detail_bound = false;
        self.snow_bound = false;
        if let Some(path) = clouds {
            let upload = crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST", path.into_os_string(),
                    crate::day_color::PreviewColorSpace::Linear)
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
                .and_then(|source| {
                    let mapped = source.map_payload()?;
                    PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                        vk::SamplerAddressMode::CLAMP_TO_EDGE, &source, mapped.bytes(), "GMGSI live clouds")
                });
            match upload {
                Ok(texture) => {
                    let info = [vk::DescriptorImageInfo::default().sampler(texture.sampler)
                        .image_view(texture.view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                    let write = [vk::WriteDescriptorSet::default().dst_set(textures.descriptor_set).dst_binding(12)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)];
                    unsafe {
                        device.device.update_descriptor_sets(&write, &[]);
                        if let Some(previous) = textures.cloud_height.take() {
                            previous.destroy(&device.device);
                        }
                    }
                    textures.cloud_height = Some(texture);
                    self.live_clouds_bound = true;
                }
                Err(error) => eprintln!("earth-native: live clouds unavailable: {error}"),
            }
        }
        // What the observed cloud is (height, thickness, ice share), beside
        // the cover; without it the shader keeps one mid-level layer.
        let props = state.clouds_texture.as_ref().filter(|_| self.live_clouds_bound).and_then(|path| cloud_props_path(path))
            .filter(|path| path.is_file());
        let upload = props.map(|path| crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST", path.into_os_string(),
                crate::day_color::PreviewColorSpace::Linear)
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
            .and_then(|source| {
                let mapped = source.map_payload()?;
                PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                    vk::SamplerAddressMode::REPEAT, &source, mapped.bytes(), "GMGSI live cloud properties")
            }));
        let replacement = match upload {
            Some(Ok(texture)) => Some(texture),
            Some(Err(error)) => {
                eprintln!("earth-native: live cloud properties unavailable: {error}");
                None
            }
            None => None,
        };
        self.cloud_props_bound = replacement.is_some();
        let previous = std::mem::replace(&mut textures.cloud_props, replacement);
        textures.write_core_binding(&device.device, 6, textures.binding_six());
        if let Some(previous) = previous {
            unsafe { previous.destroy(&device.device) };
        }
        // Where inside the cover the cloud is, from the imagery; without it
        // the shader keeps its noise.
        let detail = state.clouds_texture.as_ref().filter(|_| self.live_clouds_bound).and_then(|path| cloud_detail_path(path))
            .filter(|path| path.is_file());
        let upload = detail.map(|path| crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST", path.into_os_string(),
                crate::day_color::PreviewColorSpace::Linear)
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
            .and_then(|source| {
                let mapped = source.map_payload()?;
                PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                    vk::SamplerAddressMode::REPEAT, &source, mapped.bytes(), "observed cloud structure")
            }));
        let replacement = match upload {
            Some(Ok(texture)) => Some(texture),
            Some(Err(error)) => {
                eprintln!("earth-native: observed cloud structure unavailable: {error}");
                None
            }
            None => None,
        };
        self.cloud_detail_bound = replacement.is_some();
        let previous = std::mem::replace(&mut textures.cloud_detail, replacement);
        textures.write_core_binding(&device.device, 5, textures.binding_five());
        if let Some(previous) = previous {
            unsafe { previous.destroy(&device.device) };
        }
        // Today's snow on land and ice on lakes (NOAA IMS), beside the cover;
        // without it the ground keeps the season of its mosaic.
        let snow = state.clouds_texture.as_ref().filter(|_| self.live_clouds_bound).and_then(|path| snow_cover_path(path))
            .filter(|path| path.is_file());
        let upload = snow.map(|path| crate::day_color::load_preview_texture("EARTH_NATIVE_WEATHER_MANIFEST", path.into_os_string(),
                crate::day_color::PreviewColorSpace::Linear)
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
            .and_then(|source| {
                let mapped = source.map_payload()?;
                PinnedBgraTexture::create_from_preview(&device.device, &textures.resources, LINEAR_PREVIEW_FORMAT,
                    vk::SamplerAddressMode::REPEAT, &source, mapped.bytes(), "IMS snow and ice")
            }));
        let replacement = match upload {
            Some(Ok(texture)) => Some(texture),
            Some(Err(error)) => {
                eprintln!("earth-native: snow cover unavailable: {error}");
                None
            }
            None => None,
        };
        self.snow_bound = replacement.is_some();
        let previous = std::mem::replace(&mut textures.snow, replacement);
        textures.bind_environment_fields(&device.device);
        if let Some(previous) = previous {
            unsafe { previous.destroy(&device.device) };
        }
        self.weather = self.pending_weather.take();
        Ok(())
    }

    /// EXP-001 kill switch: residency eviction runs only with
    /// `EARTH_NATIVE_BODY_RESIDENCY=1` (or `true`). A routine rebuild without
    /// the variable restores exact baseline residency behavior even though
    /// the eviction code stays compiled in.
    fn body_residency_enabled() -> bool {
        Self::body_residency_flag(std::env::var_os("EARTH_NATIVE_BODY_RESIDENCY"))
    }

    fn body_residency_flag(value: Option<std::ffi::OsString>) -> bool {
        value
            .and_then(|value| value.into_string().ok())
            .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
    }

    /// Evict the Earth preview stack while a non-Earth body is selected; restore them before Earth presents again. Runs ahead of
    /// `apply_weather` so a restored stack re-uploads live weather in the
    /// same frame. Every transition no-ops when nothing changed, and the
    /// shared descriptor sets stay valid throughout (1x1 fallbacks).
    fn sync_body_residency(&mut self) -> RendererResult<()> {
        if self.current_body == crate::body::Body::Earth {
            let Some(device_state) = self.device.as_mut() else { return Ok(()); };
            let Some(textures) = device_state.day_color_textures.as_mut() else { return Ok(()); };
            if !textures.earth_resident {
                let Some(hemispheres) = self.day_color.as_ref() else { return Ok(()); };
                textures.restore_earth_stack(
                    &device_state.device,
                    hemispheres,
                    None,
                    self.night_emission.as_ref(),
                    if self.cloud_look == crate::cloud_look::CloudLook::Unreal { None } else { self.cloud_previews.as_ref() },
                    self.desert_cloud_mask.as_ref(),
                    None,
                )?;
                // The evicted stack dropped the live weather or Unreal upload;
                // re-queue whichever look is active on this same frame.
                if self.cloud_look == crate::cloud_look::CloudLook::Unreal {
                    self.unreal_bound = false;
                    self.pending_look_sync = true;
                } else if self.weather.is_some() && self.pending_weather.is_none() {
                    self.pending_weather = self.weather.clone();
                }
            }
        } else if self.day_color.is_some() {
            let Some(device_state) = self.device.as_mut() else { return Ok(()); };
            if let Some(textures) = device_state.day_color_textures.as_mut() {
                textures.evict_earth_stack(&device_state.device)?;
            }
        }
        Ok(())
    }

    /// The Moon's maps for this picture. True: they are on their way.
    fn sync_moon_maps(&mut self, uniforms: &FrameUniforms) -> RendererResult<bool> {
        let in_flight = self.exposure.flight.is_some();
        let want = if self.current_body != crate::body::Body::Earth {
            MoonResidency::None
        } else {
            // From Earth orbit the Moon spans ~0.5 deg (~15-25 px), where a
            // 256x128 BC1 mip tail (0.02 MiB) is >5x oversampled; the full
            // 8K + LOLA relief (69.3 MiB) only when its apparent radius is
            // >= 0.02 rad. On a flight sooner: they take some frames to come.
            let (centre, radius) = moon_scene_sphere(uniforms);
            let dist = (0..3).map(|c| (centre[c] - uniforms.camera_position[c]).powi(2)).sum::<f32>().sqrt();
            if dist > radius && (radius / dist).asin() >= if in_flight { 0.008 } else { 0.02 } {
                MoonResidency::Full
            } else {
                MoonResidency::Thumbnail
            }
        };
        let Some(device_state) = self.device.as_mut() else { return Ok(false) };
        let Some(star_texture) = device_state.star_texture.as_mut() else { return Ok(false) };
        star_texture.sync_moon(&device_state.device, want, in_flight, self.moon_preview.as_ref())
    }

    /// What a picture needs before any output draws it: textures in place,
    /// tiles asked for, broken outputs rebuilt, the camera's exposure. None
    /// while there is nothing to draw with; else the uniforms completed, the
    /// camera, the body's shader id, and whether something is still on its
    /// way (another frame then shows it).
    fn prepare(&mut self, mut uniforms: FrameUniforms) -> RendererResult<Option<(FrameUniforms, CameraSettings, f32, bool)>> {
        if Self::body_residency_enabled() {
            self.sync_body_residency()?;
        }
        let moon_coming = self.sync_moon_maps(&uniforms)?;
        if let Err(error) = self.sync_cloud_look() {
            eprintln!("earth-native: cloud look sync failed: {error}");
            self.cloud_look = crate::cloud_look::CloudLook::Live;
            self.unreal_bound = false;
            self.pending_look_sync = false;
        }
        if let Err(error) = self.sync_ground(uniforms.unix_seconds.div_euclid(86400)) {
            eprintln!("earth-native: the ground of today is unavailable: {error}");
        }
        if let Err(error) = self.apply_weather() {
            eprintln!("weather upload failed; retaining previous fields: {error}");
            self.pending_weather = None;
        }
        if self.cloud_look == crate::cloud_look::CloudLook::Live {
            if let Err(error) = self.apply_cloud_cover() {
                eprintln!("earth-native: typical-day clouds not applied: {error}");
            }
        }
        uniforms.nasa_materials = self.nasa_materials;
        uniforms.nasa_clouds = self.nasa_clouds;
        uniforms.night_log_radiance = self.night_emission.as_ref().is_some_and(NightEmissionPreview::log_radiance);
        let resident = self.device.as_ref()
            .and_then(|device| device.day_color_textures.as_ref())
            .is_some_and(|textures| textures.earth_resident);
        if self.cloud_look == crate::cloud_look::CloudLook::Unreal && self.unreal_bound && resident {
            uniforms.live_cloud_unreal = true;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            uniforms.live_snow = crate::ground_today::snow_is_of(uniforms.unix_seconds, now)
                && self.device.as_ref()
                    .and_then(|device| device.day_color_textures.as_ref())
                    .is_some_and(|textures| textures.snow.is_some());
            uniforms.live_cloud_unreal_vt = self.device.as_ref()
                .and_then(|device| device.unreal_cloud_vt.as_ref())
                .is_some_and(UnrealCloudVt::is_active);
        } else if let Some(weather) = &self.weather {
            uniforms.weather_valid_unix_utc = weather.valid_unix_utc;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            if (now - weather.aurora_unix_utc).abs() < 6 * 3600 {
                uniforms.aurora_valid_unix_utc = weather.aurora_unix_utc;
            }
            // Off-Earth eviction drops the texture; the flag follows it.
            uniforms.live_clouds = self.live_clouds_bound && resident && weather.live_clouds(now).is_some();
            uniforms.live_aerosol = uniforms.live_clouds && weather.live_aerosol(now);
            uniforms.live_sea_ice = uniforms.live_clouds && weather.live_sea_ice(now);
            // From the texture itself: an eviction drops it (and a failed
            // reapply may leave the flag behind).
            let props_resident = self.device.as_ref()
                .and_then(|device| device.day_color_textures.as_ref())
                .is_some_and(|textures| textures.cloud_props.is_some());
            // Today's properties do not belong to synthetic clouds' shapes.
            uniforms.live_cloud_props = uniforms.live_clouds && self.cloud_props_bound && props_resident
                && (!self.synthetic_clouds || self.synthetic_props);
            let detail_resident = self.device.as_ref()
                .and_then(|device| device.day_color_textures.as_ref())
                .is_some_and(|textures| textures.cloud_detail.is_some());
            // Today's observed structure does not belong to a typical day's cover.
            uniforms.live_cloud_detail = uniforms.live_clouds && self.cloud_detail_bound && detail_resident && !self.synthetic_clouds;
            let snow_resident = self.device.as_ref()
                .and_then(|device| device.day_color_textures.as_ref())
                .is_some_and(|textures| textures.snow.is_some());
            uniforms.live_snow = uniforms.live_clouds && self.snow_bound && snow_resident;
        }
        self.process_virtual_texture(uniforms)?;
        // Fast path: outputs almost never need recreation, so skip the
        // per-frame heap allocation unless one actually does.
        if self.outputs.values().any(|target| target.needs_recreate) {
            let now = Instant::now();
            let recreations: Vec<_> = self
                .outputs
                .iter()
                .filter_map(|(output_id, target)| {
                    (target.needs_recreate && target.retry_at.map_or(true, |at| now >= at))
                        .then_some((*output_id, target.extent, target.viewport))
                })
                .collect();
            // One output failing to rebuild must not stop the others: log
            // it, retry it later, carry on. Only a lost device propagates.
            for (output_id, extent, viewport) in recreations {
                if let Err(error) = self.recreate_output(output_id, extent, viewport) {
                    let Some(target) = self.outputs.get_mut(&output_id) else { return Err(error) };
                    target.retry_at = Some(now + OUTPUT_RETRY_INTERVAL);
                    target.record_failure(output_id, "swapchain rebuild failed", error)?;
                }
            }
        }
        // The maps of the drawn body and the globes beside it.
        let mut maps_wanted = false;
        if let Some(device_state) = self.device.as_mut() {
            if let Some(star_texture) = device_state.star_texture.as_mut() {
                let [first, second] = uniforms.globes.map(|globe| globe.body());
                maps_wanted = star_texture.planets.sync(
                    &device_state.device,
                    star_texture.descriptor_set,
                    [Some(self.current_body), first, second],
                    &self.planet_previews,
                )?;
            }
        }
        if self.device.as_ref().is_none_or(|device| device.pipeline.is_none()) {
            return Ok(None);
        }
        let mut needs_redraw = maps_wanted
            || moon_coming
            || self.pending_weather.is_some()
            || (self.pending_ground && self.unreal_bound)
            || !self.vt_pending_jobs.is_empty()
            || self.vt_streamer.as_ref().is_some_and(VirtualTextureStreamer::busy)
            || !self.static_pending_jobs.is_empty()
            || self.static_streamer.as_ref().is_some_and(VirtualTextureStreamer::busy)
            || self.device.as_ref().and_then(|device| device.unreal_cloud_vt.as_ref()).is_some_and(|clouds| {
                clouds.is_active()
                    && (clouds.uploading()
                        || !self.unreal_cloud_ready.is_empty()
                        || self.unreal_cloud_streamer.as_ref().is_some_and(UnrealCloudStreamer::busy))
            });
        // Integer body id carried in `sun_direction.w` (0=Earth, 1=Jupiter,
        // 2=Mercury, 3=Mars, 4=Saturn) so the shared push-constant layout
        // stays identical across every pipeline.
        let body_selector = self.current_body.id();
        // Meter from the largest output that has a reading.
        let reading = self
            .outputs
            .iter()
            .filter(|(id, target)| !self.suspended_outputs.contains(id) && target.last_meter.is_some())
            .map(|(_, target)| target)
            .max_by_key(|target| target.extent.width as u64 * target.extent.height as u64)
            .and_then(|target| target.last_meter);
        let earth = self.current_body == crate::body::Body::Earth;
        // No exposure cap for a Sun in frame: its glare is display-relative
        // (camera_settings), so the night side and its lights stay visible.
        // With hysteresis: at the window's edge the key swapped between the
        // arc and the scene, up to ~10 stops, every frame the Sun crossed it
        // while the camera turned (a flash, then a slow recovery). It now
        // leaves only ~7 degrees and 1.5 degrees of elevation further out.
        let sunrise = earth && if self.exposure.sunrise {
            sunrise_in_view_within(&uniforms, 0.12, 1.5)
        } else {
            sunrise_in_view(&uniforms)
        };
        self.exposure.sunrise = sunrise;
        self.exposure.planet = (!earth).then(|| {
            if self.current_body == crate::body::Body::Sun {
                // The Sun itself is the subject: its photosphere's mean
                // radiance (46 200 x a white Lambert at 1 AU) at most at 0.8
                // (the range's open end), as a solar telescope's filter
                // exposes it: bright, with limb darkening and granulation.
                return 46_200.0 / 0.8 * 2f32.powf(1.5);
            }
            let solar_au = f64::from(uniforms.sun_distance_earth_radii) * crate::sky::GROUND_KM / 149_597_870.7;
            (1.0 / (solar_au * solar_au).max(1.0e-6)) as f32
        });
        if !(uniforms.live_cloud_unreal && earth) {
            self.exposure.update(reading, None, sunrise, Instant::now());
            needs_redraw |= self.exposure.converging();
        } else if let Some(stars) = self.exposure.flight {
            self.exposure.fly(unreal_preexposure().log2(), stars, Instant::now());
        } else {
            self.exposure.frame = self.exposure.frame.wrapping_add(1);
        }
        let camera = camera_settings(uniforms, body_selector, &self.exposure, earth, uniforms.live_cloud_unreal);
        Ok(Some((uniforms, camera, body_selector, needs_redraw)))
    }

    /// Draws the scene on every output and shows it, now. True: another
    /// frame is wanted (something is still loading, or this one was missed).
    pub fn render(&mut self, uniforms: FrameUniforms) -> RendererResult<bool> {
        self.close_still()?;
        let Some((uniforms, camera, body_selector, mut needs_redraw)) = self.prepare(uniforms)? else { return Ok(false) };
        let Some(device) = self.device.as_ref() else { return Ok(false) };
        let Some(pipeline) = device.pipeline.as_ref() else { return Ok(false) };
        for (id, target) in &mut self.outputs {
            if self.suspended_outputs.contains(id) {
                continue;
            }
            // Waiting for a rebuild: keep frames coming so it is retried.
            if !target.is_live() {
                needs_redraw = true;
                continue;
            }
            if target.format != pipeline.color_format {
                continue;
            }
            // Wholly under opaque windows: nothing to draw (a waiting
            // readback still gets its frame).
            if target.view == OutputView::Hidden
                && !target.debug_capture.as_ref().is_some_and(|capture| capture.pending) {
                target.drawn_share = 0.0;
                continue;
            }
            // A skipped frame (starved acquire, fence timeout) is not on
            // screen: keep the caller's frame dirty so it is retried.
            match target.render(device, pipeline, uniforms, body_selector, &camera, Goal::Screen) {
                Ok(presented) => {
                    if presented {
                        target.record_recovery(*id);
                    }
                    needs_redraw |= !presented
                        || target.needs_recreate
                        || target
                            .debug_capture
                            .as_ref()
                            .is_some_and(|capture| capture.pending);
                }
                Err(error) => {
                    // The frame may have stopped between fence reset and
                    // submit; a rebuild restores consistent sync objects.
                    target.record_failure(*id, "render failed", error)?;
                    needs_redraw = true;
                }
            }
        }
        // A surface is lost for good; once every output has lost its own,
        // nothing can render again in this process (see main.rs).
        let mut awake = self.outputs.iter().filter(|(id, _)| !self.suspended_outputs.contains(id)).peekable();
        if awake.peek().is_some() && awake.all(|(_, target)| target.surface_lost) {
            return Err(vk::Result::ERROR_SURFACE_LOST_KHR.into());
        }
        Ok(needs_redraw)
    }

    /// Begins a picture of one output for the moment `at` (seconds on the
    /// caller's clock), kept to make the frames around that moment from
    /// (`show`). It is drawn in `plan.steps` submissions: this call makes the
    /// first, `continue_still` the others. False: it could not be drawn now.
    pub fn begin_still(&mut self, output_id: u32, uniforms: FrameUniforms, at: f64, plan: StillPlan) -> RendererResult<bool> {
        self.close_still()?;
        let Some((uniforms, camera, body_selector, _)) = self.prepare(uniforms)? else { return Ok(false) };
        let ready = |target: &OutputTarget, format| target.is_live() && target.format == format && !target.needs_recreate;
        let format = self.device.as_ref().and_then(|device| device.pipeline.as_ref()).map(|pipeline| pipeline.color_format);
        let Some((target, _)) = self.outputs.get_mut(&output_id).zip(format).filter(|(target, format)| ready(target, *format)) else {
            return Ok(false);
        };
        let aside = if plan.aside { target.next_aside() } else { [0.0; 2] };
        self.still = Some(StillJob {
            output_id, uniforms, camera, body_selector,
            shot: Shot { aside, ..Shot::new(at, &uniforms) },
            step: 0,
            plan: StillPlan { steps: plan.steps.clamp(1, MAX_STILL_STEPS), ..plan },
        });
        self.continue_still()
    }

    /// Submits the next part of the still begun, if any. False: it did not,
    /// and the still is given up.
    pub fn continue_still(&mut self) -> RendererResult<bool> {
        let Some(mut job) = self.still.take() else { return Ok(false) };
        let Some(device) = self.device.as_ref() else { return Ok(false) };
        let Some(pipeline) = device.pipeline.as_ref() else { return Ok(false) };
        let Some(target) = self.outputs.get_mut(&job.output_id) else { return Ok(false) };
        let goal = Goal::Still { shot: job.shot, step: job.step, plan: job.plan };
        match target.render(device, pipeline, job.uniforms, job.body_selector, &job.camera, goal) {
            Ok(true) => {
                job.step += 1;
                if job.step < job.plan.steps {
                    self.still = Some(job);
                } else {
                    target.record_recovery(job.output_id);
                }
                Ok(true)
            }
            Ok(false) => Ok(false),
            // (The rebuild this asks for replaces the fence left waiting.)
            Err(error) => target.record_failure(job.output_id, "render failed", error).map(|()| false),
        }
    }

    /// The output whose still has parts left to submit, and how many.
    pub fn still_in_progress(&self) -> Option<(u32, u32)> {
        self.still.as_ref().map(|job| (job.output_id, job.plan.steps - job.step))
    }

    /// The GPU is done with an output's last picture: a new still can begin
    /// without waiting for it.
    pub fn picture_finished(&self, output_id: u32) -> bool {
        let (Some(device), Some(target)) = (self.device.as_ref(), self.outputs.get(&output_id)) else { return false };
        // SAFETY: a live output's fence.
        target.is_live() && unsafe { device.device.get_fence_status(target.in_flight) }.unwrap_or(true)
    }

    /// Gives up a still begun and not finished.
    pub fn close_still(&mut self) -> RendererResult<()> {
        let Some(job) = self.still.take() else { return Ok(()) };
        let (Some(device), Some(target)) = (self.device.as_ref(), self.outputs.get_mut(&job.output_id)) else { return Ok(()) };
        // Only the last submission signals the fence: let it come after the
        // ones made. The scene target is part this picture, part the last.
        target.scene_complete = false;
        unsafe { device.device.queue_submit(device.queue, &[], target.in_flight)? };
        Ok(())
    }

    /// The scene changed: no frame may be made from the stills drawn so far.
    pub fn forget_stills(&mut self, output_id: u32) -> RendererResult<()> {
        if self.still_in_progress().is_some_and(|(id, _)| id == output_id) {
            self.close_still()?;
        }
        if let Some(stills) = self.outputs.get_mut(&output_id).and_then(|target| target.stills.as_mut()) {
            stills.forget();
        }
        Ok(())
    }

    /// The last moment an output has a still for.
    pub fn last_still(&self, output_id: u32) -> Option<f64> {
        self.outputs.get(&output_id)?.stills.as_ref()?.span().map(|(_, last)| last)
    }

    /// A further still would not replace one that `at` or later needs.
    pub fn still_has_room(&self, output_id: u32, at: f64) -> bool {
        self.outputs.get(&output_id).is_some_and(|target| target.stills.as_ref().is_none_or(|stills| stills.has_room(at)))
    }

    /// Shows what `shot` sees on one output, made from its stills.
    pub fn show(&mut self, output_id: u32, shot: &Shot, past: f64) -> RendererResult<Shown> {
        let Some(device) = self.device.as_ref() else { return Ok(Shown::Skipped) };
        let Some(pipeline) = device.pipeline.as_ref() else { return Ok(Shown::Skipped) };
        let Some(target) = self.outputs.get_mut(&output_id) else { return Ok(Shown::Skipped) };
        if !target.is_live() || target.needs_recreate || target.format != pipeline.color_format {
            return Ok(Shown::Skipped);
        }
        match target.show(device, pipeline, shot, past) {
            Ok(shown) => Ok(shown),
            Err(error) => {
                target.record_failure(output_id, "showing a frame failed", error)?;
                Ok(Shown::Skipped)
            }
        }
    }

    /// Some output waits for a rebuild or a readback, which `render` does.
    pub fn needs_whole_frame(&self) -> bool {
        self.outputs.iter().filter(|(id, _)| !self.suspended_outputs.contains(id)).any(|(_, target)| {
            target.needs_recreate || !target.is_live() || target.debug_capture.as_ref().is_some_and(|capture| capture.pending)
        })
    }

    /// Ten bits a channel for swapchains made from now on, where offered.
    pub fn set_deep_colour(&mut self, deep: bool) {
        self.deep_colour = deep;
        // Every output shares one format: the first one's holds.
        if let Some(device) = self.device.as_mut().filter(|device| device.pipeline.is_none()) {
            device.deep_colour = deep;
        }
    }

    /// Bits a channel of an output's monitor: what its dither is made for.
    pub fn set_output_depth(&mut self, output_id: u32, bits: u32) {
        if let Some(target) = self.outputs.get_mut(&output_id) {
            target.depth = bits;
        }
    }

    /// GPU time of the last measured picture of an output, and of a frame
    /// shown between two of them (ms).
    pub fn output_gpu_ms(&self, output_id: u32) -> (f32, f32) {
        let period = self.device.as_ref().map_or(0.0, |device| f64::from(device.timestamp_period_ns)) / 1.0e6;
        self.outputs.get(&output_id).map_or((0.0, 0.0), |target| {
            ((target.last_gpu_ticks.iter().sum::<u64>() as f64 * period) as f32, (target.last_show_ticks as f64 * period) as f32)
        })
    }

    /// Jump cuts (camera or time set over IPC) re-meter instead of easing,
    /// so a capture right after the cut is correctly exposed.
    pub fn snap_exposure(&mut self) {
        self.exposure.cut();
    }

    /// The user is steering the camera this frame: a pan to another subject
    /// adapts at full speed instead of through the twilight limiter.
    pub fn steer_exposure(&mut self) {
        self.exposure.steer();
    }

    pub fn exposure_ev(&self) -> f32 {
        if self.cloud_look == crate::cloud_look::CloudLook::Unreal
            && self.unreal_bound
            && self.current_body == crate::body::Body::Earth
        {
            unreal_preexposure().log2()
        } else {
            self.exposure.ev
        }
    }

    /// The night series' exposure (EV 16 or below; `ExposureController::night_ev`).
    pub fn night_ev(&self) -> f32 {
        if self.cloud_look == crate::cloud_look::CloudLook::Unreal
            && self.unreal_bound
            && self.current_body == crate::body::Body::Earth
        {
            ExposureController::NIGHT_SERIES_EV
        } else {
            self.exposure.night_ev
        }
    }


    pub fn set_debug_scene(&mut self, scene_name: &str) {
        if !self.debug_screenshots || self.debug_scene_name == scene_name {
            return;
        }
        self.debug_scene_name = scene_name.to_owned();
        for target in self.outputs.values_mut() {
            if let Some(capture) = target.debug_capture.as_mut() {
                if capture.periodic {
                    capture.set_scene(scene_name);
                } else if capture.resume_scene.is_some() {
                    capture.resume_scene = Some(scene_name.to_owned());
                }
            }
        }
    }

    fn process_virtual_texture(&mut self, uniforms: FrameUniforms) -> RendererResult<()> {
        let Self { device, vt_streamer, vt_pending_jobs, static_streamer, static_pending_jobs, vt_frame, vt_errors, .. } = self;
        let Some(device) = device.as_mut() else {
            return Ok(());
        };
        let frame = *vt_frame;
        let mut day_layer = None;
        let mut static_layer = None;
        // A streaming error costs that VT's uploads this frame, never the
        // frame itself; only a lost device propagates.
        let [day_error, static_error] = vt_errors;
        for (streamer, texture, pending, last_error) in [
            (vt_streamer, device.virtual_texture.as_mut(), vt_pending_jobs, day_error),
            (static_streamer, device.static_texture.as_mut(), static_pending_jobs, static_error),
        ] {
            let (Some(stream), Some(texture)) = (streamer.as_mut(), texture) else { continue };
            if texture.layer.is_none() {
                continue;
            }
            let streamed = stream.dispatch_feedback(frame).map_err(Into::into)
                .and_then(|_| pump_vt_uploads(stream, texture, pending, &device.device, device.queue));
            match streamed {
                Ok(()) => *last_error = None,
                Err(error) if is_device_lost(error.as_ref()) => return Err(error),
                Err(error) if matches!(error.downcast_ref::<StreamError>(), Some(StreamError::Closed)) => {
                    // The I/O worker is gone: stop streaming. Resident tiles
                    // stay valid; every other page samples the resident
                    // fallback textures.
                    eprintln!("earth-native: {:?} virtual texture disabled: {error}; rendering with the fallback textures", texture.kind);
                    *streamer = None;
                    pending.clear();
                    continue;
                }
                Err(error) => {
                    let message = error.to_string();
                    if last_error.as_deref() != Some(message.as_str()) {
                        eprintln!("earth-native: {:?} virtual-texture streaming error: {message}", texture.kind);
                        *last_error = Some(message);
                    }
                }
            }
            match texture.kind {
                VtKind::Day => day_layer = texture.layer,
                VtKind::Static => static_layer = texture.layer,
            }
        }
        // Pump standalone 32K Unreal cloud tile uploads if active.
        if let (Some(streamer), Some(uvt)) = (self.unreal_cloud_streamer.as_mut(), device.unreal_cloud_vt.as_mut()) {
            if uvt.is_active() {
                while self.unreal_cloud_ready.len() < UNREAL_UPLOAD_BATCH * 2 {
                    let Some(item) = streamer.poll_ready() else { break };
                    if !uvt.holds(item.0) && !self.unreal_cloud_ready.iter().any(|(k, _)| *k == item.0) {
                        self.unreal_cloud_ready.push(item);
                    }
                }
                if unsafe { uvt.poll_upload(&device.device)? } && !self.unreal_cloud_ready.is_empty() {
                    let take = self.unreal_cloud_ready.len().min(UNREAL_UPLOAD_BATCH);
                    let batch: Vec<_> = self.unreal_cloud_ready.drain(..take).collect();
                    unsafe { uvt.submit_tiles(&device.device, device.queue, &batch)? };
                }
            }
        }
        let unreal_vt_active = device.unreal_cloud_vt.as_ref().is_some_and(UnrealCloudVt::is_active)
            && self.unreal_cloud_streamer.is_some();
        if day_layer.is_none() && static_layer.is_none() && !unreal_vt_active {
            return Ok(());
        }

        // The visible tile set changes slowly (from the ISS the camera moves
        // ~0.06 % of its altitude per frame), so the CPU feedback, ~100k ray
        // casts and the largest share of the renderer's CPU, runs every
        // `VT_FEEDBACK_INTERVAL` frames, and at once when the view jumps.
        let view = [uniforms.camera_position[0], uniforms.camera_position[1], uniforms.camera_position[2],
            uniforms.forward[0], uniforms.forward[1], uniforms.forward[2], uniforms.tan_half_fov_x];
        let jumped = self.vt_feedback_view.map_or(true, |last| {
            let distance = |v: &[f32]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            let moved = distance(&[view[0] - last[0], view[1] - last[1], view[2] - last[2]]);
            let altitude = (distance(&view[..3]) - crate::camera::SCENE_EARTH_RADIUS).max(1.0e-3);
            let turned = view[3] * last[3] + view[4] * last[4] + view[5] * last[5];
            moved > 0.01 * altitude || turned < 0.99996 || (view[6] / last[6] - 1.0).abs() > 0.01
        });
        if !jumped && self.vt_frame.wrapping_sub(self.vt_feedback_frame) < VT_FEEDBACK_INTERVAL {
            self.vt_frame = self.vt_frame.wrapping_add(1);
            return Ok(());
        }
        self.vt_feedback_frame = self.vt_frame;
        self.vt_feedback_view = Some(view);
        let outputs = self
            .outputs
            .iter()
            .filter(|(id, target)| !self.suspended_outputs.contains(id) && target.view != OutputView::Hidden)
            .map(|(_, target)| OutputDescriptor {
                viewport: target.viewport,
                physical_extent: [target.scene_extent.width, target.scene_extent.height],
            })
            .collect::<Vec<_>>();
        if outputs.is_empty() {
            self.vt_frame = self.vt_frame.wrapping_add(1);
            return Ok(());
        }
        if let (Some(streamer), Some(uvt)) = (self.unreal_cloud_streamer.as_mut(), self.device.as_mut().and_then(|d| d.unreal_cloud_vt.as_mut())) {
            if uvt.is_active() {
                let allow_mip0 = !std::env::var_os("EARTH_NATIVE_UNREAL_CLOUDS_16K")
                    .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                let wanted = collect_unreal_cloud_tiles(uniforms, &outputs, allow_mip0);
                let visible: HashSet<TileKey> = wanted.iter().copied().collect();
                uvt.touch_visible(&visible);
                streamer.request_tiles(&wanted, |k| uvt.holds(k));
            }
        }
        // One pass over the rays serves both textures. The static layer gets
        // a distinct feedback id (its file's night layer shares id 1 with
        // the day layer) and is mapped back below.
        const STATIC_FEEDBACK_ID: u16 = 0x8001;
        let mut layers = Vec::with_capacity(2);
        layers.extend(day_layer);
        layers.extend(static_layer.map(|layer| LayerDescriptor { id: STATIC_FEEDBACK_ID, ..layer }));
        let requests = self
            .vt_feedback
            .collect_requests(uniforms, &outputs, &layers, self.vt_frame);
        let (static_requests, day_requests): (Vec<_>, Vec<_>) =
            requests.into_iter().partition(|request| request.key.layer == STATIC_FEEDBACK_ID);
        let Some(device) = self.device.as_mut() else { return Ok(()) };
        if let (Some(streamer), Some(texture)) = (self.vt_streamer.as_mut(), device.virtual_texture.as_mut()) {
            if std::env::var_os("EARTH_NATIVE_VT_DEBUG").is_some() && (self.vt_frame % 60 == 0 || self.vt_frame < 5) {
                let mut mips = std::collections::BTreeMap::<u16, usize>::new();
                for request in &day_requests { *mips.entry(request.key.mip).or_default() += 1; }
                eprintln!("vt-debug frame={} requests={} by_mip={:?} resident_bytes={} pending_jobs={}",
                    self.vt_frame, day_requests.len(), mips, streamer.residency().resident_bytes(), self.vt_pending_jobs.len());
            }
            if day_layer.is_some() {
                let mut day_requests = day_requests;
                self.vt_wanted_tiles.0 = day_requests.len();
                fit_requests_to_slots(&mut day_requests, texture.allocator.states().len());
                let visible: std::collections::HashSet<TileKey> = day_requests.iter().map(|request| request.key).collect();
                texture.allocator.touch_visible(&visible);
                streamer.submit_feedback(self.vt_frame, day_requests, false);
            }
        }
        if let (Some(streamer), Some(texture), Some(layer)) = (self.static_streamer.as_mut(), device.static_texture.as_mut(), static_layer) {
            // Only the streamed levels, each with the next coarser one for the
            // shader's blend between the two nearest levels.
            let mut wanted = std::collections::BTreeMap::<TileKey, TileRequest>::new();
            let streamed = static_vt_mips(layer);
            for request in static_requests.into_iter().filter(|request| request.key.mip < streamed) {
                let key = TileKey::new(layer.id, request.key.mip, request.key.x, request.key.y);
                let parent = (key.mip + 1 < streamed).then(|| TileKey::new(layer.id, key.mip + 1, key.x / 2, key.y / 2));
                for key in std::iter::once(key).chain(parent) {
                    let entry = wanted.entry(key).or_insert(TileRequest::visible(key, 0, request.requested_frame));
                    entry.priority = entry.priority.saturating_add(request.priority);
                }
            }
            let mut static_requests: Vec<_> = wanted.into_values().collect();
            static_requests.sort_by(|left, right| right.priority.cmp(&left.priority).then_with(|| left.key.cmp(&right.key)));
            self.vt_wanted_tiles.1 = static_requests.len();
            fit_requests_to_slots(&mut static_requests, texture.allocator.states().len());
            let visible: std::collections::HashSet<TileKey> = static_requests.iter().map(|request| request.key).collect();
            texture.allocator.touch_visible(&visible);
            streamer.submit_feedback(self.vt_frame, static_requests, false);
        }
        self.vt_frame = self.vt_frame.wrapping_add(1);
        Ok(())
    }

    fn ensure_device(&mut self, surface: vk::SurfaceKHR) -> RendererResult<()> {
        if let Some(device) = self.device.as_ref() {
            let supported = unsafe {
                self.surface_loader.get_physical_device_surface_support(
                    device.physical_device,
                    device.queue_family,
                    surface,
                )?
            };
            if !supported {
                return Err("the selected GPU queue cannot present to this Wayland output".into());
            }
            return Ok(());
        }

        let physical_devices = unsafe { self.instance.enumerate_physical_devices()? };
        let selected = physical_devices.into_iter().find_map(|physical_device| {
            let queue_families = unsafe {
                self.instance
                    .get_physical_device_queue_family_properties(physical_device)
            };
            queue_families
                .iter()
                .enumerate()
                .find_map(|(index, family)| {
                    if !family.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
                        return None;
                    }
                    let present_supported = unsafe {
                        self.surface_loader
                            .get_physical_device_surface_support(
                                physical_device,
                                index as u32,
                                surface,
                            )
                            .ok()
                    };
                    present_supported
                        .filter(|supported| *supported)
                        .map(|_| (physical_device, index as u32))
                })
        });
        let Some((physical_device, queue_family)) = selected else {
            return Err("no Vulkan graphics queue can present to the Wayland surface".into());
        };

        let queue_priorities = [1.0_f32];
        let queue_info = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family)
            .queue_priorities(&queue_priorities)];
        let shader_stats_enabled = shader_stats::supported(&self.instance, physical_device);
        let mut extensions = vec![vk::KHR_SWAPCHAIN_NAME.as_ptr()];
        let incremental_present = unsafe { self.instance.enumerate_device_extension_properties(physical_device) }
            .is_ok_and(|offered| offered.iter()
                .any(|extension| extension.extension_name_as_c_str() == Ok(vk::KHR_INCREMENTAL_PRESENT_NAME)));
        if incremental_present {
            extensions.push(vk::KHR_INCREMENTAL_PRESENT_NAME.as_ptr());
        }
        if shader_stats_enabled {
            extensions.push(ash::khr::pipeline_executable_properties::NAME.as_ptr());
        }
        let mut executable_features = vk::PhysicalDevicePipelineExecutablePropertiesFeaturesKHR::default()
            .pipeline_executable_info(true);
        let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
            // What the shaders' `discard` compiles to for Vulkan 1.3.
            .shader_demote_to_helper_invocation(true)
            .synchronization2(true);
        // BC star/NASA previews require this core feature; every desktop GPU has it.
        let supported = unsafe { self.instance.get_physical_device_features(physical_device) };
        let base_features = vk::PhysicalDeviceFeatures::default()
            .texture_compression_bc(supported.texture_compression_bc == vk::TRUE)
            .sampler_anisotropy(supported.sampler_anisotropy == vk::TRUE)
            .dual_src_blend(true);
        if supported.dual_src_blend != vk::TRUE {
            return Err("the GPU lacks dual-source blending (needed for atmospheric transmittance)".into());
        }
        let mut create_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_info)
            .enabled_extension_names(&extensions)
            .enabled_features(&base_features)
            .push_next(&mut features13);
        if shader_stats_enabled {
            create_info = create_info.push_next(&mut executable_features);
        }
        let device = unsafe {
            self.instance
                .create_device(physical_device, &create_info, None)?
        };
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        let memory_properties = unsafe {
            self.instance
                .get_physical_device_memory_properties(physical_device)
        };
        let command_pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        let command_pool = match unsafe { device.create_command_pool(&command_pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe { device.destroy_device(None) };
                return Err(error.into());
            }
        };
        let timestamp_pool_info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::TIMESTAMP)
            .query_count(TIMESTAMP_OUTPUT_SLOTS * TIMESTAMP_QUERIES_PER_OUTPUT);
        let timestamp_pool = match unsafe { device.create_query_pool(&timestamp_pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe {
                    device.destroy_command_pool(command_pool, None);
                    device.destroy_device(None);
                }
                return Err(error.into());
            }
        };
        let timestamp_period_ns = unsafe {
            self.instance
                .get_physical_device_properties(physical_device)
                .limits
                .timestamp_period
        };
        let swapchain_loader = ash::khr::swapchain::Device::new(&self.instance, &device);
        let shader_stats = shader_stats_enabled.then(||
            ash::khr::pipeline_executable_properties::Device::new(&self.instance, &device));
        self.device = Some(DeviceState {
            physical_device,
            memory_properties,
            queue_family,
            device,
            queue,
            command_pool,
            timestamp_pool,
            timestamp_slots: TimestampSlots::new(),
            timestamp_period_ns,
            swapchain_loader,
            incremental_present,
            deep_colour: self.deep_colour,
            shader_stats,
            pipeline: None,
            star_texture: None,
            day_color_textures: None,
            virtual_texture: None,
            static_texture: None,
            unreal_cloud_vt: None,
            sky_luts: Vec::new(),
        });
        Ok(())
    }

    fn ensure_pipeline(&mut self, color_format: vk::Format) -> RendererResult<()> {
        let (
            memory_properties,
            max_star_image_dimension,
            max_push_constants_size,
            srgb_format_features,
            bc1_format_features,
            bc3_format_features,
            bc4_format_features,
            linear_format_features,
            max_anisotropy,
        ) = {
            let device = self
                .device
                .as_ref()
                .expect("device initialized before pipeline");
            let physical_device = device.physical_device;
            let memory_properties = unsafe {
                self.instance
                    .get_physical_device_memory_properties(physical_device)
            };
            let properties = unsafe {
                self.instance
                    .get_physical_device_properties(physical_device)
            };
            let srgb_format_properties = unsafe {
                self.instance
                    .get_physical_device_format_properties(physical_device, STAR_PANORAMA_FORMAT)
            };
            let linear_format_properties = unsafe {
                self.instance
                    .get_physical_device_format_properties(physical_device, LINEAR_PREVIEW_FORMAT)
            };
            let format_features = |format| unsafe {
                self.instance
                    .get_physical_device_format_properties(physical_device, format)
                    .optimal_tiling_features
            };
            let bc1_format_properties = unsafe {
                self.instance.get_physical_device_format_properties(
                    physical_device,
                    STAR_PANORAMA_BC1_FORMAT,
                )
            };
            (
                memory_properties,
                properties.limits.max_image_dimension2_d,
                properties.limits.max_push_constants_size,
                srgb_format_properties.optimal_tiling_features,
                bc1_format_properties.optimal_tiling_features,
                format_features(PREVIEW_BC3_SRGB_FORMAT),
                format_features(PREVIEW_BC4_FORMAT),
                linear_format_properties.optimal_tiling_features,
                {
                    let features = unsafe { self.instance.get_physical_device_features(physical_device) };
                    if features.sampler_anisotropy == vk::TRUE {
                        properties.limits.max_sampler_anisotropy.min(8.0)
                    } else {
                        0.0
                    }
                },
            )
        };
        let device = self
            .device
            .as_mut()
            .expect("device initialized before pipeline");
        if max_push_constants_size < size_of::<ShaderFrame>() as u32 {
            return Err(format!(
                "GPU supports {max_push_constants_size} push-constant bytes; celestial frame requires {}",
                size_of::<ShaderFrame>()
            )
            .into());
        }
        if let Some(pipeline) = device.pipeline.as_ref() {
            if pipeline.color_format == color_format {
                return Ok(());
            }
            return Err("Wayland outputs selected incompatible swapchain color formats".into());
        }
        // Borrow, never take: EXP-001 re-uploads these after an off-Earth
        // eviction, and the descriptors hold only paths and dimensions.
        let star_panorama = self.star_panorama.as_ref();
        let day_color = self.day_color.as_ref();
        let night_emission = self.night_emission.as_ref();
        let cloud_previews = self.cloud_previews.as_ref();
        let tiling_noise = self.tiling_noise.as_ref();
        let desert_cloud_mask = self.desert_cloud_mask.as_ref();
        let moon_preview = self.moon_preview.as_ref();
        let planet_previews = &self.planet_previews;
        let saturn_ring_preview = self.saturn_ring_preview.as_ref();
        let night_log = self.night_emission.as_ref().is_some_and(NightEmissionPreview::log_radiance);
        let pipeline = Pipeline::create(&device.device, color_format, device.shader_stats.is_some(), night_log)?;
        if let Some(loader) = &device.shader_stats {
            shader_stats::log(loader, pipeline.earth_textured, "earth_textured");
            shader_stats::log(loader, pipeline.earth_textured_unreal, "earth_textured_unreal");
            shader_stats::log(loader, pipeline.cloud_layer, "cloud_layer");
            shader_stats::log(loader, pipeline.cloud_layer_volume, "cloud_layer_volume");
            shader_stats::log(loader, pipeline.cloud_bake, "cloud_bake");
            shader_stats::log(loader, pipeline.aurora_layer, "aurora_layer");
        }
        let star_resources = StarTextureResources {
            memory_properties,
            max_image_dimension: max_star_image_dimension,
            srgb_format_features,
            bc1_format_features,
            bc3_format_features,
            bc4_format_features,
            linear_format_features,
            max_anisotropy,
            queue: device.queue,
            command_pool: device.command_pool,
            descriptor_pool: pipeline.star_descriptor_pool,
            descriptor_set_layout: pipeline.star_descriptor_set_layout,
        };
        // Each resource is released again if a later one fails, so a
        // retry on the next output configure starts clean instead of
        // leaking the previous attempt's textures.
        let mut star_texture = None;
        let mut day_color_textures = None;
        let mut vt: Option<VirtualTexture> = None;
        let mut static_texture = None;
        let mut unreal_cloud_vt: Option<UnrealCloudVt> = None;
        let start_unreal = self.cloud_look == crate::cloud_look::CloudLook::Unreal;
        let built = (|| -> RendererResult<Vec<PinnedBgraTexture>> {
            if uses_textured_celestial_pass(star_panorama.is_some(), moon_preview.is_some()) || planet_previews.any() {
                star_texture = Some(PinnedStarTexture::create(
                    &device.device,
                    &star_resources,
                    star_panorama,
                    moon_preview,
                    self.current_body,
                    saturn_ring_preview,
                )?);
            }
            day_color_textures = Some(match day_color {
                Some(hemispheres) => PinnedDayColorTextures::create(
                    &device.device,
                    &star_resources,
                    hemispheres,
                    None,
                    night_emission,
                    if start_unreal { None } else { cloud_previews },
                    if start_unreal { None } else { tiling_noise },
                    desert_cloud_mask,
                    None,
                )?,
                None => PinnedDayColorTextures::create_fallback(&device.device, &star_resources)?,
            });
            let day_vt = vt.insert(VirtualTexture::create_disabled(
                &device.device,
                &self.instance,
                device.physical_device,
                device.queue,
                device.command_pool,
                pipeline.vt_descriptor_pool,
                pipeline.vt_descriptor_set_layout,
                memory_properties,
                self.vt_config,
                VtKind::Day,
                None,
            )?);
            // Always created (1x1 and disabled without the file): the shader
            // statically uses bindings 3-7 of the day VT's set.
            let mut st = VirtualTexture::create_disabled(
                &device.device,
                &self.instance,
                device.physical_device,
                device.queue,
                device.command_pool,
                pipeline.vt_descriptor_pool,
                pipeline.vt_descriptor_set_layout,
                memory_properties,
                self.static_vt_config,
                VtKind::Static,
                Some(day_vt.descriptor_set),
            )?;
            if start_unreal {
                unsafe {
                    let _ = st.set_static_clouds_active(
                        &device.device, memory_properties, device.queue, device.command_pool, false,
                    );
                }
            }
            static_texture = Some(st);
            unreal_cloud_vt = Some(UnrealCloudVt::create_dummy(
                &device.device,
                memory_properties,
                device.queue,
                device.command_pool,
                day_vt.descriptor_set,
            )?);
            upload_sky_luts(&device.device, &star_resources)
        })();
        let sky_luts = match built {
            Ok(luts) => luts,
            Err(error) => {
                unsafe {
                    if let Some(mut uvt) = unreal_cloud_vt {
                        uvt.destroy(&device.device, device.command_pool);
                    }
                    if let Some(mut texture) = static_texture {
                        texture.destroy(&device.device, device.command_pool);
                    }
                    if let Some(mut texture) = vt {
                        texture.destroy(&device.device, device.command_pool);
                    }
                    if let Some(textures) = day_color_textures.as_ref() {
                        textures.destroy(&device.device);
                    }
                    if let Some(texture) = star_texture.as_mut() {
                        texture.destroy(&device.device);
                    }
                    pipeline.destroy(&device.device);
                }
                return Err(error);
            }
        };
        if let Some(textures) = day_color_textures.as_ref() {
            let infos: Vec<_> = sky_luts.iter().map(|texture| vk::DescriptorImageInfo::default()
                .sampler(texture.sampler)
                .image_view(texture.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)).collect();
            let writes: Vec<_> = infos.iter().enumerate().map(|(index, info)| vk::WriteDescriptorSet::default()
                .dst_set(textures.descriptor_set)
                .dst_binding(17 + index as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))).collect();
            unsafe { device.device.update_descriptor_sets(&writes, &[]) };
        }
        device.sky_luts = sky_luts;
        device.star_texture = star_texture;
        device.day_color_textures = day_color_textures;
        device.virtual_texture = vt;
        device.static_texture = static_texture;
        device.unreal_cloud_vt = unreal_cloud_vt;
        device.pipeline = Some(pipeline);
        Ok(())
    }

    fn recreate_output(
        &mut self,
        output_id: u32,
        extent: vk::Extent2D,
        viewport: LogicalRect,
    ) -> RendererResult<()> {
        let Some(device) = self.device.as_ref() else {
            return Ok(());
        };
        let Some(target) = self.outputs.get_mut(&output_id) else {
            return Ok(());
        };
        if target.extent == extent && !target.needs_recreate {
            target.viewport = viewport;
            return Ok(());
        }
        unsafe { device.device.device_wait_idle()? };
        let surface = target.surface;
        let old_swapchain = target.swapchain;
        let debug_output_name = target
            .debug_capture
            .as_ref()
            .map(|capture| capture.monitor_name.clone());
        let debug_scene_name = self.debug_scene_name.clone();
        let replacement = OutputTarget::create_with_old(
            &self.surface_loader,
            device,
            surface,
            extent,
            viewport,
            debug_output_name.as_deref(),
            &debug_scene_name,
            old_swapchain,
        )
        .and_then(|replacement| {
            if replacement.format == target.format {
                return Ok(replacement);
            }
            unsafe { replacement.destroy(&device.device, device.command_pool, &device.swapchain_loader) };
            Err("swapchain recreation changed to an incompatible color format".into())
        });
        let mut replacement = match replacement {
            Ok(replacement) => replacement,
            Err(error) => {
                // Creating with `old_swapchain` retires it even on failure,
                // so it can never present again. Release it completely and
                // retry from a null old swapchain: keeping it alive made
                // every retry fail with NATIVE_WINDOW_IN_USE.
                target.extent = extent;
                target.viewport = viewport;
                unsafe { target.release_swapchain(&device.device, device.command_pool, &device.swapchain_loader) };
                return Err(error);
            }
        };
        replacement.output_name = target.output_name.clone();
        replacement.failure = target.failure.take();
        if let (Some(old), Some(new)) = (&target.debug_capture, &mut replacement.debug_capture) {
            new.periodic = old.periodic;
            new.output_name = old.output_name.clone();
            new.resume_scene = old.resume_scene.clone();
        }
        let old_target = std::mem::replace(target, replacement);
        target.query_base = old_target.query_base;
        // (Parts of a still for the old one do not fit the new.)
        self.still.take_if(|job| job.output_id == output_id);
        unsafe {
            old_target.destroy_swapchain_resources(
                &device.device,
                device.command_pool,
                &device.swapchain_loader,
            )
        };
        Ok(())
    }
}

/// Display-relative strength of the Sun's lens glare (see `camera_settings`).
const SUN_GLARE: f64 = 0.12;


/// EARTH_NATIVE_LOOK: unset or `sen`, Sen's live ISS camera (its daytime
/// colour grade in post.frag and its exposure, see `day_compensation`);
/// `physical`, the raw-camera / EPIC colours and exposure of before;
/// `sen-ungraded`, Sen's exposure without the grade (to fit the grade).
fn look_mode() -> &'static str {
    static LOOK: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LOOK.get_or_init(|| match std::env::var("EARTH_NATIVE_LOOK").as_deref() {
        Ok("physical") => "physical".to_owned(),
        Ok("sen-ungraded") => "sen-ungraded".to_owned(),
        _ => "sen".to_owned(),
    })
}

/// The daytime Sen grade of the camera stage (post.frag).
fn sen_look() -> bool {
    look_mode() == "sen"
}

/// Sen's exposure behaviour (no day lift).
fn sen_exposure() -> bool {
    look_mode() != "physical"
}

/// 2x2 box-filter downsample of a linear BGRA8 texture. Because `unreal-aux.bgra`
/// splits vertically at `height / 2` (even), 2x2 rows never cross the seam.
#[allow(dead_code)]
fn box_downsample_bgra_2x(src: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (dw, dh) = (w / 2, h / 2);
    let mut dst = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let r0 = (2 * y) * w * 4;
        let r1 = (2 * y + 1) * w * 4;
        let out_row = y * dw * 4;
        for x in 0..dw {
            let c0 = r0 + (2 * x) * 4;
            let c1 = r1 + (2 * x) * 4;
            let o = out_row + x * 4;
            for ch in 0..4 {
                let sum = u32::from(src[c0 + ch])
                    + u32::from(src[c0 + 4 + ch])
                    + u32::from(src[c1 + ch])
                    + u32::from(src[c1 + 4 + ch]);
                dst[o + ch] = ((sum + 2) / 4) as u8;
            }
        }
    }
    dst
}

/// Pre-exposure of the standalone IncredibleEarth80K max-realism look
/// (manual exposure matching UE5's Sun 13 lux / f/4 / EV bias 9).
const UNREAL_PREEXPOSURE: f32 = 1.92;

fn unreal_preexposure() -> f32 {
    static VALUE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        std::env::var("EARTH_NATIVE_UNREAL_PREEXPOSURE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(UNREAL_PREEXPOSURE * crate::sky::UP_EXPOSURE_FACTOR)
    })
}

/// Moonlight on the Earth over the mean full Moon's: Allen's phase law
/// (10^(-0.4 (0.026 a + 4e-9 a^4)), a the phase angle in degrees), the Moon's
/// distance, and the Earth's shadow on it in a lunar eclipse (the share of the
/// Sun's disc seen from the Moon's, averaged over both discs; totality's ~1e-4
/// of refracted light is under the night sky's own).
fn moonlight_share(uniforms: &FrameUniforms) -> f64 {
    let phase_degrees = f64::from(uniforms.moon_phase_angle_radians).to_degrees();
    let phase_law = 10f64.powf(-0.4 * (0.026 * phase_degrees + 4.0e-9 * phase_degrees.powi(4)));
    let moon_distance = f64::from(uniforms.moon_distance_earth_radii).max(1.0);
    let distance_ratio = 60.27 / moon_distance;
    let unit = |v: [f32; 3]| {
        let v = v.map(f64::from);
        let length = v.iter().map(|c| c * c).sum::<f64>().sqrt().max(1.0e-9);
        v.map(|c| c / length)
    };
    let (to_moon, to_sun) = (unit(uniforms.moon_direction), unit(uniforms.sun_direction));
    let sun_distance = f64::from(uniforms.sun_distance_earth_radii).max(1.0);
    // The Earth and the Sun as the Moon sees them.
    let sun_from_moon = [0, 1, 2].map(|c| to_sun[c] * sun_distance - to_moon[c] * moon_distance);
    let sun_length = sun_from_moon.iter().map(|c| c * c).sum::<f64>().sqrt().max(1.0e-9);
    let cosine = -(0..3).map(|c| sun_from_moon[c] / sun_length * to_moon[c]).sum::<f64>();
    let separation = cosine.clamp(-1.0, 1.0).acos();
    let earth_radius = (1.0 / moon_distance).clamp(0.0, 1.0).asin();
    let blur = f64::from(uniforms.sun_radius_earth_radii) / sun_length
        + f64::from(uniforms.moon_radius_earth_radii) / moon_distance;
    let t = ((separation - (earth_radius - blur)) / (2.0 * blur).max(1.0e-9)).clamp(0.0, 1.0);
    let eclipse = t * t * (3.0 - 2.0 * t);
    phase_law * distance_ratio * distance_ratio * eclipse
}

/// The Moon's halo in the max-realism look (post.frag), over a full Moon's. The
/// look's camera stays at its daylight exposure, where a full Moon has none; a
/// night photograph shows it glowing. By the shader's night response (0.3
/// power of the light, unreal_night.glsl), once the Sun has set under the
/// camera, and none for a Moon that fills the view.
fn max_look_moon_halo(uniforms: &FrameUniforms, frame: &ShaderFrame, visible: [f64; 3]) -> [f32; 4] {
    let camera = uniforms.camera_position;
    let length = camera.iter().map(|c| c * c).sum::<f32>().sqrt().max(1.0e-6);
    let sun_height = (0..3).map(|c| camera[c] / length * frame.celestial_sun_view[c]).sum::<f32>();
    let night = 1.0 - smoothstep(-0.12, 0.02, sun_height);
    let small = 1.0 - smoothstep(0.02, 0.06, frame.celestial_moon_view[3]);
    let strength = moonlight_share(uniforms).powf(0.3) * f64::from(night * small);
    [visible[0] * strength, visible[1] * strength, visible[2] * strength, 1.0].map(|v| v as f32)
}

fn camera_settings(
    uniforms: FrameUniforms,
    body_selector: f32,
    exposure: &ExposureController,
    earth: bool,
    unreal_grade: bool,
) -> CameraSettings {
    let preexposure = if unreal_grade && earth && exposure.flight.is_none() { unreal_preexposure() } else { exposure.ev.exp2() };
    let frame = ShaderFrame::from_uniforms(uniforms, LogicalRect::default(), body_selector);
    let to_camera = |d: [f32; 4]| {
        let dot = |b: [f32; 3]| d[0] * b[0] + d[1] * b[1] + d[2] * b[2];
        [dot(uniforms.right), dot(uniforms.up), dot(uniforms.forward), d[3]]
    };
    let km_per_unit = crate::sky::GROUND_KM / f64::from(SCENE_EARTH_RADIUS);
    let camera_km = uniforms.camera_position.map(|v| f64::from(v) * km_per_unit);
    // Compute disc_visibility ONCE per body (instead of twice identically for
    // seen direction + visible irradiance).
    let (sun_vis, sun_seen) = disc_visibility(
        camera_km,
        [0, 1, 2].map(|c| f64::from(frame.celestial_sun_view[c])),
        f64::from(frame.celestial_sun_view[3]),
        earth,
    );
    let (moon_vis, moon_seen) = if earth {
        disc_visibility(
            camera_km,
            [0, 1, 2].map(|c| f64::from(frame.celestial_moon_view[c])),
            f64::from(frame.celestial_moon_view[3]),
            true,
        )
    } else {
        ([0.0; 3], [0, 1, 2].map(|c| f64::from(frame.celestial_moon_view[c])))
    };
    let pack_seen = |seen: [f64; 3], radius: f32| [seen[0] as f32, seen[1] as f32, seen[2] as f32, radius];
    let pack_source = |visible: [f64; 3], irradiance: f64, glow_through_air: bool| {
        // Behind the limb the Sun's glare keeps its reddened hue but most of
        // its strength: dimmed with the disc (to 2-30 %), the rising and
        // setting Sun lost its glow, where ISS footage shows it as the
        // brightest thing in the frame.
        let visible = if glow_through_air { visible.map(|v| v.max(0.0).powf(0.3)) } else { visible };
        let scale = f64::from(preexposure) * std::f64::consts::PI * irradiance;
        [visible[0] * scale, visible[1] * scale, visible[2] * scale, 1.0].map(|v| v as f32)
    };
    // Lunar irradiance relative to the Sun: Allen's phase law, mean full
    // Moon 2.5e-6 at 60.27 Earth radii (the shader's moonlight_scale).
    let moon_irradiance = 2.5e-6 * moonlight_share(&uniforms);
    let solar_au = f64::from(uniforms.sun_distance_earth_radii) * crate::sky::GROUND_KM / 149_597_870.7;
    // Every body is lit by the sunlight at its own distance (earth.frag), in
    // the same units: 1 is a white Lambertian under a zenith Sun at 1 AU.
    let sun_irradiance = 1.0 / (solar_au * solar_au).max(1.0e-6);
    let moon_irradiance = if earth { moon_irradiance } else { 0.0 };
    let noise = 0.003 + 0.022 * ((exposure.ev - 7.0) / 8.0).clamp(0.0, 1.0);
    CameraSettings {
        preexposure,
        // The night side's own exposure (the ISS night series) is a near-
        // Earth look: from 20-40 Earth radii out (the Moon, Orion) the
        // night side takes the camera's exposure, black beside the day.
        night_ev: if unreal_grade && earth {
            ExposureController::NIGHT_SERIES_EV
        } else {
            let distance = uniforms.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt() / SCENE_EARTH_RADIUS;
            exposure.night_ev + (exposure.ev - exposure.night_ev) * smoothstep(20.0, 40.0, distance)
        },
        post: PostFrame {
            // y: strength of the photographic grade. The planet maps are
            // processed photographs already; grading them again turned Mars
            // neon orange and Neptune cyan.
            // Plus 4: the Sen look (post.frag), unless EARTH_NATIVE_LOOK=physical.
            // Plus 8: the standalone IncredibleEarth80K ACES grade (post.frag).
            // Far out (the Moon views), the camera is Orion's, not the
            // ISS's: the Earth grade fades between 20 and 40 Earth radii,
            // leaving the processed LRO map as the planets' maps are.
            tone: [exposure.contrast(), if earth {
                let distance = uniforms.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt() / SCENE_EARTH_RADIUS;
                // post.frag decodes y: +8 flags the Unreal grade, +4 flags the
                // Sen grade, the rest is the grade's strength (1) plus night weight.
                (1.0 + exposure.night_weight()) * (1.0 - smoothstep(20.0, 40.0, distance))
                    + if sen_look() && distance < 30.0 { 4.0 } else { 0.0 }
                    + if unreal_grade { 8.0 } else { 0.0 }
            } else { 0.0 }, (exposure.frame % 4096) as f32, noise],
            sun: to_camera(pack_seen(sun_seen, frame.celestial_sun_view[3])),
            // Like the Moon, the Sun is shown as the adapted eye sees it:
            // the disc saturates (stars_textured.frag) and its glare carries
            // a fixed display-relative energy, a soft glow at any exposure.
            // The part of the disc the Moon leaves uncovered (a solar
            // eclipse seen from the camera): in totality the glare goes and
            // the corona shows (stars_textured.frag).
            sun_light: pack_source(sun_vis,
                sun_irradiance * (SUN_GLARE / (f64::from(preexposure) * sun_irradiance)).min(1.0)
                    * if earth { disc_uncovered(frame.celestial_sun_view, frame.celestial_moon_view) } else { 1.0 }, true),
            moon: to_camera(pack_seen(moon_seen, frame.celestial_moon_view[3])),
            // The Moon disc is compressed toward display white like the
            // eye's local adaptation (stars_textured.frag); so is its glare.
            // A Moon that fills the view (from Orion) is an extended,
            // metered subject: no point-source glare.
            moon_light: if unreal_grade && earth {
                max_look_moon_halo(&uniforms, &frame, moon_vis)
            } else {
                pack_source(moon_vis,
                    moon_irradiance * (0.35 / (0.12 * f64::from(preexposure) * sun_irradiance)).min(1.0)
                        * f64::from(1.0 - smoothstep(0.02, 0.06, frame.celestial_moon_view[3])), false)
            },
            earth: {
                let p = uniforms.camera_position;
                let distance = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
                let centre = [-p[0] / distance.max(1.0e-6), -p[1] / distance.max(1.0e-6), -p[2] / distance.max(1.0e-6)];
                let radius = if earth && distance > SCENE_EARTH_RADIUS { (SCENE_EARTH_RADIUS / distance).asin() } else { 0.0 };
                to_camera([centre[0], centre[1], centre[2], radius])
            },
            ..PostFrame::default()
        },
    }
}

/// The Moon for the exposure meter (post.rs `MoonMeter`) once it is large
/// enough in the view to be the subject (over ~1 degree across).
fn moon_meter(uniforms: &FrameUniforms, viewport: LogicalRect, earth: bool) -> Option<post::MoonMeter> {
    if !earth {
        return None;
    }
    let (centre, radius) = moon_scene_sphere(uniforms);
    let offset = [0, 1, 2].map(|c| centre[c] - uniforms.camera_position[c]);
    let distance = offset.iter().map(|c| c * c).sum::<f32>().sqrt();
    if distance <= radius {
        return None;
    }
    let weight = smoothstep(0.02, 0.06, (radius / distance).asin());
    if weight <= 0.0 {
        return None;
    }
    let s = uniforms.sun_direction;
    let s_length = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt().max(1.0e-9);
    let sun_distance = uniforms.sun_distance_earth_radii.max(1.0) * SCENE_EARTH_RADIUS;
    let sun = [s[0] / s_length * sun_distance, -s[1] / s_length * sun_distance, s[2] / s_length * sun_distance];
    let to_sun = [0, 1, 2].map(|c| sun[c] - centre[c]);
    let to_sun_length = to_sun.iter().map(|c| c * c).sum::<f32>().sqrt().max(1.0e-9);
    let solar_au = f64::from(uniforms.sun_distance_earth_radii) * crate::sky::GROUND_KM / 149_597_870.7;
    Some(post::MoonMeter {
        camera: uniforms.camera_position,
        forward: uniforms.forward,
        right: uniforms.right,
        up: uniforms.up,
        tan_half: [uniforms.tan_half_fov_x, uniforms.tan_half_fov_y],
        focus: [uniforms.focus_x, uniforms.focus_y],
        canvas: [uniforms.canvas.width, uniforms.canvas.height],
        viewport: [viewport.x, viewport.y, viewport.width, viewport.height],
        centre,
        radius,
        sun: to_sun.map(|c| c / to_sun_length),
        sun_irradiance: (1.0 / (solar_au * solar_au).max(1.0e-6)) as f32,
        weight,
    })
}

/// Fraction of a disc (direction xyz, angular radius w) not covered by a
/// second disc in front of it: two circles' overlap on the sky.
fn disc_uncovered(back: [f32; 4], front: [f32; 4]) -> f64 {
    let (r1, r2) = (f64::from(back[3]).max(1.0e-9), f64::from(front[3]).max(0.0));
    let dot = (f64::from(back[0]) * f64::from(front[0]) + f64::from(back[1]) * f64::from(front[1]) + f64::from(back[2]) * f64::from(front[2])).clamp(-1.0, 1.0);
    let d = dot.acos();
    if dot <= 0.0 || d >= r1 + r2 {
        return 1.0;
    }
    if d <= (r2 - r1).max(0.0) {
        return 0.0;
    }
    if d <= r1 - r2 {
        return 1.0 - (r2 * r2) / (r1 * r1);
    }
    let a = (d * d + r1 * r1 - r2 * r2) / (2.0 * d * r1);
    let b = (d * d + r2 * r2 - r1 * r1) / (2.0 * d * r2);
    let overlap = r1 * r1 * a.clamp(-1.0, 1.0).acos() + r2 * r2 * b.clamp(-1.0, 1.0).acos()
        - 0.5 * ((-d + r1 + r2) * (d + r1 - r2) * (d - r1 + r2) * (d + r1 + r2)).max(0.0).sqrt();
    (1.0 - overlap / (std::f64::consts::PI * r1 * r1)).clamp(0.0, 1.0)
}

/// Bakes the physical and Unreal atmosphere tables (sky.rs), stacks them with
/// a two-row border seam, and uploads them as half floats.
fn upload_sky_luts(device: &Device, resources: &StarTextureResources) -> RendererResult<Vec<PinnedBgraTexture>> {
    let started = Instant::now();
    let physical = crate::sky::bake();
    let unreal = crate::sky::bake_unreal();
    let specs = [
        (&physical.transmittance, &unreal.transmittance, crate::sky::TRANSMITTANCE_WIDTH, crate::sky::TRANSMITTANCE_HEIGHT, "sky transmittance LUT"),
        (&physical.multiscatter, &unreal.multiscatter, crate::sky::MULTISCATTER_SIZE, crate::sky::MULTISCATTER_SIZE, "sky multiple-scattering LUT"),
        (&physical.irradiance, &unreal.irradiance, crate::sky::IRRADIANCE_WIDTH, crate::sky::IRRADIANCE_HEIGHT, "sky irradiance LUT"),
    ];
    let mut textures = Vec::with_capacity(specs.len());
    for (table, unreal_table, width, height, label) in specs {
        let stacked = crate::sky::stack_tables(table, unreal_table, width, height);
        let bytes = crate::sky::rgba16f_bytes(&stacked);
        match PinnedBgraTexture::create(device, resources, SKY_LUT_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE,
            width as u32, (2 * height + 2) as u32, &bytes, label)
        {
            Ok(texture) => textures.push(texture),
            Err(error) => {
                unsafe { for texture in &textures { texture.destroy(device); } }
                return Err(error);
            }
        }
    }
    eprintln!("earth-native: atmosphere tables baked in {:?}", started.elapsed());
    // Relief normals (binding 20): GEBCO slopes as BC5, or flat.
    let relief = match std::env::var_os("EARTH_NATIVE_RELIEF") {
        Some(path) => crate::day_color::load_preview_texture("EARTH_NATIVE_RELIEF", path, crate::day_color::PreviewColorSpace::Linear)
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
            .and_then(|texture| {
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT,
                    vk::SamplerAddressMode::CLAMP_TO_EDGE, &texture, mapped.bytes(), "relief normals")
            }),
        None => Err("unset".into()),
    };
    let relief = match relief {
        Ok(texture) => {
            eprintln!("earth-native: relief normals {}", std::env::var("EARTH_NATIVE_RELIEF").unwrap_or_default());
            texture
        }
        Err(error) => {
            if std::env::var_os("EARTH_NATIVE_RELIEF").is_some() {
                eprintln!("earth-native: relief normals unavailable ({error}); using a flat surface");
            }
            match PinnedBgraTexture::create(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, 1, 1, &[128, 128, 128, 255], "flat relief") {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe { for texture in &textures { texture.destroy(device); } }
                    return Err(error);
                }
            }
        }
    };
    textures.push(relief);
    Ok(textures)
}

impl Drop for Renderer {
    fn drop(&mut self) {
        unsafe {
            if let Some(device) = self.device.as_mut() {
                let _ = device.device.device_wait_idle();
                for (_, target) in self.outputs.drain() {
                    let surface = target.surface;
                    target.destroy(
                        &device.device,
                        device.command_pool,
                        &device.swapchain_loader,
                    );
                    self.surface_loader.destroy_surface(surface, None);
                }
                if let Some(textures) = device.day_color_textures.as_ref() {
                    textures.destroy(&device.device);
                }
                for texture in device.sky_luts.drain(..) {
                    texture.destroy(&device.device);
                }
                if let Some(mut unreal_cloud_vt) = device.unreal_cloud_vt.take() {
                    unreal_cloud_vt.destroy(&device.device, device.command_pool);
                }
                if let Some(mut virtual_texture) = device.virtual_texture.take() {
                    virtual_texture.destroy(&device.device, device.command_pool);
                }
                if let Some(mut static_texture) = device.static_texture.take() {
                    static_texture.destroy(&device.device, device.command_pool);
                }
                if let Some(texture) = device.star_texture.as_mut() {
                    texture.destroy(&device.device);
                }
                if let Some(pipeline) = device.pipeline.as_ref() {
                    pipeline.destroy(&device.device);
                }
                device
                    .device
                    .destroy_command_pool(device.command_pool, None);
                device
                    .device
                    .destroy_query_pool(device.timestamp_pool, None);
                device.device.destroy_device(None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

impl Pipeline {
    fn create(device: &Device, color_format: vk::Format, capture_statistics: bool, night_log: bool) -> RendererResult<Self> {
        let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/earth.vert.spv"
        ))))?;
        let stars_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/stars.frag.spv"
        ))))?;
        let stars_textured_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/stars_textured.frag.spv"
        ))))?;
        let earth_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/earth.frag.spv"
        ))))?;
        let earth_textured_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/earth_textured.frag.spv"
        ))))?;
        let vertex_module_info = vk::ShaderModuleCreateInfo::default().code(&vertex_code);
        let stars_procedural_module_info = vk::ShaderModuleCreateInfo::default().code(&stars_code);
        let stars_textured_module_info =
            vk::ShaderModuleCreateInfo::default().code(&stars_textured_code);
        let earth_module_info = vk::ShaderModuleCreateInfo::default().code(&earth_code);
        let earth_textured_module_info =
            vk::ShaderModuleCreateInfo::default().code(&earth_textured_code);
        let vertex_module = unsafe { device.create_shader_module(&vertex_module_info, None)? };
        let stars_procedural_module =
            match unsafe { device.create_shader_module(&stars_procedural_module_info, None) } {
                Ok(module) => module,
                Err(error) => {
                    unsafe { device.destroy_shader_module(vertex_module, None) };
                    return Err(error.into());
                }
            };
        let stars_textured_module =
            match unsafe { device.create_shader_module(&stars_textured_module_info, None) } {
                Ok(module) => module,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                    }
                    return Err(error.into());
                }
            };
        let earth_module = match unsafe { device.create_shader_module(&earth_module_info, None) } {
            Ok(module) => module,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                }
                return Err(error.into());
            }
        };
        let earth_textured_module =
            match unsafe { device.create_shader_module(&earth_textured_module_info, None) } {
                Ok(module) => module,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                        device.destroy_shader_module(stars_textured_module, None);
                        device.destroy_shader_module(earth_module, None);
                    }
                    return Err(error.into());
                }
            };
        let descriptor_bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(9)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(10)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(11)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(12)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(13)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(14)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(15)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),            // Hipparcos star catalogue (star set only, stars_points.vert).
            vk::DescriptorSetLayoutBinding::default()
                .binding(16)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::VERTEX),
            // Atmosphere tables (Earth set only): transmittance, multiple
            // scattering, sky irradiance.
            vk::DescriptorSetLayoutBinding::default()
                .binding(17)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(18)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(19)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            // GEBCO relief normals (Earth set only).
            vk::DescriptorSetLayoutBinding::default()
                .binding(20)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            // LOLA relief normals and heights of the Moon (star set only).
            vk::DescriptorSetLayoutBinding::default()
                .binding(21)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(22)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let descriptor_layout_info =
            vk::DescriptorSetLayoutCreateInfo::default().bindings(&descriptor_bindings);
        let star_descriptor_set_layout =
            match unsafe { device.create_descriptor_set_layout(&descriptor_layout_info, None) } {
                Ok(layout) => layout,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                        device.destroy_shader_module(stars_textured_module, None);
                        device.destroy_shader_module(earth_module, None);
                        device.destroy_shader_module(earth_textured_module, None);
                    }
                    return Err(error.into());
                }
            };
        let descriptor_pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(23 * (2 + MAX_GLOBES as u32))];
        let descriptor_pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(2 + MAX_GLOBES as u32)
            .pool_sizes(&descriptor_pool_sizes);
        let star_descriptor_pool =
            match unsafe { device.create_descriptor_pool(&descriptor_pool_info, None) } {
                Ok(pool) => pool,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                        device.destroy_shader_module(stars_textured_module, None);
                        device.destroy_shader_module(earth_module, None);
                        device.destroy_shader_module(earth_textured_module, None);
                        device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                    }
                    return Err(error.into());
                }
            };
        let vt_bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            // Static VT (VtKind::Static): page table, parameters, night,
            // cloud and relief atlases.
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(4)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            // Dedicated 2D BC4 tile cache for 32K/16K IncredibleEarth80K clouds
            // (atlas at binding 8, R32_UINT 128x64x2 page table at binding 9).
            vk::DescriptorSetLayoutBinding::default()
                .binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(9)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let vt_layout_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&vt_bindings);
        let vt_descriptor_set_layout = match unsafe {
            device.create_descriptor_set_layout(&vt_layout_info, None)
        } {
            Ok(layout) => layout,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error.into());
            }
        };
        let vt_pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(8),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(2),
        ];
        let vt_pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(1)
            .pool_sizes(&vt_pool_sizes);
        let vt_descriptor_pool = match unsafe { device.create_descriptor_pool(&vt_pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_set_layout(vt_descriptor_set_layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error.into());
            }
        };
        // Freed on every early return below unless handed to the Pipeline.
        struct SharedGuard<'a> {
            device: &'a Device,
            shared: Option<CloudLayerShared>,
        }
        impl Drop for SharedGuard<'_> {
            fn drop(&mut self) {
                if let Some(shared) = self.shared.take() {
                    unsafe { shared.destroy(self.device) };
                }
            }
        }
        let mut cloud_shared = match CloudLayerShared::create(device) {
            Ok(shared) => SharedGuard { device, shared: Some(shared) },
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_pool(vt_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(vt_descriptor_set_layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let push_constants = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(size_of::<ShaderFrame>() as u32)];
        let cloud_set_layout = cloud_shared.shared.as_ref().map_or(vk::DescriptorSetLayout::null(), |shared| shared.set_layout);
        let body_points_shared = match BodyPointsShared::create(device) {
            Ok(shared) => shared,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_pool(vt_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(vt_descriptor_set_layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        // Released with the pipeline below, or here if it is never built.
        struct BodyGuard<'a> { device: &'a Device, shared: Option<BodyPointsShared> }
        impl Drop for BodyGuard<'_> {
            fn drop(&mut self) {
                if let Some(shared) = self.shared.take() {
                    unsafe { shared.destroy(self.device) };
                }
            }
        }
        let mut body_points_shared = BodyGuard { device, shared: Some(body_points_shared) };
        let body_set_layout = body_points_shared.shared.as_ref().map_or(vk::DescriptorSetLayout::null(), |shared| shared.set_layout);
        let set_layouts = [star_descriptor_set_layout, vt_descriptor_set_layout, cloud_set_layout, body_set_layout];
        let layout_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts)
            .push_constant_ranges(&push_constants);
        let layout = match unsafe { device.create_pipeline_layout(&layout_info, None) } {
            Ok(layout) => layout,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_pool(vt_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(vt_descriptor_set_layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error.into());
            }
        };
        let stars_procedural = create_graphics_pipeline(
            device,
            vertex_module,
            stars_procedural_module,
            layout,
            HDR_FORMAT,
            Blend::Opaque,
        );
        let stars_procedural = match stars_procedural {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let stars_textured = create_graphics_pipeline(
            device,
            vertex_module,
            stars_textured_module,
            layout,
            HDR_FORMAT,
            Blend::Opaque,
        );
        let stars_textured = match stars_textured {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let earth_procedural = create_graphics_pipeline(
            device,
            vertex_module,
            earth_module,
            layout,
            HDR_FORMAT,
            Blend::Transmittance,
        );
        let earth_procedural = match earth_procedural {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let earth_textured = create_graphics_pipeline_with_flags(
            device,
            vertex_module,
            earth_textured_module,
            layout,
            HDR_FORMAT,
            Blend::Transmittance,
            if capture_statistics { vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR } else { vk::PipelineCreateFlags::empty() },
            0,
            night_log,
            0,
        );
        let earth_textured_unreal = create_graphics_pipeline_with_flags(
            device,
            vertex_module,
            earth_textured_module,
            layout,
            HDR_FORMAT,
            Blend::Transmittance,
            if capture_statistics { vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR } else { vk::PipelineCreateFlags::empty() },
            0,
            night_log,
            1,
        );
        // The exposure meter's two draws of each Earth material.
        let meter = MeterPipelines::create(device, vertex_module, earth_textured_module, earth_module, layout, night_log);
        unsafe {
            device.destroy_shader_module(vertex_module, None);
            device.destroy_shader_module(stars_procedural_module, None);
            device.destroy_shader_module(stars_textured_module, None);
            device.destroy_shader_module(earth_module, None);
            device.destroy_shader_module(earth_textured_module, None);
        }
        let (earth_textured, earth_textured_unreal) = match (earth_textured, earth_textured_unreal) {
            (Ok(p0), Ok(p1)) => (p0, p1),
            (p0, p1) => {
                unsafe {
                    if let Ok(p) = p0 { device.destroy_pipeline(p, None); }
                    if let Ok(p) = p1 { device.destroy_pipeline(p, None); }
                    if let Ok(meter) = &meter {
                        meter.destroy(device);
                    }
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err("could not create textured Earth pipelines".into());
            }
        };
        let meter = match meter {
            Ok(meter) => meter,
            Err(error) => {
                unsafe {
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline(earth_textured, None);
                    device.destroy_pipeline(earth_textured_unreal, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let (star_points_layout, star_points) =
            match create_star_points_pipeline(device, star_descriptor_set_layout, HDR_FORMAT) {
                Ok(created) => created,
                Err(error) => {
                    unsafe {
                        meter.destroy(device);
                        device.destroy_pipeline(stars_procedural, None);
                        device.destroy_pipeline(stars_textured, None);
                        device.destroy_pipeline(earth_procedural, None);
                        device.destroy_pipeline(earth_textured, None);
                        device.destroy_pipeline(earth_textured_unreal, None);
                        device.destroy_pipeline_layout(layout, None);
                        device.destroy_descriptor_pool(star_descriptor_pool, None);
                        device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                    }
                    return Err(error);
                }
            };
        let post = match PostPipeline::create(device, color_format) {
            Ok(post) => post,
            Err(error) => {
                unsafe {
                    meter.destroy(device);
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline(earth_textured, None);
                    device.destroy_pipeline(earth_textured_unreal, None);
                    device.destroy_pipeline(star_points, None);
                    device.destroy_pipeline_layout(star_points_layout, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let between = match BetweenPipeline::create(device, color_format) {
            Ok(between) => between,
            Err(error) => {
                unsafe {
                    post.destroy(device);
                    meter.destroy(device);
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline(earth_textured, None);
                    device.destroy_pipeline(earth_textured_unreal, None);
                    device.destroy_pipeline(star_points, None);
                    device.destroy_pipeline_layout(star_points_layout, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let mut pipeline = Self {
            post,
            between,
            star_points_layout,
            star_points,
            color_format,
            layout,
            star_descriptor_set_layout,
            star_descriptor_pool,
            vt_descriptor_set_layout,
            vt_descriptor_pool,
            stars_procedural,
            stars_textured,
            earth_procedural,
            earth_textured,
            earth_textured_unreal,
            meter,
            cloud_shared: cloud_shared.shared.take().expect("cloud layer set created above"),
            body_points_shared: body_points_shared.shared.take().expect("body point set created above"),
            cloud_layer: vk::Pipeline::null(),
            cloud_layer_volume: vk::Pipeline::null(),
            cloud_bake: vk::Pipeline::null(),
            aurora_layer: vk::Pipeline::null(),
        };
        let layer_code = include_bytes!(concat!(env!("OUT_DIR"), "/cloud_layer.frag.spv"));
        let bake_code = include_bytes!(concat!(env!("OUT_DIR"), "/cloud_bake.frag.spv"));
        let aurora_code = include_bytes!(concat!(env!("OUT_DIR"), "/aurora_layer.frag.spv"));
        let created = create_cloud_pipeline(device, layout, capture_statistics, layer_code, &CLOUD_LAYER_FORMATS, 0)
            .and_then(|cloud_layer| {
                pipeline.cloud_layer = cloud_layer;
                create_cloud_pipeline(device, layout, capture_statistics, layer_code, &CLOUD_LAYER_FORMATS, 1)
            })
            .and_then(|cloud_layer_volume| {
                pipeline.cloud_layer_volume = cloud_layer_volume;
                create_cloud_pipeline(device, layout, capture_statistics, bake_code, &[CLOUD_BAKE_FORMAT], 0)
            })
            .and_then(|cloud_bake| {
                pipeline.cloud_bake = cloud_bake;
                create_cloud_pipeline(device, layout, capture_statistics, aurora_code, &AURORA_FORMATS, 0)
            });
        match created {
            Ok(aurora_layer) => pipeline.aurora_layer = aurora_layer,
            Err(error) => {
                unsafe { pipeline.destroy(device) };
                return Err(error);
            }
        }
        Ok(pipeline)
    }

    unsafe fn destroy(&self, device: &Device) {
        self.post.destroy(device);
        self.between.destroy(device);
        self.meter.destroy(device);
        device.destroy_pipeline(self.cloud_layer, None);
        device.destroy_pipeline(self.cloud_layer_volume, None);
        device.destroy_pipeline(self.cloud_bake, None);
        device.destroy_pipeline(self.aurora_layer, None);
        self.cloud_shared.destroy(device);
        self.body_points_shared.destroy(device);
        device.destroy_pipeline(self.stars_procedural, None);
        device.destroy_pipeline(self.stars_textured, None);
        device.destroy_pipeline(self.earth_procedural, None);
        device.destroy_pipeline(self.earth_textured, None);
        device.destroy_pipeline(self.earth_textured_unreal, None);
        device.destroy_pipeline(self.star_points, None);
        device.destroy_pipeline_layout(self.star_points_layout, None);
        device.destroy_pipeline_layout(self.layout, None);
        device.destroy_descriptor_pool(self.vt_descriptor_pool, None);
        device.destroy_descriptor_set_layout(self.vt_descriptor_set_layout, None);
        device.destroy_descriptor_pool(self.star_descriptor_pool, None);
        device.destroy_descriptor_set_layout(self.star_descriptor_set_layout, None);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Blend {
    Opaque,
    Additive,
    /// Dual-source: premultiplied radiance plus per-channel transmittance of
    /// what lies behind (the air reddens the Sun and stars it covers).
    Transmittance,
}

/// The cloud pre-pass, the volume's bake and the aurora: the Earth's full-screen
/// triangle with the shared layout (they read sets 0 and 1 as the Earth
/// pass does), writing their attachments opaque. `volume` is constant_id 0
/// (cloud_volume.glsl VOLUME_PIPELINE).
fn create_cloud_pipeline(
    device: &Device,
    layout: vk::PipelineLayout,
    capture_statistics: bool,
    fragment_spv: &[u8],
    formats: &[vk::Format],
    volume: i32,
) -> RendererResult<vk::Pipeline> {
    let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/earth.vert.spv"))))?;
    let fragment_code = read_spv(&mut Cursor::new(fragment_spv))?;
    unsafe {
        let vertex = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vertex_code), None)?;
        let fragment = match device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&fragment_code), None) {
            Ok(module) => module,
            Err(error) => {
                device.destroy_shader_module(vertex, None);
                return Err(error.into());
            }
        };
        let entry_name = CString::new("main")?;
        let entries = [vk::SpecializationMapEntry::default().constant_id(0).offset(0).size(4)];
        let data = volume.to_ne_bytes();
        let specialization = vk::SpecializationInfo::default().map_entries(&entries).data(&data);
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vertex)
                .name(&entry_name),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(fragment)
                .name(&entry_name)
                .specialization_info(&specialization),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let attachment = vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(false)
            .color_write_mask(vk::ColorComponentFlags::RGBA);
        let color_attachments = vec![attachment; formats.len()];
        let color_blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&color_attachments);
        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
        let mut rendering_info = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(formats);
        let pipeline_info = [vk::GraphicsPipelineCreateInfo::default()
            .flags(if capture_statistics { vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR } else { vk::PipelineCreateFlags::empty() })
            .push_next(&mut rendering_info)
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic_state)
            .layout(layout)
            .render_pass(vk::RenderPass::null())];
        let created = device.create_graphics_pipelines(vk::PipelineCache::null(), &pipeline_info, None);
        device.destroy_shader_module(vertex, None);
        device.destroy_shader_module(fragment, None);
        match created {
            Ok(mut pipelines) => Ok(pipelines.remove(0)),
            Err((pipelines, error)) => {
                for pipeline in pipelines {
                    device.destroy_pipeline(pipeline, None);
                }
                Err(error.into())
            }
        }
    }
}

/// Layout (star texture set + `StarFrame` push constants) and additive
/// pipeline for the per-star quads.
fn create_star_points_pipeline(
    device: &Device,
    star_descriptor_set_layout: vk::DescriptorSetLayout,
    color_format: vk::Format,
) -> RendererResult<(vk::PipelineLayout, vk::Pipeline)> {
    let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/stars_points.vert.spv"))))?;
    let fragment_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/stars_points.frag.spv"))))?;
    let set_layouts = [star_descriptor_set_layout];
    let push_ranges = [vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::VERTEX)
        .offset(0)
        .size(size_of::<StarFrame>() as u32)];
    let layout_info = vk::PipelineLayoutCreateInfo::default()
        .set_layouts(&set_layouts)
        .push_constant_ranges(&push_ranges);
    let layout = unsafe { device.create_pipeline_layout(&layout_info, None) }?;
    let modules = unsafe {
        let vertex = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vertex_code), None);
        let fragment = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&fragment_code), None);
        match (vertex, fragment) {
            (Ok(vertex), Ok(fragment)) => Ok((vertex, fragment)),
            (vertex, fragment) => {
                for module in [vertex.ok(), fragment.ok()].into_iter().flatten() {
                    device.destroy_shader_module(module, None);
                }
                device.destroy_pipeline_layout(layout, None);
                Err(vertex.err().or(fragment.err()).unwrap_or(vk::Result::ERROR_UNKNOWN))
            }
        }
    }?;
    let pipeline = create_graphics_pipeline(device, modules.0, modules.1, layout, color_format, Blend::Additive);
    unsafe {
        device.destroy_shader_module(modules.0, None);
        device.destroy_shader_module(modules.1, None);
    }
    match pipeline {
        Ok(pipeline) => Ok((layout, pipeline)),
        Err(error) => {
            unsafe { device.destroy_pipeline_layout(layout, None) };
            Err(error)
        }
    }
}

fn create_graphics_pipeline(
    device: &Device,
    vertex_module: vk::ShaderModule,
    fragment_module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    color_format: vk::Format,
    blend: Blend,
) -> RendererResult<vk::Pipeline> {
    create_graphics_pipeline_with_flags(device, vertex_module, fragment_module, layout, color_format, blend, vk::PipelineCreateFlags::empty(), 0, false, 0)
}

/// `meter_mode` 1 or 2 specialises an Earth shader (constant 0,
/// `METER_MODE`) into one of the exposure meter's draws, writing only its
/// channel (red or green; draw 1 also the city light in blue) and the
/// coverage (alpha, draw 1). `night_log` (constant 1, `NIGHT_ENCODING`)
/// selects the VIIRS-like log-radiance decode of the night lights, so only
/// one decode is compiled (both at run time cost 8 registers). `cloud_look`
/// (constant 2, `CLOUD_LOOK`) specializes `earth_textured.frag` and
/// `post.frag` for standalone Unreal mode, dead-code-eliminating Live paths.
#[allow(clippy::too_many_arguments)]
fn create_graphics_pipeline_with_flags(
    device: &Device,
    vertex_module: vk::ShaderModule,
    fragment_module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    color_format: vk::Format,
    blend: Blend,
    flags: vk::PipelineCreateFlags,
    meter_mode: i32,
    night_log: bool,
    cloud_look: i32,
) -> RendererResult<vk::Pipeline> {
    let entry_name = CString::new("main")?;
    let spec_entries = [
        vk::SpecializationMapEntry::default().constant_id(0).offset(0).size(4),
        vk::SpecializationMapEntry::default().constant_id(1).offset(4).size(4),
        vk::SpecializationMapEntry::default().constant_id(2).offset(8).size(4),
    ];
    let mut spec_data = [0u8; 12];
    spec_data[..4].copy_from_slice(&meter_mode.to_ne_bytes());
    spec_data[4..8].copy_from_slice(&i32::from(night_log).to_ne_bytes());
    spec_data[8..12].copy_from_slice(&cloud_look.to_ne_bytes());
    let spec_info = vk::SpecializationInfo::default().map_entries(&spec_entries).data(&spec_data);
    let mut fragment_stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::FRAGMENT)
        .module(fragment_module)
        .name(&entry_name);
    if meter_mode != 0 || night_log || cloud_look != 0 {
        fragment_stage = fragment_stage.specialization_info(&spec_info);
    }
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex_module)
            .name(&entry_name),
        fragment_stage,
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    // Additive keeps the destination alpha: (0 * src) + (1 * dst).
    let (src_color, dst_color, src_alpha, dst_alpha) = match blend {
        Blend::Additive => (vk::BlendFactor::ONE, vk::BlendFactor::ONE, vk::BlendFactor::ZERO, vk::BlendFactor::ONE),
        _ => (vk::BlendFactor::ONE, vk::BlendFactor::SRC1_COLOR, vk::BlendFactor::ONE, vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
    };
    let color_attachment = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(blend != Blend::Opaque)
        .src_color_blend_factor(src_color)
        .dst_color_blend_factor(dst_color)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(src_alpha)
        .dst_alpha_blend_factor(dst_alpha)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(match meter_mode {
            0 => vk::ColorComponentFlags::RGBA,
            1 => vk::ColorComponentFlags::R | vk::ColorComponentFlags::B | vk::ColorComponentFlags::A,
            _ => vk::ColorComponentFlags::G,
        })];
    let color_blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&color_attachment);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let color_formats = [color_format];
    let mut rendering_info =
        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&color_formats);
    let pipeline_info = [vk::GraphicsPipelineCreateInfo::default()
        .flags(flags)
        .push_next(&mut rendering_info)
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&color_blend)
        .dynamic_state(&dynamic_state)
        .layout(layout)
        .render_pass(vk::RenderPass::null())];
    match unsafe {
        device.create_graphics_pipelines(vk::PipelineCache::null(), &pipeline_info, None)
    } {
        Ok(mut pipelines) => Ok(pipelines.remove(0)),
        Err((pipelines, error)) => {
            unsafe {
                for pipeline in pipelines {
                    device.destroy_pipeline(pipeline, None);
                }
            }
            Err(error.into())
        }
    }
}

impl PinnedBgraTexture {
    #[allow(clippy::too_many_arguments)]
    fn create(
        device: &Device,
        resources: &StarTextureResources,
        format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        width: u32,
        height: u32,
        bytes: &[u8],
        label: &str,
    ) -> RendererResult<Self> {
        let mips = [StarPanoramaMip {
            byte_offset: 0,
            width,
            height,
        }];
        Self::create_mipped(
            device,
            resources,
            format,
            address_mode_v,
            width,
            height,
            &mips,
            bytes,
            label,
        )
    }

    /// Uploads a preview texture: raw BGRA8 as `bgra_format`, or its offline
    /// block-compressed mips, whose colour space follows `bgra_format`.
    fn create_from_preview(
        device: &Device,
        resources: &StarTextureResources,
        bgra_format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        texture: &PreviewTexture,
        bytes: &[u8],
        label: &str,
    ) -> RendererResult<Self> {
        let (width, height) = texture.extent();
        if texture.block_format().is_none() {
            return Self::create(device, resources, bgra_format, address_mode_v, width, height, bytes, label);
        }
        let format = Self::preview_format(bgra_format, texture, label)?;
        Self::create_mipped(device, resources, format, address_mode_v, width, height, texture.mips(), bytes, label)
    }

    /// What a preview texture is in VRAM: `bgra_format`, or the
    /// block-compressed format whose colour space follows it.
    fn preview_format(bgra_format: vk::Format, texture: &PreviewTexture, label: &str) -> RendererResult<vk::Format> {
        let srgb = bgra_format == STAR_PANORAMA_FORMAT;
        Ok(match texture.block_format() {
            None => bgra_format,
            Some(BlockFormat::Bc1) if srgb => STAR_PANORAMA_BC1_FORMAT,
            Some(BlockFormat::Bc1) => return Err(format!("{label}: BC1 previews must be sRGB colour").into()),
            Some(BlockFormat::Bc3) if srgb => PREVIEW_BC3_SRGB_FORMAT,
            Some(BlockFormat::Bc3) => PREVIEW_BC3_LINEAR_FORMAT,
            // Single-channel data; sRGB-encoded sources decode in the shader.
            Some(BlockFormat::Bc4) => PREVIEW_BC4_FORMAT,
            Some(BlockFormat::Bc5) => PREVIEW_BC5_FORMAT,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn create_mipped(
        device: &Device,
        resources: &StarTextureResources,
        format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        width: u32,
        height: u32,
        mips: &[StarPanoramaMip],
        bytes: &[u8],
        label: &str,
    ) -> RendererResult<Self> {
        if mips.is_empty() {
            return Err(format!("{label} has no mip levels").into());
        }
        // Canonical colour/mask previews (and the rings' radial strip, one
        // texel high) get a one-time GPU mip bake. Raw
        // 5x5 normal pages cannot be filtered across their unrelated neighbours.
        let generate_mips = mips.len() == 1 && width > 1 && (height > 1 || label == "saturn ring")
            && !is_block_compressed(format)
            && !label.contains("surface-normal")
            && !label.contains("no-mip")
            && !label.contains("bright star catalogue")
            && format != SKY_LUT_FORMAT
            && Self::format_features(resources, format)?.contains(vk::FormatFeatureFlags::BLIT_SRC | vk::FormatFeatureFlags::BLIT_DST);
        let mip_levels = if generate_mips { u32::BITS - width.max(height).leading_zeros() } else { mips.len() as u32 };
        let texture = Self::create_empty(device, resources, format, address_mode_v, width, height, mip_levels, generate_mips, label)?;
        let upload = unsafe { StagingBuffer::create(device, resources.memory_properties, bytes) }.and_then(|staging| unsafe {
            let upload = upload_staging_mip_image(device, resources.queue, resources.command_pool, staging.buffer, texture.image, mips, mip_levels);
            staging.destroy(device);
            upload
        });
        if let Err(error) = upload {
            unsafe { texture.destroy(device) };
            return Err(error);
        }
        Ok(texture)
    }

    fn format_features(resources: &StarTextureResources, format: vk::Format) -> RendererResult<vk::FormatFeatureFlags> {
        Ok(match format {
            STAR_PANORAMA_FORMAT => resources.srgb_format_features,
            STAR_PANORAMA_BC1_FORMAT => resources.bc1_format_features,
            PREVIEW_BC3_SRGB_FORMAT | PREVIEW_BC3_LINEAR_FORMAT => resources.bc3_format_features,
            PREVIEW_BC4_FORMAT | PREVIEW_BC5_FORMAT => resources.bc4_format_features,
            LINEAR_PREVIEW_FORMAT => resources.linear_format_features,
            SKY_LUT_FORMAT => vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
                | vk::FormatFeatureFlags::TRANSFER_DST,
            _ => return Err("unsupported pinned texture format".into()),
        })
    }

    /// The texture with nothing in it yet (its layout is undefined).
    #[allow(clippy::too_many_arguments)]
    fn create_empty(
        device: &Device,
        resources: &StarTextureResources,
        format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        width: u32,
        height: u32,
        mip_levels: u32,
        generate_mips: bool,
        label: &str,
    ) -> RendererResult<Self> {
        validate_pinned_bgra_image_support(label, width, height, resources.max_image_dimension, Self::format_features(resources, format)?)?;
        let allocation = unsafe {
            ImageAllocation::create_mipped(device, resources.memory_properties, format, width, height, mip_levels, generate_mips)?
        };
        let subresource_range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(0)
            .level_count(mip_levels)
            .base_array_layer(0)
            .layer_count(1);
        let view_info = vk::ImageViewCreateInfo::default()
            .image(allocation.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(subresource_range);
        let view = match unsafe { device.create_image_view(&view_info, None) } {
            Ok(view) => view,
            Err(error) => {
                unsafe { allocation.destroy(device) };
                return Err(error.into());
            }
        };
        // With a single resident level and max_lod=0 the sampled level is
        // always 0, so inter-level blend mode is a no-op: NEAREST skips the
        // trilinear setup. A 1x1 has one texel, so NEAREST mag/min is exact.
        let single_mip = mip_levels == 1;
        let single_texel = single_mip && width == 1 && height == 1;
        // Equirect maps wrap in U. A 1-texel-high strip (Saturn ring, atmosphere
        // LUT) is radial/tabular, not periodic: inherit V so LINEAR cannot blend
        // the inner edge with the outer edge.
        let address_mode_u = if height == 1 || format == SKY_LUT_FORMAT {
            address_mode_v
        } else {
            vk::SamplerAddressMode::REPEAT
        };
        let sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(if single_texel { vk::Filter::NEAREST } else { vk::Filter::LINEAR })
            .min_filter(if single_texel { vk::Filter::NEAREST } else { vk::Filter::LINEAR })
            .mipmap_mode(if single_mip { vk::SamplerMipmapMode::NEAREST } else { vk::SamplerMipmapMode::LINEAR })
            .address_mode_u(address_mode_u)
            .address_mode_v(address_mode_v)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            // Grazing views (the limb, the poles of equirect maps) need
            // anisotropic footprints; isotropic mips smeared them radially.
            .anisotropy_enable(!single_mip && resources.max_anisotropy >= 1.0)
            .max_anisotropy(resources.max_anisotropy.max(1.0))
            .min_lod(0.0)
            .max_lod(mip_levels.saturating_sub(1) as f32);
        let sampler = match unsafe { device.create_sampler(&sampler_info, None) } {
            Ok(sampler) => sampler,
            Err(error) => {
                unsafe {
                    device.destroy_image_view(view, None);
                    allocation.destroy(device);
                }
                return Err(error.into());
            }
        };
        Ok(Self {
            image: allocation.image,
            memory: allocation.memory,
            view,
            sampler,
        })
    }

    unsafe fn destroy(&self, device: &Device) {
        device.destroy_sampler(self.sampler, None);
        device.destroy_image_view(self.view, None);
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }
}

fn allocate_texture_descriptor_set(
    device: &Device,
    resources: &StarTextureResources,
) -> RendererResult<vk::DescriptorSet> {
    let descriptor_set_layouts = [resources.descriptor_set_layout];
    let descriptor_allocate_info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(resources.descriptor_pool)
        .set_layouts(&descriptor_set_layouts);
    match unsafe { device.allocate_descriptor_sets(&descriptor_allocate_info) } {
        Ok(mut sets) if sets.len() == 1 => Ok(sets.remove(0)),
        Ok(_) => Err("Vulkan allocated an unexpected texture descriptor-set count".into()),
        Err(error) => Err(error.into()),
    }
}

impl PinnedPlanetTextures {
    fn create(device: &Device, resources: &StarTextureResources, rings: Option<&RingPreview>) -> RendererResult<Self> {
        let fallback = PinnedBgraTexture::create(device, resources, STAR_PANORAMA_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE, 1, 1, &[0, 0, 0, 255], "planet fallback")?;
        let mut made = Self {
            resident: Vec::new(),
            bound: [None; 1 + MAX_GLOBES],
            globe_sets: [vk::DescriptorSet::null(); MAX_GLOBES],
            coming: Vec::new(),
            courier: arrival::Courier::default(),
            ring: None,
            fallback,
            resources: *resources,
        };
        let filled = (|| -> RendererResult<()> {
            if let Some(rings) = rings {
                made.ring = Some(made.upload(device, rings.texture(), rings.texture().map_payload()?.bytes(), STAR_PANORAMA_FORMAT, "saturn ring")?);
            }
            for slot in 0..MAX_GLOBES {
                made.globe_sets[slot] = allocate_texture_descriptor_set(device, resources)?;
                made.write_set(device, made.globe_sets[slot], None);
            }
            Ok(())
        })();
        if let Err(error) = filled {
            unsafe { made.destroy(device) };
            return Err(error);
        }
        Ok(made)
    }

    fn upload(&self, device: &Device, source: &PreviewTexture, bytes: &[u8], bgra_format: vk::Format, label: &str) -> RendererResult<PinnedBgraTexture> {
        PinnedBgraTexture::create_from_preview(device, &self.resources, bgra_format, vk::SamplerAddressMode::CLAMP_TO_EDGE, source, bytes, label)
    }

    /// Whether `body`'s map and its relief are in VRAM.
    fn has_maps(&self, body: crate::body::Body) -> (bool, bool) {
        self.resident.iter().find(|(resident, _)| *resident == body)
            .map_or((false, false), |(_, maps)| (maps.albedo.is_some(), maps.relief.is_some()))
    }

    /// Bindings 11..=15 of a set: 11 the albedo of the globe it is for, 13
    /// its relief, 15 Saturn's rings; 12 and 14 are unused.
    fn write_set(&self, device: &Device, set: vk::DescriptorSet, body: Option<crate::body::Body>) {
        let maps = body.and_then(|body| self.resident.iter().find(|(resident, _)| *resident == body)).map(|(_, maps)| maps);
        let albedo = maps.and_then(|maps| maps.albedo.as_ref()).unwrap_or(&self.fallback);
        let relief = maps.and_then(|maps| maps.relief.as_ref()).unwrap_or(&self.fallback);
        let ring = self.ring.as_ref().unwrap_or(&self.fallback);
        let infos = [albedo, &self.fallback, relief, &self.fallback, ring].map(|texture| {
            vk::DescriptorImageInfo::default()
                .sampler(texture.sampler)
                .image_view(texture.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        });
        let writes: Vec<_> = infos.iter().enumerate().map(|(binding, info)| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(11 + binding as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))
        }).collect();
        unsafe { device.update_descriptor_sets(&writes, &[]) };
    }

    fn sources(body: crate::body::Body, previews: &PlanetPreviews) -> [Option<arrival::Source<'_>>; 3] {
        [
            previews.get(body).map(|preview| (preview.texture(), STAR_PANORAMA_FORMAT, "planet albedo")),
            previews.relief(body).map(|relief| (relief, LINEAR_PREVIEW_FORMAT, "planet relief")),
            None,
        ]
    }

    /// Brings the maps of `wanted` (the drawn body first, then the other
    /// globes) into VRAM and lets go of the rest. The drawn body's are waited
    /// for; the others' come when their files have been read, a piece a
    /// frame. True: some still are on their way.
    fn sync(
        &mut self,
        device: &Device,
        star_set: vk::DescriptorSet,
        wanted: [Option<crate::body::Body>; 1 + MAX_GLOBES],
        previews: &PlanetPreviews,
    ) -> RendererResult<bool> {
        use crate::body::Body;
        let wanted = wanted.map(|body| body.filter(|body| *body != Body::Earth));
        while let Some(index) = self.coming.iter().position(|(body, _)| !wanted.contains(&Some(*body))) {
            self.coming.swap_remove(index).1.give_up(device, &self.resources);
        }
        for (slot, body) in wanted.iter().enumerate() {
            let Some(body) = *body else { continue };
            if self.resident.iter().any(|(resident, _)| *resident == body) {
                continue;
            }
            let index = self.coming.iter().position(|(coming, _)| *coming == body).unwrap_or_else(|| {
                self.coming.push((body, arrival::Fetch::default()));
                self.coming.len() - 1
            });
            let fetched = self.coming[index].1.step(device, &self.resources, &mut self.courier, Self::sources(body, previews), slot == 0)?;
            if let Some([albedo, relief, _]) = fetched {
                self.coming.swap_remove(index);
                self.resident.push((body, GlobeMaps { albedo, relief }));
            }
        }
        let bound = wanted.map(|body| body.filter(|body| self.resident.iter().any(|(resident, _)| resident == body)));
        if bound != self.bound {
            // The sets are shared by every output's frames.
            unsafe { device.queue_wait_idle(self.resources.queue)? };
            for (slot, body) in bound.iter().enumerate() {
                if *body != self.bound[slot] {
                    self.write_set(device, if slot == 0 { star_set } else { self.globe_sets[slot - 1] }, *body);
                }
            }
            self.bound = bound;
            self.resident.retain(|(body, maps)| {
                let shown = bound.contains(&Some(*body));
                if !shown {
                    unsafe { maps.destroy(device) };
                }
                shown
            });
        }
        Ok(!self.coming.is_empty())
    }

    unsafe fn destroy(&mut self, device: &Device) {
        for (_, fetch) in self.coming.drain(..) {
            fetch.give_up(device, &self.resources);
        }
        self.courier.destroy(device, &self.resources);
        for (_, maps) in &self.resident {
            maps.destroy(device);
        }
        if let Some(ring) = &self.ring {
            ring.destroy(device);
        }
        self.fallback.destroy(device);
    }
}

impl GlobeMaps {
    unsafe fn destroy(&self, device: &Device) {
        for texture in [&self.albedo, &self.relief].into_iter().flatten() {
            texture.destroy(device);
        }
    }
}

impl PinnedStarTexture {
    fn upload_moon_albedo(
        device: &Device,
        resources: &StarTextureResources,
        moon_preview: Option<&MoonPreview>,
        residency: MoonResidency,
    ) -> RendererResult<PinnedBgraTexture> {
        let Some(preview) = moon_preview.filter(|_| residency != MoonResidency::None) else {
            return PinnedBgraTexture::create(
                device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1, 1, &[0, 0, 0, 255], "moon albedo fallback",
            );
        };
        let moon_source = preview.texture();
        if residency == MoonResidency::Thumbnail
            && moon_source.block_format() == Some(BlockFormat::Bc1)
            && !moon_source.mips().is_empty()
        {
            if let Some(start) = moon_source.mips().iter().position(|m| m.width <= 256) {
                let mips = &moon_source.mips()[start..];
                let base_offset = mips[0].byte_offset;
                let tail_len = (moon_source.payload_bytes() - base_offset) as usize;
                let slice = moon_source.read_slice(base_offset, tail_len)?;
                let shifted: Vec<StarPanoramaMip> = mips.iter().map(|m| StarPanoramaMip {
                    byte_offset: m.byte_offset - base_offset,
                    width: m.width,
                    height: m.height,
                }).collect();
                return PinnedBgraTexture::create_mipped(
                    device, resources, STAR_PANORAMA_BC1_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE,
                    shifted[0].width, shifted[0].height, &shifted, &slice, "moon albedo thumbnail",
                );
            }
        }
        let mapped = moon_source.map_payload()?;
        PinnedBgraTexture::create_from_preview(
            device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE,
            moon_source, mapped.bytes(), "moon albedo",
        )
    }

    /// Keep the Moon albedo & LOLA relief at the minimal resolution needed:
    /// `None` off-Earth, `Thumbnail` (256x128 BC1 = 0.02 MiB, flat relief) on
    /// Earth orbit views where the Moon is ~0.5 deg (~20 px), and `Full` (8K +
    /// LOLA relief = 69.3 MiB) whenever the Moon exceeds ~1.15 deg apparent radius.
    ///
    /// In flight the full maps come a piece a frame, the thumbnail standing in
    /// for them; else they are waited for. True: they are on their way.
    fn sync_moon(
        &mut self,
        device: &Device,
        want: MoonResidency,
        in_flight: bool,
        moon_preview: Option<&MoonPreview>,
    ) -> RendererResult<bool> {
        if want != MoonResidency::Full {
            if let Some(coming) = self.moon_coming.take() {
                coming.give_up(device, &self.planets.resources);
            }
        }
        if want == self.moon_residency {
            return Ok(false);
        }
        let mut fetched = Default::default();
        if let Some(preview) = moon_preview.filter(|_| want == MoonResidency::Full) {
            let sources = [
                Some((preview.texture(), STAR_PANORAMA_FORMAT, "moon albedo")),
                preview.relief().map(|relief| (relief, LINEAR_PREVIEW_FORMAT, "moon relief")),
                preview.height().map(|height| (height, LINEAR_PREVIEW_FORMAT, "moon heights")),
            ];
            let coming = self.moon_coming.get_or_insert_default();
            match coming.step(device, &self.planets.resources, &mut self.planets.courier, sources, !in_flight)? {
                Some(textures) => fetched = textures,
                None => return Ok(true),
            }
            self.moon_coming = None;
        }
        let started = std::time::Instant::now();
        let [albedo, relief, height] = fetched;
        let replacement = match albedo {
            Some(albedo) => albedo,
            None => Self::upload_moon_albedo(device, &self.planets.resources, moon_preview, want)?,
        };
        let relief = match moon_relief_or_flat(device, &self.planets.resources, [relief, height]) {
            Ok(relief) => relief,
            Err(error) => {
                unsafe { replacement.destroy(device) };
                return Err(error);
            }
        };
        unsafe { device.queue_wait_idle(self.planets.resources.queue)? };
        let old = std::mem::replace(&mut self.moon, replacement);
        let old_relief = std::mem::replace(&mut self.moon_relief, relief);
        unsafe {
            old.destroy(device);
            for texture in &old_relief {
                texture.destroy(device);
            }
        }
        self.moon_residency = want;
        let infos = [&self.moon, &self.moon_relief[0], &self.moon_relief[1]].map(|texture| [vk::DescriptorImageInfo::default()
            .sampler(texture.sampler)
            .image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]);
        let writes: Vec<vk::WriteDescriptorSet> = [10, 21, 22].iter().zip(&infos).map(|(binding, info)| vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set)
            .dst_binding(*binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(info)).collect();
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        eprintln!("earth-native: moon residency -> {want:?} in {:?}", started.elapsed());
        Ok(false)
    }

    fn create(
        device: &Device,
        resources: &StarTextureResources,
        panorama: Option<&StarPanorama>,
        moon_preview: Option<&MoonPreview>,
        initial_body: crate::body::Body,
        saturn_ring_preview: Option<&RingPreview>,
    ) -> RendererResult<Self> {
        let panorama_texture = match panorama {
            Some(panorama) => {
                let (width, height) = panorama.extent();
                let mapped = panorama.map_payload()?;
                match panorama.format() {
                    StarPanoramaFormat::Bgra8Srgb => PinnedBgraTexture::create(
                        device,
                        resources,
                        STAR_PANORAMA_FORMAT,
                        vk::SamplerAddressMode::CLAMP_TO_EDGE,
                        width,
                        height,
                        mapped.bytes(),
                        "star panorama",
                    )?,
                    StarPanoramaFormat::Bc1Srgb => PinnedBgraTexture::create_mipped(
                        device,
                        resources,
                        STAR_PANORAMA_BC1_FORMAT,
                        vk::SamplerAddressMode::CLAMP_TO_EDGE,
                        width,
                        height,
                        panorama.mips(),
                        mapped.bytes(),
                        "BC1 star panorama",
                    )?,
                }
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[0, 0, 0, 255],
                "star panorama fallback",
            )?,
        };
        // Start Moon as a 256x128 BC1 thumbnail (0.02 MiB, flat relief) on Earth
        // views — saves 69.3 MiB VRAM; sync_moon upgrades to full 8K if Moon >= 1.15 deg.
        let initial_moon_residency = if initial_body == crate::body::Body::Earth {
            MoonResidency::Thumbnail
        } else if Renderer::body_residency_enabled() {
            MoonResidency::None
        } else {
            MoonResidency::Thumbnail
        };
        let moon = Self::upload_moon_albedo(device, resources, moon_preview, initial_moon_residency)?;
        let moon_relief = match moon_relief_or_flat(device, resources, [None, None]) {
            Ok(relief) => relief,
            Err(error) => {
                unsafe {
                    panorama_texture.destroy(device);
                    moon.destroy(device);
                }
                return Err(error);
            }
        };
        let mut planets = match PinnedPlanetTextures::create(device, resources, saturn_ring_preview) {
            Ok(planets) => planets,
            Err(error) => {
                unsafe {
                    panorama_texture.destroy(device);
                    moon.destroy(device);
                    for texture in &moon_relief {
                        texture.destroy(device);
                    }
                }
                return Err(error);
            }
        };
        let (catalog_bytes, catalog_width, catalog_height, star_count) = crate::star_catalog::bake();
        let catalog = match PinnedBgraTexture::create(
            device,
            resources,
            LINEAR_PREVIEW_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            catalog_width,
            catalog_height,
            &catalog_bytes,
            "bright star catalogue",
        ) {
            Ok(texture) => texture,
            Err(error) => {
                unsafe {
                    panorama_texture.destroy(device);
                    moon.destroy(device);
                    for texture in &moon_relief {
                        texture.destroy(device);
                    }
                    planets.destroy(device);
                }
                return Err(error);
            }
        };
        let descriptor_set = match allocate_texture_descriptor_set(device, resources) {
            Ok(descriptor_set) => descriptor_set,
            Err(error) => {
                unsafe {
                    panorama_texture.destroy(device);
                    moon.destroy(device);
                    for texture in &moon_relief {
                        texture.destroy(device);
                    }
                    planets.destroy(device);
                    catalog.destroy(device);
                }
                return Err(error);
            }
        };
        let image_info = [vk::DescriptorImageInfo::default()
            .sampler(panorama_texture.sampler)
            .image_view(panorama_texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let moon_info = [vk::DescriptorImageInfo::default()
            .sampler(moon.sampler)
            .image_view(moon.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let catalog_info = [vk::DescriptorImageInfo::default()
            .sampler(catalog.sampler)
            .image_view(catalog.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let relief_infos = [&moon_relief[0], &moon_relief[1]].map(|texture| [vk::DescriptorImageInfo::default()
            .sampler(texture.sampler)
            .image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]);

        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(16)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&catalog_info),

            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&image_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(10)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&moon_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(21)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&relief_infos[0]),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(22)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&relief_infos[1]),
        ];
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        planets.write_set(device, descriptor_set, None);
        Ok(Self {
            texture: panorama_texture,
            catalog,
            star_count,
            moon,
            moon_relief,
            planets,
            descriptor_set,
            moon_residency: initial_moon_residency,
            moon_coming: None,
        })
    }

    unsafe fn destroy(&mut self, device: &Device) {
        if let Some(coming) = self.moon_coming.take() {
            coming.give_up(device, &self.planets.resources);
        }
        self.texture.destroy(device);
        self.moon.destroy(device);
        for texture in &self.moon_relief {
            texture.destroy(device);
        }
        self.planets.destroy(device);
        self.catalog.destroy(device);
    }
}

/// The Moon's LOLA relief normals (binding 21) and heights (binding 22), or
/// flat 1x1 stand-ins (a smooth sphere) when they are not installed or the
/// Moon is not shown.
fn moon_relief_or_flat(
    device: &Device,
    resources: &StarTextureResources,
    [relief, height]: [Option<PinnedBgraTexture>; 2],
) -> RendererResult<[PinnedBgraTexture; 2]> {
    let or_flat = |texture: Option<PinnedBgraTexture>, flat: [u8; 4], label: &str| match texture {
        Some(texture) => Ok(texture),
        None => PinnedBgraTexture::create(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE,
            1, 1, &flat, &format!("{label} fallback")),
    };
    let relief = or_flat(relief, [128, 128, 128, 255], "moon relief")?;
    match or_flat(height, [0, 0, 0, 255], "moon heights") {
        Ok(height) => Ok([relief, height]),
        Err(error) => {
            unsafe { relief.destroy(device) };
            Err(error)
        }
    }
}

impl PinnedDayColorTextures {
    fn bind_environment_fields(&self, device: &Device) {
        // Valid fallback descriptors are required even when weather is disabled.
        // Weather uploads own binding 11 and must never replace authored clouds.
        let weather = self.weather_fields.as_ref().unwrap_or(&self.cloud_a);
        let height = self.cloud_height.as_ref().unwrap_or(&self.height);
        // Binding 13 (the lamp mix) is static, written here with the rest;
        // binding 14 (snow) falls back to it, read only with the snow flag.
        let snow = self.snow.as_ref().unwrap_or(&self.lamp_mix);
        let infos = [weather, height, &self.lamp_mix, snow].map(|texture| vk::DescriptorImageInfo::default()
            .sampler(texture.sampler).image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL));
        let writes: Vec<_> = infos.iter().enumerate().map(|(index, info)|
            vk::WriteDescriptorSet::default().dst_set(self.descriptor_set)
                .dst_binding(11 + index as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))).collect();
        unsafe { device.update_descriptor_sets(&writes, &[]) };
    }

    fn load_cloud_height(&mut self, device: &Device) -> RendererResult<()> {
        let Some(path) = std::env::var_os("EARTH_NATIVE_CLOUD_HEIGHT") else { return Ok(()); };
        let source = crate::day_color::load_preview_texture("EARTH_NATIVE_CLOUD_HEIGHT",
            path, crate::day_color::PreviewColorSpace::Linear)?;
        let mapped = source.map_payload()?;
        self.cloud_height = Some(PinnedBgraTexture::create_from_preview(device, &self.resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, &source, mapped.bytes(), "authored cloud terrain height")?);
        Ok(())
    }

    /// The lamp mix, with the season's gone green in its unused blue when the
    /// max look asks for it.
    fn lamp_mix_texture(device: &Device, resources: &StarTextureResources, season_of: Option<i64>) -> RendererResult<PinnedBgraTexture> {
        let mut texels = include_bytes!("../assets/lamp-mix.bgra").to_vec();
        if let Some(gone) = season_of
            .and_then(|day| crate::ground_today::gone_green_on(day, LAMP_MIX_WIDTH as usize, LAMP_MIX_HEIGHT as usize)) {
            texels.chunks_exact_mut(4).zip(gone).for_each(|(texel, gone)| texel[0] = gone);
        }
        PinnedBgraTexture::create(device, resources, LINEAR_PREVIEW_FORMAT,
            vk::SamplerAddressMode::REPEAT, LAMP_MIX_WIDTH, LAMP_MIX_HEIGHT,
            &texels, "street-lamp sodium share")
    }

    fn atmosphere_lut(device: &Device, resources: &StarTextureResources) -> RendererResult<PinnedBgraTexture> {
        PinnedBgraTexture::create(device, resources, LINEAR_PREVIEW_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE, crate::atmosphere::LUT_WIDTH as u32, 1,
            include_bytes!(concat!(env!("OUT_DIR"), "/atmosphere-column.bgra")), "atmosphere column LUT")
    }
    /// Rewrite one core binding (0..=9) after a swap. Binding 10 (atmosphere
    /// LUT) is never evicted; bindings 11/12 go through
    /// `bind_environment_fields`.
    fn write_core_binding(&self, device: &Device, binding: u32, texture: &PinnedBgraTexture) {
        let info = [vk::DescriptorImageInfo::default()
            .sampler(texture.sampler)
            .image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set)
            .dst_binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&info)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
    }

    /// Binding 6: the observed cloud properties when bound, else the
    /// (unused) desert-mask fallback, so the descriptor is always complete.
    fn binding_six(&self) -> &PinnedBgraTexture {
        self.cloud_props.as_ref().unwrap_or(&self.desert_cloud_mask)
    }

    /// Binding 5: the observed cloud structure when bound, else the
    /// authored cloud map's (unused) second layer.
    fn binding_five(&self) -> &PinnedBgraTexture {
        self.cloud_detail.as_ref().unwrap_or(&self.cloud_ba)
    }

    /// Rewrite bindings 0..=9 from the current fields.
    fn write_core_bindings(&self, device: &Device) {
        let fields: [&PinnedBgraTexture; 10] = [
            &self.tiling_noise,
            &self.east,
            &self.west,
            &self.night,
            &self.cloud_a,
            self.binding_five(),
            self.binding_six(),
            &self.height,
            &self.normal_east,
            &self.normal_west,
        ];
        for (binding, texture) in fields.into_iter().enumerate() {
            self.write_core_binding(device, binding as u32, texture);
        }
    }

    /// Replace the big Earth previews with 1x1 fallbacks once the last GPU
    /// use completes. Only the procedural path runs off-Earth and it never
    /// binds this descriptor set, yet every binding stays valid throughout.
    /// The tiling-noise preview (64 KiB) and atmosphere LUT (2 KiB) stay.
    fn evict_earth_stack(&mut self, device: &Device) -> RendererResult<()> {
        if !self.earth_resident {
            return Ok(());
        }
        let started = std::time::Instant::now();
        // Upload every fallback before touching the resident stack, mirroring
        // `create_fallback`, so a failure leaves the current stack intact.
        let specs = [
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "evicted day east"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "evicted day west"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted night"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted clouds A"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted clouds BA"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted desert mask"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted height"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [255, 128, 128, 255], "evicted normal east"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [255, 128, 128, 255], "evicted normal west"),
        ];
        let mut fallbacks = Vec::with_capacity(specs.len());
        for (format, address, bytes, label) in specs {
            match PinnedBgraTexture::create(device, &self.resources, format, address, 1, 1, &bytes, label) {
                Ok(texture) => fallbacks.push(texture),
                Err(error) => {
                    unsafe { for texture in fallbacks { texture.destroy(device); } }
                    return Err(error);
                }
            }
        }
        unsafe { device.queue_wait_idle(self.resources.queue)? };
        let mut fallbacks = fallbacks.into_iter();
        let olds = [
            std::mem::replace(&mut self.east, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.west, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.night, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.cloud_a, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.cloud_ba, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.desert_cloud_mask, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.height, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.normal_east, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.normal_west, fallbacks.next().unwrap()),
        ];
        if let Some(previous) = self.weather_fields.take() {
            unsafe { previous.destroy(device) };
        }
        if let Some(previous) = self.cloud_height.take() {
            unsafe { previous.destroy(device) };
        }
        if let Some(previous) = self.cloud_props.take() {
            unsafe { previous.destroy(device) };
        }
        if let Some(previous) = self.cloud_detail.take() {
            unsafe { previous.destroy(device) };
        }
        if let Some(previous) = self.snow.take() {
            unsafe { previous.destroy(device) };
        }
        unsafe { for old in olds { old.destroy(device) } }
        self.earth_resident = false;
        self.write_core_bindings(device);
        self.bind_environment_fields(device);
        eprintln!("earth-native: earth preview stack evicted in {:?}", started.elapsed());
        Ok(())
    }

    fn upload_day_east(
        device: &Device,
        resources: &StarTextureResources,
        hemispheres: &DayColorHemispheres,
    ) -> RendererResult<PinnedBgraTexture> {
        let mapped = hemispheres.east().map_canonical_payload(true)?;
        PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.east(), &mapped, "day-colour east hemisphere")
    }

    fn upload_day_west(
        device: &Device,
        resources: &StarTextureResources,
        hemispheres: &DayColorHemispheres,
    ) -> RendererResult<PinnedBgraTexture> {
        let mapped = hemispheres.west().map_canonical_payload(false)?;
        PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.west(), &mapped, "day-colour west hemisphere")
    }

    fn upload_or_fallback_night(
        device: &Device,
        resources: &StarTextureResources,
        night: Option<&NightEmissionPreview>,
    ) -> RendererResult<PinnedBgraTexture> {
        match night {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "night-emission preview")
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "night-emission fallback",
            ),
        }
    }

    fn upload_or_fallback_cloud(
        device: &Device,
        resources: &StarTextureResources,
        cloud: Option<&PreviewTexture>,
        label: &str,
        fallback_label: &str,
    ) -> RendererResult<PinnedBgraTexture> {
        match cloud {
            Some(texture) => {
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), label)
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                fallback_label,
            ),
        }
    }

    fn upload_or_fallback_normal(
        device: &Device,
        resources: &StarTextureResources,
        normal: Option<&PreviewTexture>,
        label: &str,
        fallback_label: &str,
    ) -> RendererResult<PinnedBgraTexture> {
        match normal {
            Some(texture) => {
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, texture, mapped.bytes(), label)
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[255, 128, 128, 255],
                fallback_label,
            ),
        }
    }

    /// Re-upload the full Earth stack before Earth presents again. Each field
    /// swaps in place and rewrites its own binding immediately, so an upload
    /// failure leaves a valid mixed stack, keeps `earth_resident` false, and
    /// the next frame retries. Labels, formats, and fallback bytes match
    /// `create` exactly.
    #[allow(clippy::too_many_arguments)]
    fn restore_earth_stack(
        &mut self,
        device: &Device,
        hemispheres: &DayColorHemispheres,
        surface_normals: Option<&SurfaceNormalHemispheres>,
        night_emission: Option<&NightEmissionPreview>,
        cloud_previews: Option<&CloudPreviews>,
        desert_cloud_mask: Option<&DesertCloudMaskPreview>,
        height_preview: Option<&HeightPreview>,
    ) -> RendererResult<()> {
        if self.earth_resident {
            return Ok(());
        }
        let started = std::time::Instant::now();
        unsafe { device.queue_wait_idle(self.resources.queue)? };
        let replacement = Self::upload_day_east(device, &self.resources, hemispheres)?;
        let old = std::mem::replace(&mut self.east, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 1, &self.east);
        let replacement = Self::upload_day_west(device, &self.resources, hemispheres)?;
        let old = std::mem::replace(&mut self.west, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 2, &self.west);
        let replacement = Self::upload_or_fallback_night(device, &self.resources, night_emission)?;
        let old = std::mem::replace(&mut self.night, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 3, &self.night);
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            cloud_previews.map(|previews| previews.a()),
            "cloud A preview",
            "cloud A fallback",
        )?;
        let old = std::mem::replace(&mut self.cloud_a, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 4, &self.cloud_a);
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            cloud_previews.map(|previews| previews.ba()),
            "cloud BA preview",
            "cloud BA fallback",
        )?;
        let old = std::mem::replace(&mut self.cloud_ba, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 5, self.binding_five());
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            desert_cloud_mask.map(|preview| preview.texture()),
            "desert-cloud permission preview",
            "desert-cloud permission fallback",
        )?;
        let old = std::mem::replace(&mut self.desert_cloud_mask, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 6, self.binding_six());
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            height_preview.map(|preview| preview.texture()),
            "terrain-height preview",
            "terrain-height fallback",
        )?;
        let old = std::mem::replace(&mut self.height, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 7, &self.height);
        let replacement = Self::upload_or_fallback_normal(
            device,
            &self.resources,
            surface_normals.map(|normals| normals.east()),
            "surface-normal east hemisphere",
            "surface-normal east fallback",
        )?;
        let old = std::mem::replace(&mut self.normal_east, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 8, &self.normal_east);
        let replacement = Self::upload_or_fallback_normal(
            device,
            &self.resources,
            surface_normals.map(|normals| normals.west()),
            "surface-normal west hemisphere",
            "surface-normal west fallback",
        )?;
        let old = std::mem::replace(&mut self.normal_west, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 9, &self.normal_west);
        if let Err(error) = self.load_cloud_height(device) {
            self.bind_environment_fields(device);
            return Err(error);
        }
        self.earth_resident = true;
        self.bind_environment_fields(device);
        eprintln!("earth-native: earth preview stack restored in {:?}", started.elapsed());
        Ok(())
    }

    fn create_fallback(
        device: &Device,
        resources: &StarTextureResources,
    ) -> RendererResult<Self> {
        let specs = [
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [255, 255, 255, 255], "fallback tiling noise"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "fallback day east"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "fallback day west"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback night"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback clouds A"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback clouds BA"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback desert mask"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback height"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [128, 128, 255, 255], "fallback normal east"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [128, 128, 255, 255], "fallback normal west"),
        ];
        let mut textures = Vec::with_capacity(specs.len());
        for (format, address, bytes, label) in specs {
            match PinnedBgraTexture::create(device, resources, format, address, 1, 1, &bytes, label) {
                Ok(texture) => textures.push(texture),
                Err(error) => {
                    unsafe { for texture in textures { texture.destroy(device); } }
                    return Err(error);
                }
            }
        }
        match Self::atmosphere_lut(device, resources) {
            Ok(texture) => textures.push(texture),
            Err(error) => {
                unsafe { for texture in textures { texture.destroy(device); } }
                return Err(error);
            }
        }
        let lamp_mix = match Self::lamp_mix_texture(device, resources, None) {
            Ok(texture) => texture,
            Err(error) => {
                unsafe { for texture in textures { texture.destroy(device); } }
                return Err(error);
            }
        };
        let descriptor_set = match allocate_texture_descriptor_set(device, resources) {
            Ok(set) => set,
            Err(error) => {
                unsafe { for texture in textures { texture.destroy(device); } }
                return Err(error);
            }
        };
        let infos: Vec<_> = textures.iter().map(|texture| vk::DescriptorImageInfo::default()
            .sampler(texture.sampler)
            .image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)).collect();
        let writes: Vec<_> = infos.iter().enumerate().map(|(binding, info)| {
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))
        }).collect();
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        let mut textures = textures.into_iter();
        let result = Self {
            tiling_noise: textures.next().unwrap(),
            resources: *resources,
            east: textures.next().unwrap(),
            west: textures.next().unwrap(),
            night: textures.next().unwrap(),
            cloud_a: textures.next().unwrap(),
            cloud_ba: textures.next().unwrap(),
            desert_cloud_mask: textures.next().unwrap(),
            height: textures.next().unwrap(),
            normal_east: textures.next().unwrap(),
            normal_west: textures.next().unwrap(),
            atmosphere: textures.next().unwrap(),
            weather_fields: None,
            cloud_height: None,
            cloud_props: None,
            cloud_detail: None,
            snow: None,
            lamp_mix,
            descriptor_set,
            earth_resident: true,
        };
        result.bind_environment_fields(device);
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        device: &Device,
        resources: &StarTextureResources,
        hemispheres: &DayColorHemispheres,
        surface_normals: Option<&SurfaceNormalHemispheres>,
        night_emission: Option<&NightEmissionPreview>,
        cloud_previews: Option<&CloudPreviews>,
        tiling_noise: Option<&TilingNoisePreview>,
        desert_cloud_mask: Option<&DesertCloudMaskPreview>,
        height_preview: Option<&HeightPreview>,
    ) -> RendererResult<Self> {
        let east = {
            let mapped = hemispheres.east().map_canonical_payload(true)?;
            PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.east(), &mapped, "day-colour east hemisphere")?
        };
        let west = {
            let mapped = hemispheres.west().map_canonical_payload(false)?;
            match PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.west(), &mapped, "day-colour west hemisphere") {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe { east.destroy(device) };
                    return Err(error);
                }
            }
        };
        let night = match night_emission {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "night-emission preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "night-emission fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let cloud_a = match cloud_previews {
            Some(previews) => {
                let texture = previews.a();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "cloud A preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "cloud A fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let cloud_ba = match cloud_previews {
            Some(previews) => {
                let texture = previews.ba();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "cloud BA preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "cloud BA fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let tiling_noise = match tiling_noise {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "cloud tiling-noise preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[255, 255, 255, 255],
                "cloud tiling-noise fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let desert_cloud_mask = match desert_cloud_mask {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "desert-cloud permission preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            // A zero desert-distribution source means no authored terrain
            // suppression, preserving the legacy diagnostic when omitted.
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "desert-cloud permission fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let height = match height_preview {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "terrain-height preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "terrain-height fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                        desert_cloud_mask.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let normal_east = match surface_normals {
            Some(normals) => {
                let texture = normals.east();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, texture, mapped.bytes(), "surface-normal east hemisphere") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[255, 128, 128, 255],
                "surface-normal east fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                        desert_cloud_mask.destroy(device);
                        height.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let normal_west = match surface_normals {
            Some(normals) => {
                let texture = normals.west();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                            normal_east.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, texture, mapped.bytes(), "surface-normal west hemisphere") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                            normal_east.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[255, 128, 128, 255],
                "surface-normal west fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                        desert_cloud_mask.destroy(device);
                        height.destroy(device);
                        normal_east.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let descriptor_set = match allocate_texture_descriptor_set(device, resources) {
            Ok(descriptor_set) => descriptor_set,
            Err(error) => {
                unsafe {
                    east.destroy(device);
                    west.destroy(device);
                    night.destroy(device);
                    cloud_a.destroy(device);
                    cloud_ba.destroy(device);
                    tiling_noise.destroy(device);
                    desert_cloud_mask.destroy(device);
                    height.destroy(device);
                    normal_east.destroy(device);
                    normal_west.destroy(device);
                }
                return Err(error);
            }
        };
        let east_info = [vk::DescriptorImageInfo::default()
            .sampler(east.sampler)
            .image_view(east.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let west_info = [vk::DescriptorImageInfo::default()
            .sampler(west.sampler)
            .image_view(west.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let night_info = [vk::DescriptorImageInfo::default()
            .sampler(night.sampler)
            .image_view(night.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let cloud_a_info = [vk::DescriptorImageInfo::default()
            .sampler(cloud_a.sampler)
            .image_view(cloud_a.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let cloud_ba_info = [vk::DescriptorImageInfo::default()
            .sampler(cloud_ba.sampler)
            .image_view(cloud_ba.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let tiling_noise_info = [vk::DescriptorImageInfo::default()
            .sampler(tiling_noise.sampler)
            .image_view(tiling_noise.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let desert_cloud_mask_info = [vk::DescriptorImageInfo::default()
            .sampler(desert_cloud_mask.sampler)
            .image_view(desert_cloud_mask.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let height_info = [vk::DescriptorImageInfo::default()
            .sampler(height.sampler)
            .image_view(height.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let normal_east_info = [vk::DescriptorImageInfo::default()
            .sampler(normal_east.sampler)
            .image_view(normal_east.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let normal_west_info = [vk::DescriptorImageInfo::default()
            .sampler(normal_west.sampler)
            .image_view(normal_west.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&tiling_noise_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&east_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&west_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&night_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&cloud_a_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&cloud_ba_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&desert_cloud_mask_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&height_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&normal_east_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(9)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&normal_west_info),
        ];
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        let mut result = Self {
            east,
            resources: *resources,
            west,
            normal_east,
            normal_west,
            night,
            cloud_a,
            cloud_ba,
            tiling_noise,
            desert_cloud_mask,
            height,
            atmosphere: Self::atmosphere_lut(device, resources)?,
            weather_fields: None,
            cloud_height: None,
            cloud_props: None,
            cloud_detail: None,
            snow: None,
            lamp_mix: Self::lamp_mix_texture(device, resources, None)?,
            descriptor_set,
            earth_resident: true,
        };
        if let Err(error) = result.load_cloud_height(device) {
            unsafe { result.destroy(device); }
            return Err(error);
        }
        result.bind_environment_fields(device);
        let info = [vk::DescriptorImageInfo::default()
            .sampler(result.atmosphere.sampler).image_view(result.atmosphere.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(10)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
        Ok(result)
    }

    unsafe fn destroy(&self, device: &Device) {
        self.east.destroy(device);
        self.west.destroy(device);
        self.normal_east.destroy(device);
        self.normal_west.destroy(device);
        self.night.destroy(device);
        self.cloud_a.destroy(device);
        self.cloud_ba.destroy(device);
        self.tiling_noise.destroy(device);
        self.desert_cloud_mask.destroy(device);
        self.height.destroy(device);
        self.atmosphere.destroy(device);
        self.lamp_mix.destroy(device);
        if let Some(texture) = &self.weather_fields { texture.destroy(device); }
        if let Some(texture) = &self.cloud_height { texture.destroy(device); }
        if let Some(texture) = &self.cloud_props { texture.destroy(device); }
        if let Some(texture) = &self.cloud_detail { texture.destroy(device); }
        if let Some(texture) = &self.snow { texture.destroy(device); }
    }
}

fn validate_pinned_bgra_image_support(
    label: &str,
    width: u32,
    height: u32,
    max_image_dimension: u32,
    format_features: vk::FormatFeatureFlags,
) -> RendererResult<()> {
    if width > max_image_dimension || height > max_image_dimension {
        return Err(format!(
            "{label} {width}x{height} exceeds this GPU's max 2D image dimension {max_image_dimension}"
        )
        .into());
    }
    let required = vk::FormatFeatureFlags::TRANSFER_DST
        | vk::FormatFeatureFlags::SAMPLED_IMAGE
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    if !format_features.contains(required) {
        return Err(
            "GPU cannot linearly sample and upload B8G8R8A8_SRGB raw textures".into(),
        );
    }
    Ok(())
}

impl StagingBuffer {
    unsafe fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        bytes: &[u8],
    ) -> RendererResult<Self> {
        let size = u64::try_from(bytes.len()).map_err(|_| "star panorama exceeds Vulkan size")?;
        let create_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = device.create_buffer(&create_info, None)?;
        let requirements = device.get_buffer_memory_requirements(buffer);
        // Prefer coherent host memory so the per-texture flush path below is
        // skipped; fall back to any host-visible type. Same bytes either way.
        let memory_type_index = match find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .or_else(|_| {
            find_memory_type(
                memory_properties,
                requirements.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
            )
        }) {
            Ok(index) => index,
            Err(error) => {
                device.destroy_buffer(buffer, None);
                return Err(error);
            }
        };
        let host_coherent = memory_properties.memory_types[memory_type_index as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::HOST_COHERENT);
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index);
        let memory = match device.allocate_memory(&allocate_info, None) {
            Ok(memory) => memory,
            Err(error) => {
                device.destroy_buffer(buffer, None);
                return Err(error.into());
            }
        };
        if let Err(error) = device.bind_buffer_memory(buffer, memory, 0) {
            device.free_memory(memory, None);
            device.destroy_buffer(buffer, None);
            return Err(error.into());
        }
        let mapped = match device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) {
            Ok(mapped) => mapped,
            Err(error) => {
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
                return Err(error.into());
            }
        };
        ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
        if !host_coherent {
            let ranges = [vk::MappedMemoryRange::default()
                .memory(memory)
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            if let Err(error) = device.flush_mapped_memory_ranges(&ranges) {
                device.unmap_memory(memory);
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
                return Err(error.into());
            }
        }
        device.unmap_memory(memory);
        Ok(Self { buffer, memory })
    }

    unsafe fn destroy(self, device: &Device) {
        device.destroy_buffer(self.buffer, None);
        device.free_memory(self.memory, None);
    }
}

impl ImageAllocation {
    unsafe fn create_array(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        width: u32,
        height: u32,
        array_layers: u32,
        usage: vk::ImageUsageFlags,
    ) -> RendererResult<Self> {
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(array_layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = device.create_image(&image_info, None)?;
        let requirements = device.get_image_memory_requirements(image);
        let memory_type_index = match find_memory_type(memory_properties, requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL) {
            Ok(index) => index,
            Err(error) => { device.destroy_image(image, None); return Err(error); }
        };
        let memory = match device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(memory_type_index), None) {
            Ok(memory) => memory,
            Err(error) => { device.destroy_image(image, None); return Err(error.into()); }
        };
        if let Err(error) = device.bind_image_memory(image, memory, 0) {
            device.free_memory(memory, None); device.destroy_image(image, None); return Err(error.into());
        }
        Ok(Self { image, memory })
    }

    unsafe fn create_mipped(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        width: u32,
        height: u32,
        mip_levels: u32,
        needs_blit: bool,
    ) -> RendererResult<Self> {
        // TRANSFER_SRC opts the image out of lossless compression on several
        // drivers; request it only when the mip-bake blit loop will use it.
        let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED
            | if needs_blit { vk::ImageUsageFlags::TRANSFER_SRC } else { vk::ImageUsageFlags::empty() };
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(mip_levels)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = device.create_image(&image_info, None)?;
        let requirements = device.get_image_memory_requirements(image);
        let memory_type_index = match find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        ) {
            Ok(index) => index,
            Err(error) => {
                device.destroy_image(image, None);
                return Err(error);
            }
        };
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index);
        let memory = match device.allocate_memory(&allocate_info, None) {
            Ok(memory) => memory,
            Err(error) => {
                device.destroy_image(image, None);
                return Err(error.into());
            }
        };
        if let Err(error) = device.bind_image_memory(image, memory, 0) {
            device.free_memory(memory, None);
            device.destroy_image(image, None);
            return Err(error.into());
        }
        Ok(Self { image, memory })
    }

    unsafe fn destroy(self, device: &Device) {
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }
}

unsafe fn upload_staging_mip_image(
    device: &Device,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    staging_buffer: vk::Buffer,
    image: vk::Image,
    mips: &[StarPanoramaMip],
    mip_levels: u32,
) -> RendererResult<()> {
    let allocate_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    let command_buffer = device.allocate_command_buffers(&allocate_info)?[0];
    let upload = (|| -> RendererResult<()> {
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        device.begin_command_buffer(command_buffer, &begin_info)?;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(0)
            .level_count(mip_levels)
            .base_array_layer(0)
            .layer_count(1);
        let to_transfer = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .image(image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_transfer],
        );
        let copy = mips
            .iter()
            .enumerate()
            .map(|(mip_level, mip)| {
                vk::BufferImageCopy::default()
                    .buffer_offset(mip.byte_offset)
                    .buffer_row_length(0)
                    .buffer_image_height(0)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(mip_level as u32)
                            .base_array_layer(0)
                            .layer_count(1),
                    )
                    .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                    .image_extent(vk::Extent3D {
                        width: mip.width,
                        height: mip.height,
                        depth: 1,
                    })
            })
            .collect::<Vec<_>>();
        device.cmd_copy_buffer_to_image(
            command_buffer,
            staging_buffer,
            image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &copy,
        );
        for level in mips.len() as u32..mip_levels {
            let previous = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).base_mip_level(level - 1)
                .level_count(1).base_array_layer(0).layer_count(1);
            let to_source = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL).new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(image).subresource_range(previous);
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[to_source]);
            let layers = |mip| vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(mip).layer_count(1);
            let end = |mip: u32| vk::Offset3D { x: (mips[0].width >> mip).max(1) as i32,
                y: (mips[0].height >> mip).max(1) as i32, z: 1 };
            let blit = vk::ImageBlit::default().src_subresource(layers(level - 1))
                .src_offsets([vk::Offset3D::default(), end(level - 1)])
                .dst_subresource(layers(level)).dst_offsets([vk::Offset3D::default(), end(level)]);
            device.cmd_blit_image(command_buffer, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[blit], vk::Filter::LINEAR);
            // Return the source to the common layout before the final whole-image barrier.
            let restore = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_READ).dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL).new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(image).subresource_range(previous);
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[restore]);
        }
        let to_sampled = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_sampled],
        );
        device.end_command_buffer(command_buffer)?;
        let command_buffers = [command_buffer];
        let submit_info = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
        device.queue_submit(queue, &submit_info, vk::Fence::null())?;
        device.queue_wait_idle(queue)?;
        Ok(())
    })();
    if upload.is_err() {
        let _ = device.queue_wait_idle(queue);
    }
    device.free_command_buffers(command_pool, &[command_buffer]);
    upload
}

/// Memory for buffers the CPU reads back (the exposure meter, frame
/// captures). HOST_VISIBLE | HOST_COHERENT alone picked the first such type,
/// which with resizable BAR is device-local VRAM mapped over PCIe: every CPU
/// read was an uncached bus round trip, and the per-frame meter conversion
/// alone took ~20 % of the renderer's CPU. Prefer cached system memory.
pub(super) fn find_readback_memory_type(
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    compatible_types: u32,
) -> RendererResult<u32> {
    let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED;
    let pick = |required: vk::MemoryPropertyFlags, avoid_device_local: bool| (0..memory_properties.memory_type_count).find(|&index| {
        let properties = memory_properties.memory_types[index as usize].property_flags;
        compatible_types & (1 << index) != 0 && properties.contains(required)
            && !(avoid_device_local && properties.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
    });
    pick(wanted, true)
        .or_else(|| pick(wanted, false))
        .or_else(|| pick(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT, true))
        .map_or_else(|| find_memory_type(memory_properties, compatible_types,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT), Ok)
}

fn find_memory_type(
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    compatible_types: u32,
    required: vk::MemoryPropertyFlags,
) -> RendererResult<u32> {
    for index in 0..memory_properties.memory_type_count {
        let supported = compatible_types & (1_u32 << index) != 0;
        let properties = memory_properties.memory_types[index as usize].property_flags;
        if supported && properties.contains(required) {
            return Ok(index);
        }
    }
    Err("no Vulkan memory type supports the required texture allocation properties".into())
}

/// Validate the opt-in scene scale without accepting NaN, infinities or a
/// larger-than-output allocation. Missing/invalid values preserve native size.
fn parse_render_scale(value: Option<&str>) -> f32 {
    value.and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && (0.5..=1.0).contains(value))
        .unwrap_or(1.0)
}

fn scaled_render_extent(output: vk::Extent2D, scale: f32) -> vk::Extent2D {
    let scale = if scale.is_finite() && (0.5..=1.0).contains(&scale) { scale } else { 1.0 };
    let dimension = |pixels: u32| {
        (f64::from(pixels) * f64::from(scale)).round().max(1.0).min(f64::from(pixels.max(1))) as u32
    };
    vk::Extent2D { width: dimension(output.width), height: dimension(output.height) }
}

/// Express every scene-space pixel coordinate in the internal raster's units.
/// Scaling both sides of the projection ratios keeps rays unchanged, while
/// the existing atmospheric pixel-footprint calculations see the lower sample
/// density. Catalogue stars and the final camera pass keep output coordinates.
fn scale_scene_coordinates(frame: &mut ShaderFrame, output: vk::Extent2D, scene: vk::Extent2D) {
    if scene == output {
        return;
    }
    let sx = scene.width as f32 / output.width.max(1) as f32;
    let sy = scene.height as f32 / output.height.max(1) as f32;
    for rect in [&mut frame.viewport_rect, &mut frame.canvas_rect] {
        rect[0] *= sx;
        rect[1] *= sy;
        rect[2] *= sx;
        rect[3] *= sy;
    }
    // The first two lanes are FOV tangents; only z/w are pixel coordinates.
    frame.projection_tangents[2] *= sx;
    frame.projection_tangents[3] *= sy;
}

/// Conservatively cover the same projected body after changing raster size.
/// Integer floor/ceil keeps the limb inside odd-sized/scaled output bounds.
fn scaled_render_scissor(rect: vk::Rect2D, output: vk::Extent2D, scene: vk::Extent2D) -> vk::Rect2D {
    let axis = |offset: i32, length: u32, source: u32, destination: u32| {
        let source = u64::from(source.max(1));
        let destination = u64::from(destination);
        let start = i64::from(offset).clamp(0, source as i64) as u64;
        let end = (i64::from(offset) + i64::from(length)).clamp(0, source as i64) as u64;
        let first = start * destination / source;
        let last = (end * destination).div_ceil(source).min(destination);
        (first as i32, (last - first) as u32)
    };
    let (x, width) = axis(rect.offset.x, rect.extent.width, output.width, scene.width);
    let (y, height) = axis(rect.offset.y, rect.extent.height, output.height, scene.height);
    vk::Rect2D { offset: vk::Offset2D { x, y }, extent: vk::Extent2D { width, height } }
}

#[cfg(test)]
mod render_scale_tests {
    use super::*;

    #[test]
    fn scale_validates_finite_bounded_values() {
        for value in [None, Some("NaN"), Some("inf"), Some("-1"), Some("0.49"), Some("1.01"), Some("bad")] {
            assert_eq!(parse_render_scale(value), 1.0);
        }
        assert_eq!(parse_render_scale(Some("0.5")), 0.5);
        assert_eq!(parse_render_scale(Some("0.875")), 0.875);
    }

    #[test]
    fn scene_extent_preserves_native_and_never_exceeds_output() {
        let output = vk::Extent2D { width: 3840, height: 2160 };
        assert!(scaled_render_extent(output, 1.0) == output);
        assert!(scaled_render_extent(output, f32::NAN) == output);
        assert!(scaled_render_extent(output, 0.75) == vk::Extent2D { width: 2880, height: 1620 });
        assert!(scaled_render_extent(output, 0.875) == vk::Extent2D { width: 3360, height: 1890 });
        let tiny = vk::Extent2D { width: 1, height: 1 };
        assert!(scaled_render_extent(tiny, 0.5) == tiny);
        let largest = vk::Extent2D { width: u32::MAX, height: u32::MAX };
        assert!(scaled_render_extent(largest, 1.0) == largest);
    }

    #[test]
    fn scissor_rounds_outward_and_stays_inside_odd_sized_scene() {
        let output = vk::Extent2D { width: 11, height: 9 };
        let scene = scaled_render_extent(output, 0.75);
        let rect = vk::Rect2D { offset: vk::Offset2D { x: 3, y: 2 }, extent: vk::Extent2D { width: 8, height: 7 } };
        assert!(scaled_render_scissor(rect, output, output) == rect);
        let scaled = scaled_render_scissor(rect, output, scene);
        assert!(scaled.offset == vk::Offset2D { x: 2, y: 1 });
        assert!(scaled.extent == vk::Extent2D { width: 6, height: 6 });
        assert_eq!(scaled.offset.x as u32 + scaled.extent.width, scene.width);
        assert_eq!(scaled.offset.y as u32 + scaled.extent.height, scene.height);
        let clipped = vk::Rect2D { offset: vk::Offset2D { x: -3, y: -2 }, extent: vk::Extent2D { width: 20, height: 20 } };
        assert!(scaled_render_scissor(clipped, output, scene) == vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 }, extent: scene,
        });
    }

    /// How often each pixel is drawn.
    fn times_drawn(scissors: &[vk::Rect2D], raster: vk::Extent2D) -> Vec<u8> {
        let mut times = vec![0u8; (raster.width * raster.height) as usize];
        for rect in scissors {
            for y in rect.offset.y as u32..rect.offset.y as u32 + rect.extent.height {
                for x in rect.offset.x as u32..rect.offset.x as u32 + rect.extent.width {
                    times[(y * raster.width + x) as usize] += 1;
                }
            }
        }
        times
    }

    #[test]
    fn a_partial_frame_draws_no_pixel_twice() {
        // Two windows above each other on the turned 1080x2560 monitor, less
        // their rounded corners: what shows is the bar's strip, the columns
        // beside them and the strips between and below. Widened, the columns
        // and the strips overlapped by 34x28 px at the windows' corners.
        let output = vk::Extent2D { width: 1080, height: 2560 };
        let shows = [
            [0, 0, 1080, 56],
            [0, 56, 20, 1227], [1060, 56, 20, 1227],
            [0, 1283, 1080, 30],
            [0, 1313, 20, 1227], [1060, 1313, 20, 1227],
            [0, 2540, 1080, 20],
        ];
        for (scale, margin) in [(1.0, 0), (1.0, VIEW_RECT_MARGIN_PX), (1.0, 14), (0.75, 14), (0.5, 60)] {
            let scene = scaled_render_extent(output, scale);
            let whole = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: scene };
            // A still is drawn in strips: each clips them anew.
            let strip = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: scene.height as i32 / 3 },
                extent: vk::Extent2D { width: scene.width, height: scene.height / 3 },
            };
            for bounds in [whole, strip] {
                let scissors = view_scissors(&shows, margin, output, scene, bounds);
                let times = times_drawn(&scissors, scene);
                assert_eq!(times.iter().max(), Some(&1), "scale {scale}, margin {margin}");
                // And all that shows is drawn, with its margin.
                let one_by_one: Vec<vk::Rect2D> = shows.iter()
                    .flat_map(|rect| view_scissors(&[*rect], margin, output, scene, bounds)).collect();
                let wanted = times_drawn(&one_by_one, scene);
                assert!(times.iter().zip(&wanted).all(|(&drawn, &wanted)| (drawn > 0) == (wanted > 0)));
                assert!(margin == 0 || wanted.iter().any(|&times| times > 1), "the widened rectangles do overlap");
            }
        }
    }

    #[test]
    fn scene_coordinate_scaling_preserves_projection_and_pixel_footprint() {
        let output = vk::Extent2D { width: 3441, height: 1441 };
        let uniforms = FrameUniforms {
            canvas: LogicalRect { x: -129.25, y: 70.75, width: 4521.0, height: 2561.0 },
            focus_x: 2810.5, focus_y: 1180.25,
            tan_half_fov_x: 0.81, tan_half_fov_y: 0.46,
            ..FrameUniforms::default()
        };
        let viewport = LogicalRect { x: 1080.0, y: 757.0, width: 3441.0, height: 1441.0 };
        let original = ShaderFrame::from_uniforms(uniforms, viewport, 0.0);
        let coordinates = |frame: &ShaderFrame, uv: [f32; 2]| {
            let x = frame.viewport_rect[0] + uv[0] * frame.viewport_rect[2];
            let y = frame.viewport_rect[1] + uv[1] * frame.viewport_rect[3];
            [
                2.0 * (x - frame.projection_tangents[2]) / frame.canvas_rect[2],
                2.0 * (frame.projection_tangents[3] - y) / frame.canvas_rect[3],
                (x - frame.canvas_rect[0]) / frame.canvas_rect[2],
                (y - frame.canvas_rect[1]) / frame.canvas_rect[3],
            ]
        };
        for scale in [0.875, 0.75] {
            let scene = scaled_render_extent(output, scale);
            let mut frame = original;
            scale_scene_coordinates(&mut frame, output, scene);
            assert_eq!(frame.projection_tangents[..2], original.projection_tangents[..2]);
            assert_eq!(frame.camera_position_distance, original.camera_position_distance);
            assert_eq!(frame.camera_forward, original.camera_forward);
            for uv in [[0.0, 0.0], [0.123, 0.987], [0.5, 0.5], [1.0, 1.0]] {
                for (before, after) in coordinates(&original, uv).into_iter().zip(coordinates(&frame, uv)) {
                    assert!((before - after).abs() < 1.0e-6, "scale {scale}: {before} != {after}");
                }
            }
            let original_pixel_angle = 2.0 * original.projection_tangents[1] / original.canvas_rect[3];
            let scaled_pixel_angle = 2.0 * frame.projection_tangents[1] / frame.canvas_rect[3];
            let expected_ratio = output.height as f32 / scene.height as f32;
            assert!((scaled_pixel_angle / original_pixel_angle - expected_ratio).abs() < 1.0e-6);
            let mut single_output = original;
            single_output.canvas_rect[3] = output.height as f32;
            scale_scene_coordinates(&mut single_output, output, scene);
            assert!((single_output.canvas_rect[3] - scene.height as f32).abs() < 0.001);
        }
    }

    #[test]
    fn native_scene_coordinate_path_is_unchanged() {
        let output = vk::Extent2D { width: 3441, height: 1441 };
        let original = ShaderFrame::from_uniforms(FrameUniforms::default(),
            LogicalRect { x: 1080.0, y: 757.0, width: 3441.0, height: 1441.0 }, 0.0);
        let mut frame = original;
        scale_scene_coordinates(&mut frame, output, output);
        // ShaderFrame is repr(C), entirely arrays of four f32 values: no
        // padding, so this checks every unchanged push-constant byte.
        let bytes = |frame: &ShaderFrame| unsafe {
            std::slice::from_raw_parts((frame as *const ShaderFrame).cast::<u8>(), size_of::<ShaderFrame>()).to_vec()
        };
        assert_eq!(bytes(&frame), bytes(&original));
    }
}

impl OutputTarget {
    fn create(
        surface_loader: &ash::khr::surface::Instance,
        device: &DeviceState,
        surface: vk::SurfaceKHR,
        extent: vk::Extent2D,
        viewport: LogicalRect,
        debug_output_name: Option<&str>,
        debug_scene_name: &str,
    ) -> RendererResult<Self> {
        Self::create_with_old(
            surface_loader,
            device,
            surface,
            extent,
            viewport,
            debug_output_name,
            debug_scene_name,
            vk::SwapchainKHR::null(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_with_old(
        surface_loader: &ash::khr::surface::Instance,
        device: &DeviceState,
        surface: vk::SurfaceKHR,
        requested_extent: vk::Extent2D,
        viewport: LogicalRect,
        debug_output_name: Option<&str>,
        debug_scene_name: &str,
        old_swapchain: vk::SwapchainKHR,
    ) -> RendererResult<Self> {
        let capabilities = unsafe {
            surface_loader
                .get_physical_device_surface_capabilities(device.physical_device, surface)?
        };
        let formats = unsafe {
            surface_loader.get_physical_device_surface_formats(device.physical_device, surface)?
        };
        let offered = |wanted: vk::Format| formats
            .iter()
            .copied()
            .find(|format| format.format == wanted && format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR);
        let surface_format = device.deep_colour.then(|| offered(DEEP_FORMAT)).flatten()
            .or_else(|| offered(vk::Format::B8G8R8A8_SRGB))
            .or_else(|| formats.first().copied())
            .ok_or("the Wayland surface has no Vulkan color format")?;
        let present_modes = unsafe {
            surface_loader
                .get_physical_device_surface_present_modes(device.physical_device, surface)?
        };
        let present_mode = if present_modes.contains(&vk::PresentModeKHR::FIFO) {
            vk::PresentModeKHR::FIFO
        } else {
            *present_modes
                .first()
                .ok_or("the Wayland surface has no presentation mode")?
        };
        let extent = if capabilities.current_extent.width != u32::MAX {
            capabilities.current_extent
        } else {
            vk::Extent2D {
                width: requested_extent.width.clamp(
                    capabilities.min_image_extent.width,
                    capabilities.max_image_extent.width,
                ),
                height: requested_extent.height.clamp(
                    capabilities.min_image_extent.height,
                    capabilities.max_image_extent.height,
                ),
            }
        };
        if debug_output_name.is_some()
            && !capabilities
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::TRANSFER_SRC)
        {
            return Err("the Wayland swapchain does not support debug screenshot readback".into());
        }
        let capture_supported = capabilities.supported_usage_flags.contains(vk::ImageUsageFlags::TRANSFER_SRC);
        let image_usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
            | if capture_supported { vk::ImageUsageFlags::TRANSFER_SRC } else { vk::ImageUsageFlags::empty() };
        // One more than the surface's minimum: with two, the compositor
        // holds one on screen and the other until its next frame, and every
        // acquire waited for it (5.3 ms a frame in a nested Hyprland,
        // against 1.2 ms with three).
        let min_image_count = (capabilities.min_image_count.max(1) + 1).min(
            if capabilities.max_image_count > 0 {
                capabilities.max_image_count
            } else {
                u32::MAX
            },
        );
        let composite_alpha = [
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::INHERIT,
        ]
        .into_iter()
        .find(|alpha| capabilities.supported_composite_alpha.contains(*alpha))
        .ok_or("the Wayland surface has no compatible alpha mode")?;
        let swapchain_info = vk::SwapchainCreateInfoKHR::default()
            .surface(surface)
            .min_image_count(min_image_count)
            .image_format(surface_format.format)
            .image_color_space(surface_format.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(image_usage)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(capabilities.current_transform)
            .composite_alpha(composite_alpha)
            .present_mode(present_mode)
            .clipped(true)
            .old_swapchain(old_swapchain);
        let swapchain = unsafe {
            device
                .swapchain_loader
                .create_swapchain(&swapchain_info, None)?
        };
        let render_scale = parse_render_scale(env::var("EARTH_NATIVE_RENDER_SCALE").ok().as_deref());
        let scene_extent = scaled_render_extent(extent, render_scale);
        if scene_extent != extent {
            eprintln!("earth-native: render-scale output={}x{} scene={}x{} scale={render_scale}",
                extent.width, extent.height, scene_extent.width, scene_extent.height);
        }
        // Filled below; on any failure the partly built resources are
        // released (destroy_swapchain_resources) instead of leaked.
        let mut target = Self {
            surface,
            swapchain,
            format: surface_format.format,
            extent,
            scene_extent,
            images: Vec::new(),
            views: Vec::new(),
            command_buffers: Vec::new(),
            image_available: vk::Semaphore::null(),
            render_finished: Vec::new(),
            in_flight: vk::Fence::null(),
            needs_recreate: false,
            viewport,
            debug_capture: None,
            output_name: debug_output_name.unwrap_or("output").to_owned(),
            capture_supported,
            query_base: None,
            last_gpu_ticks: [0; 4],
            // Presented-frame counter; queries are written+read only when
            // `query_clock % timestamp_sample_every() == 0`, otherwise the last
            // sample is reused by status_fields.
            query_clock: 0,
            query_pending: 0,
            slow_waits: SlowWaitTracker::default(),
            hdr: None,
            cloud: None,
            bodies: Vec::new(),
            last_meter: None,
            failure: None,
            surface_lost: false,
            view: OutputView::Full,
            scene_complete: false,
            drawn_share: 1.0,
            retry_at: None,
            depth: 8,
            stills: None,
            still_commands: Vec::new(),
            still_view: None,
            still_margin: VIEW_RECT_MARGIN_PX,
            still_grain: 0.0,
            still_clock: 0,
            shows: Vec::new(),
            show_clock: 0,
            show_timed: None,
            last_show_ticks: 0,
            stale_images: Vec::new(),
        };
        let built = (|| -> RendererResult<()> {
            unsafe {
                target.images = device.swapchain_loader.get_swapchain_images(swapchain)?;
                target.stale_images = vec![true; target.images.len()];
                for &image in &target.images {
                    let subresource_range = vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_mip_level(0)
                        .level_count(1)
                        .base_array_layer(0)
                        .layer_count(1);
                    let view_info = vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(surface_format.format)
                        .subresource_range(subresource_range);
                    target.views.push(device.device.create_image_view(&view_info, None)?);
                }
                let command_info = vk::CommandBufferAllocateInfo::default()
                    .command_pool(device.command_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(target.images.len() as u32);
                target.command_buffers = device.device.allocate_command_buffers(&command_info)?;
                let semaphore_info = vk::SemaphoreCreateInfo::default();
                target.image_available = device.device.create_semaphore(&semaphore_info, None)?;
                for _ in 0..target.images.len() {
                    target.render_finished.push(device.device.create_semaphore(&semaphore_info, None)?);
                }
                let fence_info = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
                target.in_flight = device.device.create_fence(&fence_info, None)?;
                target.debug_capture = debug_output_name
                    .map(|output_name| {
                        DebugCapture::create(
                            &device.device,
                            device.memory_properties,
                            extent,
                            surface_format.format,
                            output_name,
                            debug_scene_name,
                        )
                    })
                    .transpose()?;
            }
            Ok(())
        })();
        if let Err(error) = built {
            unsafe { target.destroy_swapchain_resources(&device.device, device.command_pool, &device.swapchain_loader) };
            return Err(error);
        }
        Ok(target)
    }

    /// Whether the output has a swapchain; false after a failed rebuild
    /// released it, until a later rebuild succeeds.
    fn is_live(&self) -> bool {
        self.swapchain != vk::SwapchainKHR::null()
    }

    /// Contain one output's failure: log it once per distinct error and
    /// schedule a rebuild. Only a lost device is handed back to the caller,
    /// since no other output can render either.
    fn record_failure(&mut self, output_id: u32, stage: &str, error: Box<dyn std::error::Error>) -> RendererResult<()> {
        if is_device_lost(error.as_ref()) {
            return Err(error);
        }
        let message = format!("{stage}: {error}");
        if self.failure.as_deref() != Some(message.as_str()) {
            eprintln!("earth-native: output {output_id} ({}) {message}; will retry", self.output_name);
            self.failure = Some(message);
        }
        self.surface_lost = vk_result(error.as_ref()) == Some(vk::Result::ERROR_SURFACE_LOST_KHR);
        self.needs_recreate = true;
        Ok(())
    }

    fn record_recovery(&mut self, output_id: u32) {
        self.surface_lost = false;
        self.retry_at = None;
        if let Some(failure) = self.failure.take() {
            eprintln!("earth-native: output {output_id} ({}) recovered after: {failure}", self.output_name);
        }
    }

    /// Destroy the swapchain and everything tied to it, keeping the surface
    /// and the debug-capture request; the output then waits, not live, for
    /// a rebuild from a null old swapchain. The device must be idle.
    unsafe fn release_swapchain(
        &mut self,
        device: &Device,
        command_pool: vk::CommandPool,
        swapchain_loader: &ash::khr::swapchain::Device,
    ) {
        let debug_capture = self.debug_capture.take();
        self.destroy_swapchain_resources(device, command_pool, swapchain_loader);
        self.debug_capture = debug_capture;
        self.swapchain = vk::SwapchainKHR::null();
        self.images.clear();
        self.views.clear();
        self.command_buffers.clear();
        self.image_available = vk::Semaphore::null();
        self.render_finished.clear();
        self.in_flight = vk::Fence::null();
        self.hdr = None;
        self.cloud = None;
        self.bodies.clear();
        self.stills = None;
        self.still_commands.clear();
        self.shows.clear();
        self.show_timed = None;
        self.last_meter = None;
        self.query_pending = 0;
        self.needs_recreate = true;
    }

    /// Waits for this output's last picture, reads back what the GPU left
    /// for it, and makes the targets the next one is drawn into. False: skip
    /// this one.
    unsafe fn begin_picture(&mut self, device: &DeviceState, pipeline: &Pipeline, still: bool) -> RendererResult<bool> {
        // Fast path: the previous frame finished long before this tick,
        // so poll without blocking first. Healthy frames skip the 3 s
        // kernel wait and both clock reads; only a genuinely unsignaled
        // fence pays for Instant + the bounded blocking wait below.
        match device.device.wait_for_fences(&[self.in_flight], true, 0) {
            Ok(()) => {
                self.slow_waits.record(0.0);
            }
            Err(vk::Result::TIMEOUT) => {
                let fence_wait_started = Instant::now();
                match device
                    .device
                    .wait_for_fences(&[self.in_flight], true, 3_000_000_000)
                {
                    Ok(()) => {
                        let fence_wait_ms =
                            fence_wait_started.elapsed().as_secs_f32() * 1000.0;
                        if self.slow_waits.record(fence_wait_ms) {
                            eprintln!(
                                "earth-native: slow fence wait {:.0} ms ({}x{}); compositor/GPU starved the fence",
                                fence_wait_ms, self.extent.width, self.extent.height
                            );
                        }
                    }
                    Err(vk::Result::TIMEOUT) => {
                        self.slow_waits.record(3000.0);
                        eprintln!(
                            "earth-native: GPU fence timeout ({}x{}, ticks {:?}); skipping frame",
                            self.extent.width, self.extent.height, self.last_gpu_ticks
                        );
                        return Ok(false);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
        // The fence guarantees this output's previous submission (the one
        // that wrote these queries) has completed, so the prior frame's
        // GPU timing can be read back before this frame reuses the slots.
        // Sampled 1/N frames (and every still); in between the last sample
        // stays put.
        let mut ticks = [0u64; (SCENE_QUERIES * MAX_STILL_STEPS) as usize];
        let timed = &mut ticks[..(SCENE_QUERIES * self.query_pending) as usize];
        if let (Some(query_base), false) = (self.query_base, timed.is_empty()) {
            if device
                .device
                .get_query_pool_results(device.timestamp_pool, query_base, timed, vk::QueryResultFlags::TYPE_64)
                .is_ok()
            {
                self.last_gpu_ticks = stage_ticks(timed);
                self.query_pending = 0;
            }
        }
        // The same fence covers the last frame's metering copy.
        if let Some(hdr) = self.hdr.as_mut() {
            if hdr.pending_preexposure.is_some() {
                hdr.meter_preexposure = hdr.pending_preexposure;
                hdr.meter_moon = hdr.pending_moon;
                hdr.meter_min_share = hdr.pending_min_share;
                self.last_meter = hdr.read_meter();
            }
        }
        if self.hdr.as_ref().map(|hdr| hdr.extent) != Some(self.scene_extent) {
            if let Some(old) = self.hdr.take() {
                old.destroy(&device.device);
            }
            self.hdr = Some(HdrTarget::create(&device.device, device.memory_properties, &pipeline.post, self.scene_extent)?);
            self.last_meter = None;
            self.scene_complete = false;
        }
        if self.cloud.as_ref().map(|cloud| cloud.extent) != Some(self.scene_extent) {
            if let Some(old) = self.cloud.take() {
                old.destroy(&device.device);
            }
            self.cloud = Some(CloudLayer::create(&device.device, device.memory_properties, &pipeline.cloud_shared, self.scene_extent)?);
        }
        while self.bodies.len() < 1 + MAX_GLOBES {
            self.bodies.push(BodyPointsBuffer::create(&device.device, device.memory_properties, &pipeline.body_points_shared)?);
        }
        if self.slow_waits.take_self_heal() {
            // A run of slow waits means the sync state behind this
            // swapchain is confused (driver/compositor starvation). A
            // rebuild recreates fences and sync objects from scratch -
            // the same recovery a service restart gives, without losing
            // the session. Checked before acquiring: an acquired image
            // would be left unpresented, with `image_available` holding
            // a pending signal when the rebuild destroys it.
            eprintln!(
                "earth-native: self-healing swapchain for {}x{} after repeated slow GPU waits",
                self.extent.width, self.extent.height
            );
            self.needs_recreate = true;
            return Ok(false);
        }
        if still {
            if self.stills.as_ref().map(|stills| stills.extent) != Some(self.extent) {
                if let Some(old) = self.stills.take() {
                    old.destroy(&device.device);
                }
                self.stills = Some(Stills::create(&device.device, device.memory_properties, &pipeline.between, self.extent)?);
            }
            if self.still_commands.is_empty() {
                self.still_commands = device.device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
                    .command_pool(device.command_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(MAX_STILL_STEPS))?;
            }
        }
        Ok(true)
    }

    /// Draws the scene into `goal`; false when it could not (yet).
    fn render(
        &mut self,
        device: &DeviceState,
        pipeline: &Pipeline,
        uniforms: FrameUniforms,
        body_selector: f32,
        camera: &CameraSettings,
        goal: Goal,
    ) -> RendererResult<bool> {
        unsafe {
            let (still, step, steps) = match goal {
                Goal::Screen => (None, 0, 1),
                Goal::Still { shot, step, plan } => (Some((shot, plan)), step, plan.steps.clamp(1, MAX_STILL_STEPS)),
            };
            let (first, last) = (step == 0, step + 1 == steps);
            // The part of the canvas the picture samples: a still's lies a
            // fraction of a pixel aside.
            let area = still.map_or(self.viewport, |(shot, _)| shot.viewport(self.viewport, self.extent));
            // The strip of the scene this submission draws (none: the camera
            // stage alone).
            let strips = (steps - 1).max(1);
            let strip = (step < strips).then(|| scene_strip(self.scene_extent, step, strips));
            let capture_buffer = self.debug_capture.as_mut().filter(|_| still.is_none()).and_then(|capture| {
                capture.is_due().then_some(capture.buffer)
            });
            if first && !self.begin_picture(device, pipeline, still.is_some())? {
                return Ok(false);
            }
            let query_base = self.query_base.unwrap_or(0) + SCENE_QUERIES * step;
            let sample_gpu = self.query_base.is_some()
                && (still.is_some() || self.query_clock % timestamp_sample_every() == 0);
            let (command_buffer, image_index) = if still.is_some() {
                (self.still_commands[step as usize], 0)
            } else {
                match self.acquire(device, self.image_available)? {
                    Some(image_index) => (self.command_buffers[image_index as usize], image_index),
                    None => return Ok(false),
                }
            };
            if first {
                device.device.reset_fences(&[self.in_flight])?;
            }
            device
                .device
                .reset_command_buffer(command_buffer, vk::CommandBufferResetFlags::empty())?;
            // Re-recorded fresh on every submit; ONE_TIME_SUBMIT lets the driver
            // skip retaining internal state for this buffer across submits.
            let begin_info = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device
                .device
                .begin_command_buffer(command_buffer, &begin_info)?;
            if sample_gpu {
                device.device.cmd_reset_query_pool(
                    command_buffer,
                    device.timestamp_pool,
                    query_base,
                    SCENE_QUERIES,
                );
                // (Not the top of the pipe: another output's frame may still
                // be drawing ahead of this one.)
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    device.timestamp_pool,
                    query_base,
                );
            }
            let range = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .base_mip_level(0)
                .level_count(1)
                .base_array_layer(0)
                .layer_count(1);
            let mut shader_frame = ShaderFrame::from_uniforms(uniforms, area, body_selector);
            scale_scene_coordinates(&mut shader_frame, self.extent, self.scene_extent);
            // The otherwise unused .w lane carries the camera pre-exposure.
            shader_frame.camera_position_distance[3] = camera.preexposure;
            shader_frame.material_state[1] = if uniforms.live_cloud_unreal && body_selector < 1.0 {
                // The max-realism look has no lightning and no night series:
                // its night reads the moonlight here (unreal_night.glsl).
                moonlight_share(&uniforms) as f32
            } else {
                night_lane(shader_frame.material_state[1], camera.night_ev, camera.preexposure)
            };
            let aurora = uniforms.live_cloud_unreal && body_selector < 1.0
                && aurora_in_view(uniforms.camera_position, [shader_frame.sun_direction[0], shader_frame.sun_direction[1], shader_frame.sun_direction[2]]);
            if aurora {
                shader_frame.material_state[0] += AURORA_DRAWN;
            }
            // The aurora rides on the night gain; it keeps its display brightness.
            shader_frame.material_state[2] *= aurora_display_gain(nadir_moonlight(&shader_frame))
                * aurora_night_compensation(camera.night_ev, camera.preexposure);
            let viewport = [vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: self.scene_extent.width as f32,
                height: self.scene_extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }];
            // The cloud pre-pass, over the Earth's own scissor, before every
            // textured Earth draw: that pipeline reads its cloud shadows
            // from set 2 (the meter's draws work theirs out inline).
            let earth_scissor = self.earth_scissor(uniforms, area, body_selector)
                .map(|output_scissor| (output_scissor, scaled_render_scissor(output_scissor, self.extent, self.scene_extent)));
            let textured_sets = match (device.day_color_textures.as_ref(), device.virtual_texture.as_ref()) {
                (Some(textures), Some(virtual_texture)) if body_selector < 1.0 => Some([textures.descriptor_set, virtual_texture.descriptor_set]),
                _ => None,
            };
            // A partial frame redraws only what shows between opaque
            // windows; the scene target keeps the rest of the last complete
            // frame (the camera stage still fills the whole swapchain image).
            let whole_scene = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.scene_extent };
            // (What windows cover is asked for whole now and then, and when no
            // still has it while a swapchain image waits for it.)
            let whole_still = still.is_some_and(|(_, plan)| plan.whole)
                || still.is_some() && self.stale_images.contains(&true)
                    && self.stills.as_ref().is_none_or(|stills| stills.whole().is_none());
            let view_rects: Option<Vec<[i32; 4]>> = if first {
                match (forced_view(), &self.view) {
                    _ if whole_still => None,
                    // The test hook's region holds for readbacks too: they are
                    // how a partial frame is looked at.
                    (Some(rects), _) if self.scene_complete && self.query_clock % FORCED_VIEW_WHOLE_EVERY != 0 => Some(rects.to_vec()),
                    (None, OutputView::Region(rects)) if self.scene_complete && capture_buffer.is_none() => Some(rects.clone()),
                    _ => None,
                }
            } else {
                // One picture, one region, whatever has moved since it began.
                self.still_view.clone()
            };
            if let Some((_, plan)) = still.filter(|_| first) {
                self.still_view = view_rects.clone();
                self.still_margin = VIEW_RECT_MARGIN_PX.max(plan.reach_px.clamp(0.0, 400.0).ceil() as i32 + 3);
            }
            let margin = if still.is_some() { self.still_margin } else { VIEW_RECT_MARGIN_PX };
            let (extent, scene_extent, dither_step) = (self.extent, self.scene_extent, self.dither_step());
            let scissors_within = |bounds: vk::Rect2D| match view_rects.as_deref() {
                Some(rects) => view_scissors(rects, margin, extent, scene_extent, bounds),
                None => vec![bounds],
            };
            let cloud_set = match (self.cloud.as_mut(), textured_sets, earth_scissor) {
                // Drawn with the first strip, for all of them.
                (Some(cloud), Some(_), Some(_)) if !first => Some(cloud.descriptor_set),
                (Some(cloud), Some(sets), Some((_, scissor))) => {
                    let material_bits = shader_frame.material_state[0] as u32;
                    if (material_bits & 1024) != 0 {
                        // Standalone IncredibleEarth80K mode shades its 32K cloud
                        // shell directly inside the Earth pass: skip both cloud
                        // pre-passes completely to save GPU time. Its aurora,
                        // where there is one, has a small pass of its own.
                        cloud.record_idle(&device.device, command_buffer);
                        if aurora {
                            cloud.ensure_aurora(&device.device, device.memory_properties)?;
                            device.device.cmd_bind_descriptor_sets(
                                command_buffer,
                                vk::PipelineBindPoint::GRAPHICS,
                                pipeline.layout,
                                0,
                                &[sets[0], sets[1], cloud.descriptor_set],
                                &[],
                            );
                            device.device.cmd_push_constants(command_buffer, pipeline.layout, vk::ShaderStageFlags::FRAGMENT, 0,
                                std::slice::from_raw_parts((&shader_frame as *const ShaderFrame).cast::<u8>(), size_of::<ShaderFrame>()));
                            cloud.record_aurora_begin(&device.device, command_buffer);
                            let layer = cloud.aurora_extent;
                            device.device.cmd_set_viewport(command_buffer, 0, &[vk::Viewport {
                                x: 0.0, y: 0.0, width: layer.width as f32, height: layer.height as f32, min_depth: 0.0, max_depth: 1.0,
                            }]);
                            device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.aurora_layer);
                            for rect in scissors_within(scissor) {
                                // (With the neighbours the Earth pass reads between.)
                                let wide = vk::Rect2D {
                                    offset: vk::Offset2D { x: rect.offset.x - 2, y: rect.offset.y - 2 },
                                    extent: vk::Extent2D { width: rect.extent.width + 4, height: rect.extent.height + 4 },
                                };
                                device.device.cmd_set_scissor(command_buffer, 0, &[scaled_render_scissor(wide, scene_extent, layer)]);
                                device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                            }
                            cloud.record_aurora_end(&device.device, command_buffer);
                        } else {
                            cloud.record_aurora_idle(&device.device, command_buffer);
                        }
                        Some(cloud.descriptor_set)
                    } else {
                        // Close enough for the cloud volume (cloud_volume.glsl
                        // VOLUME_FAR_KM) somewhere in view: the pixel under the
                        // camera is the finest one can be.
                        let [x, y, z, _] = shader_frame.camera_position_distance;
                        let altitude_km = ((x * x + y * y + z * z).sqrt() / REFERENCE_SURFACE_RADIUS - 1.0) * crate::atmosphere::EARTH_RADIUS_KM;
                        let nadir_pixel_km = (altitude_km - 1.0).max(0.0) * 2.0 * shader_frame.projection_tangents[0]
                            / shader_frame.canvas_rect[2].max(1.0);
                        // EARTH_NATIVE_NO_CLOUD_VOLUME keeps the flat layer at every zoom.
                        let volume = nadir_pixel_km < CLOUD_VOLUME_FAR_KM && material_bits & 4 != 0 && material_bits & 32 == 0
                            && std::env::var_os("EARTH_NATIVE_NO_CLOUD_VOLUME").is_none();
                        let set_bytes = |frame: &ShaderFrame| std::slice::from_raw_parts(
                            (frame as *const ShaderFrame).cast::<u8>(),
                            size_of::<ShaderFrame>(),
                        ).to_vec();
                        let volume_baked = volume && cloud.ensure_bake(&device.device, device.memory_properties).is_ok();
                        let bytes = set_bytes(&shader_frame);
                        device.device.cmd_bind_descriptor_sets(
                            command_buffer,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline.layout,
                            0,
                            &[sets[0], sets[1], cloud.descriptor_set],
                            &[],
                        );
                        device.device.cmd_push_constants(command_buffer, pipeline.layout, vk::ShaderStageFlags::FRAGMENT, 0, &bytes);
                        if volume_baked {
                            cloud.record_bake_begin(&device.device, command_buffer);
                            let bake = cloud.bake_extent;
                            device.device.cmd_set_viewport(command_buffer, 0, &[vk::Viewport {
                                x: 0.0, y: 0.0, width: bake.width as f32, height: bake.height as f32, min_depth: 0.0, max_depth: 1.0,
                            }]);
                            device.device.cmd_set_scissor(command_buffer, 0, &[vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: bake }]);
                            device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.cloud_bake);
                            device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                            cloud.record_bake_end(&device.device, command_buffer);
                        } else {
                            cloud.record_bake_idle(&device.device, command_buffer);
                        }
                        cloud.drop_aurora(&device.device, device.memory_properties)?;
                        cloud.record_aurora_idle(&device.device, command_buffer);
                        cloud.ensure_layers(&device.device, device.memory_properties)?;
                        cloud.record_begin(&device.device, command_buffer);
                        device.device.cmd_set_viewport(command_buffer, 0, &viewport);
                        let layer_pipeline = if volume_baked { pipeline.cloud_layer_volume } else { pipeline.cloud_layer };
                        device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, layer_pipeline);
                        for rect in scissors_within(scissor) {
                            device.device.cmd_set_scissor(command_buffer, 0, &[rect]);
                            device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                        }
                        cloud.record_end(&device.device, command_buffer);
                        Some(cloud.descriptor_set)
                    }
                }
                _ => None,
            };
            if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    device.timestamp_pool,
                    query_base + 1,
                );
            }
            let strip_within = |bounds: vk::Rect2D| strip.and_then(|strip| intersection(bounds, strip))
                .map_or_else(Vec::new, scissors_within);
            let scene_scissors = strip_within(whole_scene);
            let skip_star_pass = body_selector < 0.5
                && view_rects.is_none()
                && earth_scissor.is_some()
                && earth_covers_viewport(&uniforms, area);
            let run_meter = !(uniforms.live_cloud_unreal && body_selector < 0.5);
            let hdr = self.hdr.as_mut().expect("HDR target created above");
            if first {
                hdr.record_begin(&device.device, command_buffer, view_rects.is_some());
            } else {
                hdr.record_continue(&device.device, command_buffer);
            }
            // (After this output's fence: the GPU is done with last frame's.)
            if let Some(texture) = device.star_texture.as_ref() {
                self.write_bodies(&texture.planets, &uniforms);
            }
            let globes = self.globe_draws(device, &uniforms, area, camera);
            let hdr = self.hdr.as_mut().expect("HDR target created above");
            if let Some(strip) = strip {
                // The opaque star pass overwrites every pixel of the scene target,
                // so DONT_CARE skips a clear; when the opaque Earth disc fills 100%
                // of the viewport, skipping both star passes and hardware-clearing
                // to black saves ~1.1 ms at 3440x1440 with bit-identical pixels.
                let color_attachment = [vk::RenderingAttachmentInfo::default()
                    .image_view(hdr.attachment_view)
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(if view_rects.is_some() {
                        vk::AttachmentLoadOp::LOAD
                    } else if skip_star_pass {
                        vk::AttachmentLoadOp::CLEAR
                    } else {
                        vk::AttachmentLoadOp::DONT_CARE
                    })
                    .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] } })
                    .store_op(vk::AttachmentStoreOp::STORE)];
                let rendering_info = vk::RenderingInfo::default()
                    .render_area(strip)
                    .layer_count(1)
                    .color_attachments(&color_attachment);
                device
                    .device
                    .cmd_begin_rendering(command_buffer, &rendering_info);
                let scissor = [vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: self.scene_extent,
                }];
                let bytes = std::slice::from_raw_parts(
                    (&shader_frame as *const ShaderFrame).cast::<u8>(),
                    size_of::<ShaderFrame>(),
                );
                device.device.cmd_push_constants(
                    command_buffer,
                    pipeline.layout,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    bytes,
                );
                device.device.cmd_set_viewport(command_buffer, 0, &viewport);
                device.device.cmd_set_scissor(command_buffer, 0, &scissor);
                if !skip_star_pass {
                    let star_pipeline = if let Some(texture) = device.star_texture.as_ref() {
                        device.device.cmd_bind_descriptor_sets(
                            command_buffer,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline.layout,
                            0,
                            &[texture.descriptor_set],
                            &[],
                        );
                        if let Some(bodies) = self.bodies.first() {
                            device.device.cmd_bind_descriptor_sets(
                                command_buffer,
                                vk::PipelineBindPoint::GRAPHICS,
                                pipeline.layout,
                                3,
                                &[bodies.descriptor_set],
                                &[],
                            );
                        }
                        pipeline.stars_textured
                    } else {
                        pipeline.stars_procedural
                    };
                    device.device.cmd_bind_pipeline(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        star_pipeline,
                    );
                    for rect in &scene_scissors {
                        device.device.cmd_set_scissor(command_buffer, 0, &[*rect]);
                        device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                    }
                    // Catalogue stars: one additive quad each, on top of the sky and
                    // under the planet (whose opaque disc covers them).
                    if let Some(texture) = device.star_texture.as_ref().filter(|texture| texture.star_count > 0) {
                        let star_frame = StarFrame::from_uniforms(uniforms, area, self.extent.width, self.scene_extent.width, body_selector, shader_frame.camera_position_distance[3]);
                        if star_frame.params[2] > 0.0 {
                            if let Some(union_rect) = union_scissor(&scene_scissors) {
                                let star_bytes = std::slice::from_raw_parts(
                                    (&star_frame as *const StarFrame).cast::<u8>(),
                                    size_of::<StarFrame>(),
                                );
                                device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.star_points);
                                device.device.cmd_bind_descriptor_sets(
                                    command_buffer,
                                    vk::PipelineBindPoint::GRAPHICS,
                                    pipeline.star_points_layout,
                                    0,
                                    &[texture.descriptor_set],
                                    &[],
                                );
                                device.device.cmd_push_constants(
                                    command_buffer,
                                    pipeline.star_points_layout,
                                    vk::ShaderStageFlags::VERTEX,
                                    0,
                                    star_bytes,
                                );
                                device.device.cmd_set_scissor(command_buffer, 0, &[union_rect]);
                                device.device.cmd_draw(command_buffer, texture.star_count * 6, 1, 0, 0);
                                // Different push-constant ranges make the layouts
                                // incompatible: restore set 0 and push constants.
                                device.device.cmd_bind_descriptor_sets(
                                    command_buffer,
                                    vk::PipelineBindPoint::GRAPHICS,
                                    pipeline.layout,
                                    0,
                                    &[texture.descriptor_set],
                                    &[],
                                );
                                device.device.cmd_push_constants(
                                    command_buffer,
                                    pipeline.layout,
                                    vk::ShaderStageFlags::FRAGMENT,
                                    0,
                                    bytes,
                                );
                            }
                        }
                    }
                }
                if sample_gpu {
                    device.device.cmd_write_timestamp(
                        command_buffer,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        device.timestamp_pool,
                        query_base + 2,
                    );
                }
                // The other globes, the far ones first: each over what is
                // behind it.
                record_globes(&device.device, pipeline, command_buffer, &globes, false, &strip_within);
                let mut meter_draw = None;
                if let Some((output_scissor, earth_scissor)) = earth_scissor {
                    // Jupiter has no virtual-texture bundle and renders the
                    // procedural gas-giant material, as does a missing bundle.
                    let earth_pipeline = if let (Some([textures, virtual_texture]), Some(cloud)) = (textured_sets, cloud_set) {
                        device.device.cmd_bind_descriptor_sets(
                            command_buffer,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline.layout,
                            0,
                            &[textures, virtual_texture, cloud],
                            &[],
                        );
                        if uniforms.live_cloud_unreal {
                            pipeline.earth_textured_unreal
                        } else {
                            pipeline.earth_textured
                        }
                    } else {
                        pipeline.earth_procedural
                    };
                    // earth.frag reads the bodies' block (set 3: the drawn
                    // body's parameters) and its maps (set 0); the catalogue
                    // stars' own layout and the other globes left theirs.
                    if let (None, Some(texture)) = (textured_sets, device.star_texture.as_ref()) {
                        device.device.cmd_bind_descriptor_sets(
                            command_buffer,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline.layout,
                            0,
                            &[texture.descriptor_set],
                            &[],
                        );
                    }
                    device.device.cmd_push_constants(command_buffer, pipeline.layout, vk::ShaderStageFlags::FRAGMENT, 0, bytes);
                    if let Some(bodies) = self.bodies.first() {
                        device.device.cmd_bind_descriptor_sets(
                            command_buffer,
                            vk::PipelineBindPoint::GRAPHICS,
                            pipeline.layout,
                            3,
                            &[bodies.descriptor_set],
                            &[],
                        );
                    }
                    device.device.cmd_bind_pipeline(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        earth_pipeline,
                    );
                    for rect in strip_within(earth_scissor) {
                        device.device.cmd_set_scissor(command_buffer, 0, &[rect]);
                        device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                    }
                    let meter_pipelines = if earth_pipeline == pipeline.earth_textured {
                        pipeline.meter.textured
                    } else {
                        pipeline.meter.procedural
                    };
                    meter_draw = Some((meter_pipelines, output_scissor));
                }
                record_globes(&device.device, pipeline, command_buffer, &globes, true, &strip_within);
                device.device.cmd_end_rendering(command_buffer);
                // The meter sees the whole Earth, once per picture.
                if run_meter && step + 1 == strips {
                    hdr.ensure_meter_image(&device.device, device.memory_properties)?;
                    // The exposure meter's own small draws of the Earth (post.rs
                    // read_meter), with the descriptor sets the Earth pass bound.
                    // Without the Earth in frame they leave the meter empty.
                    hdr.record_meter_begin(&device.device, command_buffer);
                    if let Some((meter_pipelines, output_scissor)) = meter_draw {
                        // (A globe in front left its own sets bound.)
                        if let (None, Some(texture), Some(bodies)) = (textured_sets, device.star_texture.as_ref(), self.bodies.first()) {
                            for (set, bound) in [(0, texture.descriptor_set), (3, bodies.descriptor_set)] {
                                device.device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS,
                                    pipeline.layout, set, &[bound], &[]);
                            }
                        }
                        let meter_extent = hdr.meter_render_extent();
                        device.device.cmd_set_viewport(command_buffer, 0, &[vk::Viewport {
                            x: 0.0, y: 0.0,
                            width: meter_extent.width as f32, height: meter_extent.height as f32,
                            min_depth: 0.0, max_depth: 1.0,
                        }]);
                        device.device.cmd_set_scissor(command_buffer, 0,
                            &[scaled_render_scissor(output_scissor, self.extent, meter_extent)]);
                        let mut meter_frame = ShaderFrame::from_uniforms(uniforms, area, body_selector);
                        scale_scene_coordinates(&mut meter_frame, self.extent, meter_extent);
                        meter_frame.camera_position_distance[3] = camera.preexposure;
                        meter_frame.material_state[1] = night_lane(meter_frame.material_state[1], camera.night_ev, camera.preexposure);
                        meter_frame.material_state[2] *= aurora_display_gain(nadir_moonlight(&meter_frame));
                        let meter_bytes = std::slice::from_raw_parts(
                            (&meter_frame as *const ShaderFrame).cast::<u8>(),
                            size_of::<ShaderFrame>(),
                        );
                        device.device.cmd_push_constants(command_buffer, pipeline.layout, vk::ShaderStageFlags::FRAGMENT, 0, meter_bytes);
                        for meter_pipeline in meter_pipelines {
                            device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, meter_pipeline);
                            device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                        }
                    }
                    hdr.record_meter_end(&device.device, command_buffer);
                }
            } else if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    device.timestamp_pool,
                    query_base + 2,
                );
            }
            if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    device.timestamp_pool,
                    query_base + 3,
                );
            }
            if last {
                hdr.record_resolve(&device.device, command_buffer);
                hdr.record_bloom(&device.device, command_buffer, &pipeline.post);
                // The camera stage fills the swapchain image whole; of a still it
                // redraws what shows, as the scene did.
                let mut camera_scissors = vec![vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.extent }];
                let mut kept = false;
                let view = if let Some(stills) = self.stills.as_ref().filter(|_| still.is_some()) {
                    let slot = stills.next();
                    kept = stills.record_begin(&device.device, command_buffer, slot, view_rects.is_some());
                    if kept {
                        let all = camera_scissors[0];
                        camera_scissors = view_scissors(view_rects.as_deref().unwrap_or_default(), margin, self.extent, self.extent, all);
                    }
                    stills.view(slot)
                } else {
                    let to_color = vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .image(self.images[image_index as usize])
                        .subresource_range(range);
                    device.device.cmd_pipeline_barrier(
                        command_buffer,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_color],
                    );
                    self.views[image_index as usize]
                };
                let present_attachment = [vk::RenderingAttachmentInfo::default()
                    .image_view(view)
                    .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .load_op(if kept { vk::AttachmentLoadOp::LOAD } else { vk::AttachmentLoadOp::DONT_CARE })
                    .store_op(vk::AttachmentStoreOp::STORE)];
                let present_info = vk::RenderingInfo::default()
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D { x: 0, y: 0 },
                        extent: self.extent,
                    })
                    .layer_count(1)
                    .color_attachments(&present_attachment);
                device.device.cmd_begin_rendering(command_buffer, &present_info);
                // The camera and procedural sensor noise run at final output
                // resolution; the scene sampler provides bilinear reconstruction.
                device.device.cmd_set_viewport(command_buffer, 0, &[vk::Viewport {
                    width: self.extent.width as f32, height: self.extent.height as f32,
                    ..viewport[0]
                }]);
                let mut post_frame = camera.post;
                post_frame.projection = [uniforms.tan_half_fov_x, uniforms.tan_half_fov_y, uniforms.focus_x, uniforms.focus_y];
                post_frame.canvas = [uniforms.canvas.x, uniforms.canvas.y, uniforms.canvas.width, uniforms.canvas.height];
                post_frame.viewport = [area.x, area.y, area.width, area.height];
                let unreal = uniforms.live_cloud_unreal && body_selector < 0.5;
                let post_pipeline = if still.is_some() {
                    // Resampled and blended before it is shown: kept finer than
                    // the display, without the noise that belongs to a frame.
                    post_frame.finish = [1.0, 1.0 / 1023.0, between::SHARPEN, 0.0];
                    self.still_grain = if unreal { 0.0 } else { post_frame.tone[3] };
                    post_frame.tone[3] = 0.0;
                    pipeline.post.still[usize::from(unreal)]
                } else {
                    // (A readback is an 8-bit picture, whatever the display.)
                    let step = if capture_buffer.is_some() { 1.0 / 255.0 } else { dither_step };
                    post_frame.finish = [if is_srgb_format(self.format) { 0.0 } else { 1.0 }, step, 0.0, 0.0];
                    if unreal { pipeline.post.pipeline_unreal } else { pipeline.post.pipeline }
                };
                device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, post_pipeline);
                device.device.cmd_bind_descriptor_sets(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline.post.layout,
                    0,
                    &[hdr.descriptor_set],
                    &[],
                );
                device.device.cmd_push_constants(
                    command_buffer,
                    pipeline.post.layout,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    std::slice::from_raw_parts((&post_frame as *const PostFrame).cast::<u8>(), size_of::<PostFrame>()),
                );
                for scissor in camera_scissors {
                    device.device.cmd_set_scissor(command_buffer, 0, &[scissor]);
                    device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
                }
                device.device.cmd_end_rendering(command_buffer);
            }
            if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    device.timestamp_pool,
                    query_base + 4,
                );
            }
            if let Some((shot, _)) = still {
                if let Some(stills) = self.stills.as_ref().filter(|_| last) {
                    stills.record_end(&device.device, command_buffer, stills.next());
                }
                device.device.end_command_buffer(command_buffer)?;
                let command_buffers = [command_buffer];
                let submit = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
                // The last submission's fence stands for all of them.
                device.device.queue_submit(device.queue, &submit, if last { self.in_flight } else { vk::Fence::null() })?;
                if last {
                    self.finish_picture(uniforms, body_selector, camera, run_meter, sample_gpu, steps);
                    self.drawn_share = view_rects.as_ref().map_or(1.0, |_| covered_share(&scissors_within(whole_scene), self.scene_extent));
                    if let Some(stills) = self.stills.as_mut() {
                        stills.drawn(stills.next(), shot, view_rects.is_none());
                    }
                    if view_rects.is_none() {
                        // What windows cover is fresh again: let every
                        // swapchain image have it.
                        self.stale_images.iter_mut().for_each(|stale| *stale = true);
                    }
                }
                return Ok(true);
            }
            if let Some(capture_buffer) = capture_buffer {
                let to_transfer = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .image(self.images[image_index as usize])
                    .subresource_range(range);
                device.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_transfer],
                );
                let copy = [vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: self.extent.width,
                        height: self.extent.height,
                        depth: 1,
                    })];
                device.device.cmd_copy_image_to_buffer(
                    command_buffer,
                    self.images[image_index as usize],
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    capture_buffer,
                    &copy,
                );
                let host_read = vk::BufferMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::HOST_READ)
                    .buffer(capture_buffer)
                    .size(vk::WHOLE_SIZE);
                device.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::HOST,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[host_read],
                    &[],
                );
                let to_present = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .dst_access_mask(vk::AccessFlags::empty())
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                    .image(self.images[image_index as usize])
                    .subresource_range(range);
                device.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_present],
                );
            } else {
                let to_present = vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(vk::AccessFlags::empty())
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                    .image(self.images[image_index as usize])
                    .subresource_range(range);
                device.device.cmd_pipeline_barrier(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_present],
                );
            }
            device.device.end_command_buffer(command_buffer)?;
            let wait_semaphores = [self.image_available];
            let wait_stages = [vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT];
            let signal_semaphores = [self.render_finished[image_index as usize]];
            let command_buffers = [command_buffer];
            let submit = [vk::SubmitInfo::default()
                .wait_semaphores(&wait_semaphores)
                .wait_dst_stage_mask(&wait_stages)
                .command_buffers(&command_buffers)
                .signal_semaphores(&signal_semaphores)];
            device
                .device
                .queue_submit(device.queue, &submit, self.in_flight)?;
            self.finish_picture(uniforms, body_selector, camera, run_meter, sample_gpu, 1);
            self.drawn_share = view_rects.as_ref().map_or(1.0, |_| covered_share(&scene_scissors, self.scene_extent));
            if let Some(stale) = self.stale_images.get_mut(image_index as usize) {
                *stale = false;
            }
            let presented = self.present(device, image_index, None)?;
            if capture_buffer.is_some() {
                match device
                    .device
                    .wait_for_fences(&[self.in_flight], true, 3_000_000_000)
                {
                    Ok(()) => {
                        if let Some(capture) = self.debug_capture.as_mut() {
                            capture.write_jpeg(&device.device, self.extent, self.scene_extent, uniforms, body_selector, self.viewport)?;
                        }
                        if self.debug_capture.as_ref().is_some_and(|capture| !capture.periodic && !capture.pending) {
                            if let Some(mut capture) = self.debug_capture.take() {
                                if let Some(scene) = capture.resume_scene.take() {
                                    capture.periodic = true;
                                    capture.set_scene(&scene);
                                    self.debug_capture = Some(capture);
                                } else {
                                    capture.destroy(&device.device);
                                }
                            }
                        }
                    }
                    Err(vk::Result::TIMEOUT) => {
                        eprintln!("earth-native: GPU fence timeout before debug readback; skipping screenshot");
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(presented)
        }
    }

    /// The picture is submitted: what its meter and timings need later.
    fn finish_picture(&mut self, uniforms: FrameUniforms, body_selector: f32, camera: &CameraSettings, metered: bool, timed: bool, steps: u32) {
        let moon = moon_meter(&uniforms, self.viewport, body_selector < 0.5);
        if let Some(hdr) = self.hdr.as_mut() {
            if metered {
                hdr.pending_preexposure = Some(camera.preexposure);
                hdr.pending_moon = moon;
                let distance = uniforms.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt() / SCENE_EARTH_RADIUS;
                hdr.pending_min_share = 0.02 - 0.019 * smoothstep(12.0, 30.0, distance);
            } else {
                hdr.pending_preexposure = None;
            }
        }
        self.query_clock = self.query_clock.wrapping_add(1);
        if timed {
            self.query_pending = steps;
        }
        // Whole or in part, the scene target now holds a complete frame.
        self.scene_complete = true;
    }

    /// One step of what shows this output's pixels: the monitor's depth where
    /// the swapchain can carry it.
    fn dither_step(&self) -> f32 {
        if self.depth >= 10 && self.format == DEEP_FORMAT { 1.0 / 1023.0 } else { 1.0 / 255.0 }
    }

    /// The next swapchain image, `ready` signalled once it may be drawn
    /// into. None: the compositor holds them all, skip this frame.
    ///
    /// The wait is short but not zero. With a timeout of 0 the driver only
    /// looks at the releases it has already read, and reads no new ones:
    /// images the compositor had long given back stayed "not ready", and
    /// frames were dropped for as long as nothing else made it look (a
    /// frozen wallpaper that went on counting frames).
    ///
    /// Recreating the swapchain on mere starvation was a leak: each rebuild
    /// allocated a fresh image set that the compositor keeps holding, so
    /// VRAM accumulated to ~9 GiB over a long session. Only a genuine
    /// surface change (OUT_OF_DATE) rebuilds now.
    unsafe fn acquire(&mut self, device: &DeviceState, ready: vk::Semaphore) -> RendererResult<Option<u32>> {
        match device.swapchain_loader.acquire_next_image(self.swapchain, ACQUIRE_TIMEOUT_NS, ready, vk::Fence::null()) {
            Ok((image_index, suboptimal)) => {
                self.needs_recreate |= suboptimal;
                Ok(Some(image_index))
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.needs_recreate = true;
                Ok(None)
            }
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Shows what `shot` sees, made from the stills around its moment (or
    /// from the last one, up to `past` seconds after it).
    fn show(&mut self, device: &DeviceState, pipeline: &Pipeline, shot: &Shot, past: f64) -> RendererResult<Shown> {
        let Some(stills) = self.stills.as_ref().filter(|stills| stills.extent == self.extent) else { return Ok(Shown::NoStill) };
        let Some(around) = stills.around(shot.at, past) else { return Ok(Shown::NoStill) };
        // What windows cover comes from a still drawn whole, for a swapchain
        // image that has not had it yet; what shows is always the two around.
        let under = if stills.is_whole(&around) { Some(around) } else { stills.whole() };
        let all_shows = !matches!(self.view, OutputView::Region(_));
        if (all_shows && !stills.is_whole(&around)) || (under.is_none() && self.stale_images.contains(&true)) {
            return Ok(Shown::NoStill);
        }
        unsafe {
            if self.shows.is_empty() {
                self.create_shows(device)?;
            }
            let index = self.show_clock as usize % self.shows.len();
            let ShowSlot { commands, acquired, done } = self.shows[index];
            match device.device.wait_for_fences(&[done], true, 0) {
                Ok(()) => {}
                // Every slot is still queued on the GPU: this frame is late
                // already, let it catch up.
                Err(vk::Result::TIMEOUT) => return Ok(Shown::Skipped),
                Err(error) => return Err(error.into()),
            }
            let timing = self.query_base.map(|base| base + SCENE_QUERIES * MAX_STILL_STEPS);
            if self.show_timed == Some(index) {
                let mut ticks = [0u64; 2];
                if let Some(timing) = timing {
                    if device.device.get_query_pool_results(device.timestamp_pool, timing, &mut ticks, vk::QueryResultFlags::TYPE_64).is_ok() {
                        self.last_show_ticks = ticks[1].saturating_sub(ticks[0]);
                    }
                }
                self.show_timed = None;
            }
            let Some(image_index) = self.acquire(device, acquired)? else { return Ok(Shown::Skipped) };
            let image = image_index as usize;
            device.device.reset_fences(&[done])?;
            device.device.reset_command_buffer(commands, vk::CommandBufferResetFlags::empty())?;
            device.device.begin_command_buffer(commands, &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            let timing = timing.filter(|_| self.show_timed.is_none() && self.show_clock % timestamp_sample_every() == 0);
            if let Some(timing) = timing {
                device.device.cmd_reset_query_pool(commands, device.timestamp_pool, timing, 2);
                device.device.cmd_write_timestamp(commands, vk::PipelineStageFlags::BOTTOM_OF_PIPE, device.timestamp_pool, timing);
                self.show_timed = Some(index);
            }
            // Under windows the image keeps what it last had there, once it
            // has had all of a fresh still.
            let all = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.extent };
            let showing = match &self.view {
                OutputView::Region(rects) => Some(view_scissors(rects, 0, self.extent, self.extent, all)),
                _ => None,
            };
            let part = showing.as_deref().filter(|_| !self.stale_images[image]);
            let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
            let access = vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ;
            let to_color = vk::ImageMemoryBarrier::default()
                .dst_access_mask(access)
                .old_layout(if part.is_some() { vk::ImageLayout::PRESENT_SRC_KHR } else { vk::ImageLayout::UNDEFINED })
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .image(self.images[image])
                .subresource_range(range);
            let attachments = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
            device.device.cmd_pipeline_barrier(commands, attachments, attachments, vk::DependencyFlags::empty(), &[], &[], &[to_color]);
            let attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(self.views[image])
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(if part.is_some() { vk::AttachmentLoadOp::LOAD } else { vk::AttachmentLoadOp::DONT_CARE })
                .store_op(vk::AttachmentStoreOp::STORE)];
            device.device.cmd_begin_rendering(commands, &vk::RenderingInfo::default()
                .render_area(all).layer_count(1).color_attachments(&attachment));
            let finish = between::Finish { encoded: !is_srgb_format(self.format), step: self.dither_step(), grain: self.still_grain };
            let seed = (self.show_clock % 4096) as f32;
            if let Some(stills) = self.stills.as_ref() {
                let draw = |around: &between::Around, scissors: &[vk::Rect2D]| stills.record_between(
                    &device.device, commands, &pipeline.between, shot, around, self.viewport, finish, seed, scissors);
                if let (None, Some(under)) = (part, under) {
                    draw(&under, &[all]);
                }
                if part.is_some() || under != Some(around) {
                    draw(&around, showing.as_deref().unwrap_or(std::slice::from_ref(&all)));
                }
            }
            device.device.cmd_end_rendering(commands);
            let to_present = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                .image(self.images[image])
                .subresource_range(range);
            device.device.cmd_pipeline_barrier(commands, attachments, vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(), &[], &[], &[to_present]);
            if let Some(timing) = timing {
                device.device.cmd_write_timestamp(commands, vk::PipelineStageFlags::BOTTOM_OF_PIPE, device.timestamp_pool, timing + 1);
            }
            device.device.end_command_buffer(commands)?;
            let (waits, stages, buffers, signals) = ([acquired], [attachments], [commands], [self.render_finished[image]]);
            device.device.queue_submit(device.queue, &[vk::SubmitInfo::default()
                .wait_semaphores(&waits)
                .wait_dst_stage_mask(&stages)
                .command_buffers(&buffers)
                .signal_semaphores(&signals)], done)?;
            self.show_clock = self.show_clock.wrapping_add(1);
            let changed = part.map(<[vk::Rect2D]>::to_vec);
            if changed.is_none() {
                self.stale_images[image] = false;
            }
            Ok(if self.present(device, image_index, changed.as_deref())? { Shown::Yes } else { Shown::Skipped })
        }
    }

    unsafe fn create_shows(&mut self, device: &DeviceState) -> RendererResult<()> {
        let commands = device.device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
            .command_pool(device.command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(SHOW_SLOTS))?;
        // Stored at once, so whatever an error leaves is released with them.
        self.shows = commands.into_iter()
            .map(|commands| ShowSlot { commands, acquired: vk::Semaphore::null(), done: vk::Fence::null() }).collect();
        let made = self.shows.iter_mut().try_for_each(|slot| -> Result<(), vk::Result> {
            slot.acquired = device.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?;
            slot.done = device.device.create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None)?;
            Ok(())
        });
        if let Err(error) = made {
            self.destroy_shows(&device.device, device.command_pool);
            self.shows.clear();
            return Err(error.into());
        }
        Ok(())
    }

    unsafe fn destroy_shows(&self, device: &Device, command_pool: vk::CommandPool) {
        for slot in &self.shows {
            device.destroy_semaphore(slot.acquired, None);
            device.destroy_fence(slot.done, None);
            device.free_command_buffers(command_pool, &[slot.commands]);
        }
    }

    /// Hands image `image_index` to the compositor once `render_finished`
    /// signals; `changed`: only these parts of it differ from the last one.
    unsafe fn present(&mut self, device: &DeviceState, image_index: u32, changed: Option<&[vk::Rect2D]>) -> RendererResult<bool> {
        let (waits, swapchains, images) = ([self.render_finished[image_index as usize]], [self.swapchain], [image_index]);
        let rects: Vec<vk::RectLayerKHR> = changed.unwrap_or_default().iter()
            .map(|rect| vk::RectLayerKHR { offset: rect.offset, extent: rect.extent, layer: 0 }).collect();
        let regions = [vk::PresentRegionKHR::default().rectangles(&rects)];
        let mut regions = vk::PresentRegionsKHR::default().regions(&regions);
        let mut present = vk::PresentInfoKHR::default().wait_semaphores(&waits).swapchains(&swapchains).image_indices(&images);
        if device.incremental_present && !rects.is_empty() {
            present = present.push_next(&mut regions);
        }
        // ash reports SUBOPTIMAL_KHR as `Ok(true)`, never as an error.
        match device.swapchain_loader.queue_present(device.queue, &present) {
            Ok(suboptimal) => {
                self.needs_recreate |= suboptimal;
                Ok(true)
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.needs_recreate = true;
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Where the next still samples the scene: up to half a pixel of the
    /// scene's raster aside, in the output's pixels.
    fn next_aside(&mut self) -> [f64; 2] {
        self.still_clock = self.still_clock.wrapping_add(1);
        let [x, y] = between::aside(self.still_clock);
        let step = |output: u32, scene: u32| f64::from(output) / f64::from(scene.max(1));
        [x * step(self.extent.width, self.scene_extent.width), y * step(self.extent.height, self.scene_extent.height)]
    }

    /// The part of the output the body and its air can be in; `area` is the
    /// part of the canvas the output shows.
    /// This frame's blocks of set 3: the drawn body's, then each globe's.
    fn write_bodies(&self, maps: &PinnedPlanetTextures, uniforms: &FrameUniforms) {
        let points = &uniforms.body_points[..(uniforms.body_point_count as usize).min(MAX_BODY_POINTS)];
        // Which maps are resident only the renderer knows.
        let looks = |body: Option<crate::body::Body>, mut look: DrawnBody| {
            let (albedo, relief) = body.map_or((false, false), |body| maps.has_maps(body));
            look.look[0] = f32::from(u8::from(albedo));
            look.look[3] = f32::from(u8::from(relief));
            look
        };
        let Some((first, others)) = self.bodies.split_first() else { return };
        first.write(points, looks(maps.bound[0], uniforms.drawn_body), 1.0);
        for ((block, globe), bound) in others.iter().zip(&uniforms.globes).zip(&maps.bound[1..]) {
            if globe.body().is_some() {
                block.write(points, looks(*bound, globe.look), globe.units);
            }
        }
    }

    /// This frame's draws of the globes beside the drawn body, the farther
    /// first.
    fn globe_draws(&self, device: &DeviceState, uniforms: &FrameUniforms, area: LogicalRect, camera: &CameraSettings) -> Vec<GlobeDraw> {
        let Some(texture) = device.star_texture.as_ref() else { return Vec::new() };
        let mut globes: Vec<(usize, &Globe)> = uniforms.globes.iter().enumerate().filter(|(_, globe)| globe.body().is_some()).collect();
        let distance = |globe: &Globe| globe.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt() / globe.units.max(1.0e-12);
        globes.sort_by(|(_, a), (_, b)| distance(b).total_cmp(&distance(a)));
        globes.into_iter().filter_map(|(slot, globe)| {
            let seen = FrameUniforms {
                camera_position: globe.camera_position,
                camera_distance: globe.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt(),
                sun_direction: globe.sun_direction,
                sun_distance_earth_radii: globe.sun_distance_earth_radii,
                moon_world_to_body: globe.world_to_fixed,
                live_cloud_unreal: false,
                ..*uniforms
            };
            let scissor = self.earth_scissor(seen, area, globe.id)?;
            let mut frame = ShaderFrame::from_uniforms(seen, area, globe.id);
            scale_scene_coordinates(&mut frame, self.extent, self.scene_extent);
            frame.camera_position_distance[3] = camera.preexposure;
            Some(GlobeDraw {
                in_front: globe.in_front,
                scissor: scaled_render_scissor(scissor, self.extent, self.scene_extent),
                frame,
                maps: texture.planets.globe_sets[slot],
                bodies: self.bodies.get(1 + slot)?.descriptor_set,
            })
        }).collect()
    }

    fn earth_scissor(&self, uniforms: FrameUniforms, area: LogicalRect, body_selector: f32) -> Option<vk::Rect2D> {
        // Saturn's ring extends beyond two equatorial radii.
        // the scissor is normally sized for. Use a ring-sized radius so the
        // ring isn't cut off at a square box around the planet.
        let scissor_radius = if (body_selector - 4.0).abs() < 0.01 {
            REFERENCE_RING_RADIUS
        } else if body_selector < 0.5 {
            // Standalone Unreal aurora tops out at 321 km (vs 400 km airglow in Live).
            let top_km = if uniforms.live_cloud_unreal { 325.0 } else { 400.0 };
            SCENE_EARTH_RADIUS * (1.0 + top_km / 6378.137)
        } else {
            // A haze around the drawn body (Pluto's, to ~350 km) shows past
            // the limb, most of all backlit.
            let haze_top = crate::body::Body::from_index(body_selector.round() as usize).map_or(0.0, |b| b.haze()[2]);
            REFERENCE_GLOW_RADIUS.max(SCENE_EARTH_RADIUS * (1.0 + haze_top))
        };
        // The globe's own box on screen, wherever the camera looks: from
        // beside the Moon the Earth is off-centre (the box was once centred
        // on the projection centre, sized by distance alone).
        let [left, right, top, bottom] = projected_sphere_rect(&uniforms, [0.0; 3], scissor_radius)?;
        let local_left = ((left - area.x) / area.width * self.extent.width as f32)
            .floor()
            .clamp(0.0, self.extent.width as f32) as u32;
        let local_right = ((right - area.x) / area.width
            * self.extent.width as f32)
            .ceil()
            .clamp(0.0, self.extent.width as f32) as u32;
        let local_top = ((top - area.y) / area.height * self.extent.height as f32)
            .floor()
            .clamp(0.0, self.extent.height as f32) as u32;
        let local_bottom = ((bottom - area.y) / area.height
            * self.extent.height as f32)
            .ceil()
            .clamp(0.0, self.extent.height as f32) as u32;
        (local_left < local_right && local_top < local_bottom).then_some(vk::Rect2D {
            offset: vk::Offset2D {
                x: local_left as i32,
                y: local_top as i32,
            },
            extent: vk::Extent2D {
                width: local_right - local_left,
                height: local_bottom - local_top,
            },
        })
    }
}

/// One globe beside the drawn body, ready to record (`OutputTarget::globe_draws`).
struct GlobeDraw {
    /// Over the drawn body, not behind it.
    in_front: bool,
    scissor: vk::Rect2D,
    frame: ShaderFrame,
    maps: vk::DescriptorSet,
    bodies: vk::DescriptorSet,
}

/// Records the globes in front of the drawn body, or those behind it.
unsafe fn record_globes(
    device: &Device,
    pipeline: &Pipeline,
    command_buffer: vk::CommandBuffer,
    globes: &[GlobeDraw],
    in_front: bool,
    scissors: &dyn Fn(vk::Rect2D) -> Vec<vk::Rect2D>,
) {
    for globe in globes.iter().filter(|globe| globe.in_front == in_front) {
        for (set, bound) in [(0, globe.maps), (3, globe.bodies)] {
            device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.layout, set, &[bound], &[]);
        }
        let bytes = std::slice::from_raw_parts((&globe.frame as *const ShaderFrame).cast::<u8>(), size_of::<ShaderFrame>());
        device.cmd_push_constants(command_buffer, pipeline.layout, vk::ShaderStageFlags::FRAGMENT, 0, bytes);
        device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.earth_procedural);
        for rect in scissors(globe.scissor) {
            device.cmd_set_scissor(command_buffer, 0, &[rect]);
            device.cmd_draw(command_buffer, 3, 1, 0, 0);
        }
    }
}

/// Ticks per stage (cloud pre-pass, stars, Earth, camera) of a picture's
/// submissions, each timed at its top and after every stage.
fn stage_ticks(queries: &[u64]) -> [u64; 4] {
    let mut stages = [0; 4];
    for submission in queries.chunks_exact(SCENE_QUERIES as usize) {
        if submission.is_sorted() {
            stages.iter_mut().enumerate().for_each(|(i, stage)| *stage += submission[i + 1] - submission[i]);
        }
    }
    stages
}

/// Strip `index` of `count` across the scene raster, top to bottom.
fn scene_strip(extent: vk::Extent2D, index: u32, count: u32) -> vk::Rect2D {
    let row = |i: u32| (u64::from(extent.height) * u64::from(i) / u64::from(count.max(1))) as u32;
    vk::Rect2D {
        offset: vk::Offset2D { x: 0, y: row(index) as i32 },
        extent: vk::Extent2D { width: extent.width, height: row(index + 1) - row(index) },
    }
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

/// How much of the raster `rects` (apart from each other) cover.
fn covered_share(rects: &[vk::Rect2D], raster: vk::Extent2D) -> f32 {
    let area: f64 = rects.iter().map(|rect| f64::from(rect.extent.width) * f64::from(rect.extent.height)).sum();
    (area / (f64::from(raster.width.max(1)) * f64::from(raster.height.max(1)))) as f32
}

/// The swapchain of a 10-bit desktop: its dark gradients need no dither of a
/// visible size.
const DEEP_FORMAT: vk::Format = vk::Format::A2B10G10R10_UNORM_PACK32;

/// The attachment encodes linear light by itself.
fn is_srgb_format(format: vk::Format) -> bool {
    matches!(format, vk::Format::B8G8R8A8_SRGB | vk::Format::R8G8B8A8_SRGB | vk::Format::A8B8G8R8_SRGB_PACK32)
}

/// True when the opaque Earth sphere strictly covers every pixel of `viewport`
/// and the Moon cannot sit in front of the Earth (allows skipping both star passes).
fn earth_covers_viewport(uniforms: &FrameUniforms, viewport: LogicalRect) -> bool {
    let cam = uniforms.camera_position;
    let cam_r2 = cam[0] * cam[0] + cam[1] * cam[1] + cam[2] * cam[2];
    let r = SCENE_EARTH_RADIUS - 0.004;
    if cam_r2 <= r * r {
        return false;
    }
    let (moon_centre, moon_radius) = moon_scene_sphere(uniforms);
    let moon_dist = ((moon_centre[0] - cam[0]).powi(2)
        + (moon_centre[1] - cam[1]).powi(2)
        + (moon_centre[2] - cam[2]).powi(2))
        .sqrt();
    if moon_dist - moon_radius < cam_r2.sqrt() + SCENE_EARTH_RADIUS {
        return false;
    }
    let c = cam_r2 - r * r;
    let cw = uniforms.canvas.width.max(1.0);
    let ch = uniforms.canvas.height.max(1.0);
    for (fx, fy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.0), (0.5, 1.0), (0.0, 0.5), (1.0, 0.5)] {
        let gx = viewport.x + fx * viewport.width;
        let gy = viewport.y + fy * viewport.height;
        let ndc_x = 2.0 * (gx - uniforms.focus_x) / cw;
        let ndc_y = 2.0 * (uniforms.focus_y - gy) / ch;
        let rx = ndc_x * uniforms.tan_half_fov_x;
        let ry = ndc_y * uniforms.tan_half_fov_y;
        let ray = [
            uniforms.forward[0] + uniforms.right[0] * rx + uniforms.up[0] * ry,
            uniforms.forward[1] + uniforms.right[1] * rx + uniforms.up[1] * ry,
            uniforms.forward[2] + uniforms.right[2] * rx + uniforms.up[2] * ry,
        ];
        let len = (ray[0] * ray[0] + ray[1] * ray[1] + ray[2] * ray[2]).sqrt().max(1.0e-9);
        let b = (cam[0] * ray[0] + cam[1] * ray[1] + cam[2] * ray[2]) / len;
        if b >= 0.0 || b * b - c <= 0.0 {
            return false;
        }
    }
    true
}

fn union_scissor(rects: &[vk::Rect2D]) -> Option<vk::Rect2D> {
    let mut it = rects.iter().filter(|r| r.extent.width > 0 && r.extent.height > 0);
    let first = it.next()?;
    let mut x0 = first.offset.x;
    let mut y0 = first.offset.y;
    let mut x1 = x0 + first.extent.width as i32;
    let mut y1 = y0 + first.extent.height as i32;
    for r in it {
        x0 = x0.min(r.offset.x);
        y0 = y0.min(r.offset.y);
        x1 = x1.max(r.offset.x + r.extent.width as i32);
        y1 = y1.max(r.offset.y + r.extent.height as i32);
    }
    (x1 > x0 && y1 > y0).then_some(vk::Rect2D {
        offset: vk::Offset2D { x: x0, y: y0 },
        extent: vk::Extent2D { width: (x1 - x0) as u32, height: (y1 - y0) as u32 },
    })
}

impl OutputTarget {

    unsafe fn destroy_swapchain_resources(
        &self,
        device: &Device,
        command_pool: vk::CommandPool,
        swapchain_loader: &ash::khr::swapchain::Device,
    ) {
        if let Some(capture) = self.debug_capture.as_ref() {
            capture.destroy(device);
        }
        if let Some(hdr) = self.hdr.as_ref() {
            hdr.destroy(device);
        }
        if let Some(cloud) = self.cloud.as_ref() {
            cloud.destroy(device);
        }
        for bodies in &self.bodies {
            bodies.destroy(device);
        }
        if let Some(stills) = self.stills.as_ref() {
            stills.destroy(device);
        }
        if !self.still_commands.is_empty() {
            device.free_command_buffers(command_pool, &self.still_commands);
        }
        self.destroy_shows(device, command_pool);
        device.destroy_fence(self.in_flight, None);
        device.destroy_semaphore(self.image_available, None);
        for semaphore in &self.render_finished {
            device.destroy_semaphore(*semaphore, None);
        }
        if !self.command_buffers.is_empty() {
            device.free_command_buffers(command_pool, &self.command_buffers);
        }
        for view in &self.views {
            device.destroy_image_view(*view, None);
        }
        swapchain_loader.destroy_swapchain(self.swapchain, None);
    }

    unsafe fn destroy(
        self,
        device: &Device,
        command_pool: vk::CommandPool,
        swapchain_loader: &ash::khr::swapchain::Device,
    ) {
        self.destroy_swapchain_resources(device, command_pool, swapchain_loader);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twilight_to_night_key_cannot_jump_the_continuous_exposure() {
        let start = Instant::now();
        let dusk = post::MeterReading { log2_luminance: -10.0, coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        let night = post::MeterReading { log2_luminance: -23.0, coverage: 1.0, sunlit: 0.0, band_log2: None, ..Default::default() };
        let mut exposure = ExposureController::new();
        for frame in 0..10 {
            exposure.update(Some(dusk), None, false, start + Duration::from_millis(frame * 50));
        }
        let before = exposure.ev;
        for frame in 10..50 {
            let previous = exposure.ev;
            exposure.update(Some(night), None, false, start + Duration::from_millis(frame * 50));
            assert!(exposure.ev - previous <= 0.02501, "night cut: {previous} -> {}", exposure.ev);
        }
        assert!(exposure.ev > before + 0.9, "camera should still open toward night");
        exposure.cut();
        for frame in 50..62 {
            exposure.update(Some(night), None, false, start + Duration::from_millis(frame * 50));
        }
        assert!((exposure.ev - ExposureController::target_for(night.log2_luminance, 0.0, 0.0)).abs() < 0.01,
            "explicit cuts should still settle immediately");
    }

    #[test]
    fn alternating_twilight_meter_classes_cannot_close_exposure_in_a_step() {
        let start = Instant::now();
        let dusk = post::MeterReading { log2_luminance: -10.0, coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        let night = post::MeterReading { log2_luminance: -23.0, coverage: 1.0, sunlit: 0.0, band_log2: None, ..Default::default() };
        let mut exposure = ExposureController::new();
        exposure.ev = 9.0;
        exposure.snap_frames = 0;
        exposure.cut_settle_seconds = 0.0;
        exposure.last_update = Some(start);
        for frame in 1..100 {
            let previous = exposure.ev;
            exposure.update(Some(if frame % 2 == 0 { night } else { dusk }), None, false,
                start + Duration::from_millis(frame * 50));
            assert!((exposure.ev - previous).abs() <= 0.02501, "{previous} -> {}", exposure.ev);
        }
        // A genuinely daylit subject must retain the fast protection.
        let day = post::MeterReading { log2_luminance: ExposureController::DAY_LUMINANCE_LOG2,
            coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        exposure.update(Some(day), None, false, start + Duration::from_millis(5000));
        assert!(exposure.ev <= 1.5, "daylight protection: {}", exposure.ev);
    }

    #[test]
    fn a_city_filled_night_frame_is_exposed_for_its_lights() {
        // The night offset darkens moonlit land, not a frame of city light.
        let key = -19.0;
        let moonlit = ExposureController::target_for(key, 0.0, 0.0);
        let city = ExposureController::target_for(key, 0.0, 1.0);
        assert!((city - moonlit - 1.6).abs() < 0.01, "{moonlit} {city}");
        // The night series follows a bright night key below EV 16, never above.
        let mut exposure = ExposureController::new();
        let bright = post::MeterReading { log2_luminance: -16.0, coverage: 1.0, night_log2: Some(-16.0), night_city: 1.0, city: 1.0, ..Default::default() };
        exposure.update(Some(bright), None, false, Instant::now());
        assert!(exposure.night_ev < ExposureController::NIGHT_SERIES_EV - 1.0, "{}", exposure.night_ev);
        let dark = post::MeterReading { log2_luminance: -24.0, coverage: 1.0, night_log2: Some(-24.0), ..Default::default() };
        let mut exposure = ExposureController::new();
        exposure.update(Some(dark), None, false, Instant::now());
        assert_eq!(exposure.night_ev, ExposureController::NIGHT_SERIES_EV);
        // The lane carries the night side's gain over the camera, signed by the
        // weather flag: the night series over the camera, held 1.5 stops back
        // past it, times the night-side scale (none for a city-keyed series).
        for (flag, ev, pre) in [(0.0, 16.0, 1.0), (1.0, 16.0, 65536.0), (1.0, 12.5, 4096.0), (0.0, 1.0, 1.0e5),
                                (1.0, 16.0, 2f32.powf(16.5)), (1.0, 16.0, 2f32.powf(19.0))] {
            let lane = night_lane(flag, ev, pre);
            assert_eq!(lane > 0.0, flag > 0.5);
            let ratio = 2f32.powf(ev) / pre;
            let expected = ratio.max(1.0) * (NIGHT_HOLD * ratio).min(1.0) * night_side_scale(ev);
            assert!((lane.abs() / expected - 1.0).abs() < 1.0e-5);
        }
        assert_eq!(night_side_scale(16.0), NIGHT_SIDE_SCALE);
        assert_eq!(night_side_scale(13.7), 1.0);
        // A moonlit night series at the camera's own exposure: half a stop under it.
        assert!((night_lane(1.0, 16.0, 2f32.powf(16.0)) - NIGHT_SIDE_SCALE).abs() < 1.0e-6);
        // A moonless frame at EV 19: held half a stop past the series, then the scale.
        let held = night_lane(1.0, 16.0, 2f32.powf(19.0));
        assert!((held / (NIGHT_HOLD / 8.0 * NIGHT_SIDE_SCALE) - 1.0).abs() < 1.0e-5);
        // A moonlit frame at EV 16.3 is not held.
        assert!((night_lane(1.0, 16.0, 2f32.powf(16.3)) - NIGHT_SIDE_SCALE).abs() < 1.0e-6);
        // The aurora's lane brings it back to the old night gain, moonlit or moonless.
        for pre in [2f32.powf(16.3), 2f32.powf(18.5), 2f32.powf(19.0), 2f32.powf(13.7)] {
            for ev in [16.0f32, 13.7] {
                let ratio = 2f32.powf(ev) / pre;
                let old = ratio.max(1.0) * (2.8 * ratio).min(1.0);
                let aurora = night_lane(1.0, ev, pre) * aurora_night_compensation(ev, pre);
                assert!((aurora / old - 1.0).abs() < 1.0e-5, "{ev} {pre}");
            }
        }
    }

    #[test]
    fn the_sunrise_window_lets_go_only_past_a_margin() {
        // Camera 0.22 Earth radii up, looking at the Sun 10.5 degrees over
        // the limb: just outside the window, inside its hysteresis margin.
        let r = f64::from(SCENE_EARTH_RADIUS);
        let dip = (r / 1.0).acos().to_degrees();
        let elevation = (10.5 - dip).to_radians();
        let sun = [elevation.cos() as f32, 0.0, elevation.sin() as f32];
        let uniforms = FrameUniforms { camera_position: [0.0, 0.0, 1.0], forward: sun, sun_direction: sun,
            tan_half_fov_x: 0.6, ..FrameUniforms::default() };
        assert!(!sunrise_in_view(&uniforms));
        assert!(sunrise_in_view_within(&uniforms, 0.12, 1.5));
        let higher = (12.5 - dip).to_radians();
        let sun = [higher.cos() as f32, 0.0, higher.sin() as f32];
        let gone = FrameUniforms { forward: sun, sun_direction: sun, ..uniforms };
        assert!(!sunrise_in_view_within(&gone, 0.12, 1.5));
    }

    #[test]
    fn sunrise_band_keeps_fast_protection_even_above_the_twilight_threshold() {
        let start = Instant::now();
        let sunrise = post::MeterReading { log2_luminance: -23.0, coverage: 1.0,
            sunlit: 0.0, band_log2: Some(-6.0), ..Default::default() };
        let mut exposure = ExposureController::new();
        exposure.ev = 12.0;
        exposure.snap_frames = 0;
        exposure.cut_settle_seconds = 0.0;
        exposure.last_update = Some(start);
        exposure.update(Some(sunrise), None, true, start + Duration::from_millis(50));
        assert!(exposure.target_ev > ExposureController::TWILIGHT_MIN_EV);
        assert!(exposure.ev <= exposure.target_ev + ExposureController::MAX_OVEREXPOSURE_STOPS);
    }

    #[test]
    fn steering_the_camera_adapts_at_full_speed() {
        let start = Instant::now();
        let day = post::MeterReading { log2_luminance: ExposureController::DAY_LUMINANCE_LOG2,
            coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        let dusk = post::MeterReading { log2_luminance: -10.0, coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        let night = post::MeterReading { log2_luminance: -23.0, coverage: 1.0, sunlit: 0.0, band_log2: None, ..Default::default() };
        let settle = |reading, ms: &mut u64, exposure: &mut ExposureController| {
            for _ in 0..300 {
                exposure.update(Some(reading), None, false, start + Duration::from_millis(*ms));
                *ms += 33;
            }
        };
        // Drag from the day side onto the night side: the steering input
        // lasts half a second; the exposure is close by three seconds.
        let (mut exposure, mut ms) = (ExposureController::new(), 0);
        settle(day, &mut ms, &mut exposure);
        for frame in 0..91 {
            if frame < 15 {
                exposure.steer();
            }
            exposure.update(Some(night), None, false, start + Duration::from_millis(ms));
            ms += 33;
        }
        let night_ev = ExposureController::target_for(night.log2_luminance, night.sunlit, 0.0);
        assert!(night_ev - exposure.ev < 1.0, "pan to night stuck at {}", exposure.ev);
        // Drag from the night side onto dusk-lit ground: highlight
        // protection holds, never more than its 1.5 stops over.
        settle(night, &mut ms, &mut exposure);
        exposure.steer();
        exposure.update(Some(dusk), None, false, start + Duration::from_millis(ms));
        let dusk_ev = ExposureController::target_for(dusk.log2_luminance, dusk.sunlit, 0.0);
        assert!(exposure.ev <= dusk_ev + ExposureController::MAX_OVEREXPOSURE_STOPS + 1.0e-4,
            "pan to dusk left {} over {dusk_ev}", exposure.ev);
    }

    #[test]
    fn delayed_twilight_meter_can_close_quickly_after_a_camera_cut() {
        let start = Instant::now();
        let dusk = post::MeterReading { log2_luminance: -10.0, coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        let night = post::MeterReading { log2_luminance: -23.0, coverage: 1.0, sunlit: 0.0, band_log2: None, ..Default::default() };
        let mut exposure = ExposureController::new();
        exposure.cut();
        // The last snap reading belongs to the night class; the next
        // delayed reading correctly describes twilight. Do not spend tens
        // of seconds closing an overexposed new view at the shot's slew rate.
        for frame in 0..8 {
            exposure.update(Some(night), None, false, start + Duration::from_millis(frame * 50));
        }
        assert!(exposure.ev > 15.0);
        exposure.update(Some(dusk), None, false, start + Duration::from_millis(400));
        assert!(exposure.ev < 6.0, "cut stranded at {}", exposure.ev);
    }

    #[test]
    fn dusk_compensation_fades_with_the_sunlit_weight() {
        // A dusk key ten stops under the day key: the target moves by a
        // small step for a small change in how sunlit the key is, never by
        // the whole difference between half and full compensation.
        let dusk = ExposureController::DAY_LUMINANCE_LOG2 - 10.0;
        let half = ExposureController::target_for(dusk, 1.0, 0.0);
        let full = ExposureController::target_for(dusk, 0.0, 0.0);
        assert!(full - half > 3.0, "half {half:.2} full {full:.2}");
        let nearly = ExposureController::target_for(dusk, 0.95, 0.0);
        assert!((nearly - half).abs() < 0.3, "sunlit 0.95: {nearly:.2} against {half:.2}");
    }

    #[test]
    fn exposure_adapts_to_light_fast_and_to_dark_slowly() {
        let start = Instant::now();
        let mut exposure = ExposureController::new();
        exposure.snap_frames = 0;
        exposure.ev = 17.0;
        // Panning from the night sky back to the daylit Earth (no cut):
        // at most 1.5 stops over on the first frame, within 0.1 stop by 0.4 s.
        let day = post::MeterReading { log2_luminance: ExposureController::DAY_LUMINANCE_LOG2, coverage: 1.0, sunlit: 1.0, band_log2: None, ..Default::default() };
        exposure.update(Some(day), None, false, start);
        exposure.update(Some(day), None, false, start + Duration::from_millis(33));
        assert!(exposure.ev <= 1.5, "first frames {:.2} EV over", exposure.ev);
        exposure.update(Some(day), None, false, start + Duration::from_millis(400));
        assert!(exposure.ev < 0.1, "{:.2}", exposure.ev);
        // Back to the night: still the slow ~0.9 s easing.
        let night = post::MeterReading { log2_luminance: -21.4, coverage: 1.0, sunlit: 0.0, band_log2: None, ..Default::default() };
        exposure.update(Some(night), None, false, start + Duration::from_millis(433));
        exposure.update(Some(night), None, false, start + Duration::from_millis(533));
        assert!(exposure.ev < 3.0, "{:.2}", exposure.ev);
    }

    #[test]
    fn sky_gate_follows_the_sun_at_the_camera_nadir() {
        // Baseline scene vectors (renders/shared/baseline-main, camera and Sun
        // in scene space after the Earth's Y mirror): daylit day and clouds
        // views close the gate, the night and aurora views keep the sky.
        let mirror = |s: [f32; 3]| [s[0], -s[1], s[2]];
        let day = sky_daylight_gate(
            [0.614_438_5, -0.446_415_75, 0.338_145_76],
            mirror([0.999_488_2, 0.031_886_2, 0.002_556_6]),
        );
        let night = sky_daylight_gate(
            [0.634_437_5, -0.055_506_09, 0.534_389_8],
            mirror([-0.957_339, -0.288_912, 0.005_716]),
        );
        let sunrise = sky_daylight_gate(
            [0.390_613, -0.676_561, 0.284_343],
            mirror([0.649_665, -0.760_212, 0.003_539]),
        );
        assert_eq!(day, 0.0);
        assert_eq!(night, 1.0);
        assert!(sunrise > 0.5 && sunrise < 1.0, "{sunrise}");
    }

    #[test]
    fn moon_basis_undoes_the_scene_longitude_mirror() {
        let uniforms = FrameUniforms::default();
        let earth = ShaderFrame::from_uniforms(uniforms, LogicalRect::default(), 0.0);
        assert_eq!(&earth.moon_body_x[..3], &[1.0, 0.0, 0.0]);
        assert_eq!(&earth.moon_body_y[..3], &[0.0, -1.0, 0.0]);
        // The planets share the mirrored scene (2026-11-08: unmirrored, they
        // were drawn east-west reversed).
        let planet = ShaderFrame::from_uniforms(uniforms, LogicalRect::default(), 1.0);
        assert_eq!(&planet.moon_body_y[..3], &[0.0, -1.0, 0.0]);
    }

    #[test]
    fn solar_parallax_uses_selected_body_kilometres() {
        let uniforms = FrameUniforms { camera_position: [0.0, 4.0, 0.0], ..FrameUniforms::default() };
        for body in crate::body::Body::all().take(crate::body::Body::PLANETARY) {
            let frame = ShaderFrame::from_uniforms(uniforms, LogicalRect::default(), body.id());
            let camera_km = 4.0 / SCENE_EARTH_RADIUS as f64 * body.equatorial_radius_km();
            let sun_km = uniforms.sun_distance_earth_radii as f64 * crate::astronomy::EARTH_EQUATORIAL_RADIUS_KM;
            let expected = -camera_km / sun_km.hypot(camera_km);
            assert!((frame.celestial_sun_view[1] as f64 - expected).abs() < 1.0e-7);
        }
    }

    #[test]
    fn calibrated_5_5x_projection_matches_the_main_capture_scale() {
        let canvas_width = 4520.0_f32;
        let canvas_height = 2560.0_f32;
        let tan_half_fov_y = (25.0_f32.to_radians()).tan() / (16.0 / 9.0);
        let tan_half_fov_x = tan_half_fov_y * (canvas_width / canvas_height);

        let (surface_x, surface_y) = projected_sphere_half_ndc(
            5.5,
            REFERENCE_SURFACE_RADIUS,
            tan_half_fov_x,
            tan_half_fov_y,
        )
        .expect("the reference surface remains outside the camera");
        let (_, atmosphere_y) = projected_sphere_half_ndc(
            5.5,
            REFERENCE_ATMOSPHERE_RADIUS,
            tan_half_fov_x,
            tan_half_fov_y,
        )
        .expect("the reference atmosphere remains outside the camera");

        assert!((canvas_width * surface_x - 1398.26).abs() < 1.0);
        assert!((canvas_height * surface_y - 1398.26).abs() < 1.0);
        assert!((atmosphere_y / surface_y - 1.016).abs() < 0.001);
    }

    #[test]
    fn slot_allocator_is_deterministic_and_keeps_pending_slots_reserved() {
        let first = TileKey::new(1, 0, 0, 0);
        let second = TileKey::new(1, 0, 1, 0);
        let third = TileKey::new(1, 0, 2, 0);
        let mut allocator = VtSlotAllocator::new(2).unwrap();
        let a = allocator.request(first).unwrap();
        assert_eq!(a.slot, 0);
        assert!(allocator.request(first).is_none());
        assert!(allocator.mark_resident(a.slot, first));
        let b = allocator.request(second).unwrap();
        assert_eq!(b.slot, 1);
        assert!(allocator.mark_resident(b.slot, second));
        let c = allocator.request(third).unwrap();
        assert_eq!(c.slot, 0);
        assert_eq!(c.evicted, Some(first));
        assert!(matches!(allocator.slots[0], VtSlotState::Pending(key) if key == third));
        let retry = allocator.request(first).unwrap();
        assert_eq!(retry.slot, 1);
        assert_eq!(retry.evicted, Some(second));
        assert!(matches!(allocator.slots[0], VtSlotState::Pending(key) if key == third));
        assert!(allocator.mark_resident(c.slot, third));
    }

    #[test]
    fn slot_allocator_evicts_tiles_that_left_the_view() {
        let coarse = TileKey::new(1, 5, 0, 0);
        let fine = TileKey::new(1, 0, 7, 3);
        let next = TileKey::new(1, 0, 8, 3);
        let mut allocator = VtSlotAllocator::new(2).unwrap();
        let a = allocator.request(coarse).unwrap();
        assert!(allocator.holds(coarse));
        assert!(allocator.mark_resident(a.slot, coarse));
        let b = allocator.request(fine).unwrap();
        assert!(allocator.mark_resident(b.slot, fine));
        // The coarse tile was uploaded first but is still on screen.
        allocator.touch_visible(&[coarse].into_iter().collect());
        let c = allocator.request(next).unwrap();
        assert_eq!(c.evicted, Some(fine));
        assert!(allocator.holds(coarse));
        assert!(allocator.holds(next));
        assert!(!allocator.holds(fine));
    }

    #[test]
    fn body_residency_experiment_defaults_off() {
        use std::ffi::OsString;
        assert!(!Renderer::body_residency_flag(None));
        assert!(!Renderer::body_residency_flag(Some(OsString::from("0"))));
        assert!(!Renderer::body_residency_flag(Some(OsString::from(""))));
        assert!(Renderer::body_residency_flag(Some(OsString::from("1"))));
        assert!(Renderer::body_residency_flag(Some(OsString::from("true"))));
        assert!(Renderer::body_residency_flag(Some(OsString::from("TRUE"))));
    }

    #[test]
    fn moon_albedo_is_earth_only_for_residency_eviction() {
        // EXP-001 evicts the Moon albedo off-Earth; the star shader must keep
        // gating its only sample on `body == 0`.
        let stars = include_str!("../shaders/stars_textured.frag");
        assert!(stars.contains("bool moon_shown = body == 0 && moon.coverage > 0.0"));
        assert!(stars.contains("if (moon_shown) {"));
        assert!(stars.contains("textureGrad(moon_albedo, moon_uv, moon_dx, moon_dy)"));
        assert!(stars.contains("textureGrad(moon_relief, moon_uv, moon_dx, moon_dy)"));
    }

    #[test]
    fn star_panorama_sampling_folds_antimeridian_gradients() {
        // fract() wraps the panorama value but not its screen derivative;
        // implicit LOD would collapse to the coarsest mip in a sky strip.
        let stars = include_str!("../shaders/stars_textured.frag");
        assert!(stars.contains("textureGrad(star_panorama, panorama_uv + erosion * vec2(1.0, 1.0), panorama_dx, panorama_dy)"));
        assert!(!stars.contains("texture(star_panorama,"));
    }

    #[test]
    fn planet_sampling_folds_antimeridian_gradients() {
        // atan's branch cut spikes implicit derivatives at the wraparound;
        // every equirect body sampler must use wrap-folded explicit gradients.
        let earth = include_str!("../shaders/earth.frag");
        assert!(
            earth.contains("textureGrad(planet_texture, uv, planet_dx, planet_dy)"),
            "planet_texture must sample with folded gradients"
        );
        assert!(
            !earth.contains("texture(planet_texture,"),
            "planet_texture must not use implicit LOD across the cut"
        );
        // The rings pick their level from the pixel's width across them.
        assert!(!earth.contains("texture(saturn_ring_texture,"));
        assert!(!include_str!("../shaders/bodies.glsl").contains("texture(ring,"));
    }

    #[test]
    fn seam_gradients_are_computed_in_uniform_flow() {
        // dFdx/dFdy inside a divergent branch are undefined at silhouette
        // quads; textureGrad with precomputed gradients is well-defined.
        // These pins guard the evaluation order, not the rendered result.
        let earth = include_str!("../shaders/earth.frag");
        let grad = earth.find("vec2 planet_dx = dFdx(planet_uv)").unwrap();
        let branch = earth.find("if (globe_coverage > 0.0) {").unwrap();
        assert!(grad < branch, "planet gradients must precede the hit branch");
        let stars = include_str!("../shaders/stars_textured.frag");
        let grad = stars.find("vec2 moon_dx = dFdx(moon_uv)").unwrap();
        let branch = stars.find("if (moon_shown) {").unwrap();
        assert!(grad < branch, "moon gradients must precede the disc branch");
        let pixel = stars.find("float pixel_angle = max(length(dFdx(ray)), length(dFdy(ray)));").unwrap();
        let grad = stars.find("vec2 panorama_dx = dFdx(panorama_uv)").unwrap();
        let branch = stars.find("if (earth_hit && !moon_shown) {").unwrap();
        assert!(pixel < branch, "the Moon's pixel size must precede the early-out");
        assert!(grad < branch, "panorama gradients must precede the early-out");
        let moon_grad = stars.find("vec2 moon_dx = dFdx(moon_uv)").unwrap();
        assert!(moon_grad < branch, "moon gradients must precede the planet occlusion early-out");
        let earth_width = earth.find("float horizon_width = max(fwidth(sunlight), 1.0e-4);").unwrap();
        let earth_discard = earth.find("if (atmosphere_distance < 0.0)").unwrap();
        assert!(earth_width < earth_discard, "earth fwidth must precede the atmosphere discard");
        let textured = include_str!("../shaders/earth_textured.frag");
        let map_dx = textured.find("vec2 map_dx = dFdx(map_uv)").unwrap();
        let moon_pixel = textured.find("float moon_pixel = max(length(dFdx(ray)), length(dFdy(ray)));").unwrap();
        let moon_discard = textured.find("if (moon_cover >= 0.999) {").unwrap();
        let tex_discard = textured.find("if (!in_air && sphere_intersection(camera, ray, night_glow_top_radius) < 0.0)").unwrap();
        assert!(map_dx < moon_discard, "earth_textured map gradients must precede the Moon's discard");
        assert!(moon_pixel < moon_discard, "the Moon's pixel size must precede its discard");
        assert!(map_dx < tex_discard, "earth_textured map gradients must precede discard");
    }

    #[test]
    fn cloud_properties_are_read_beside_the_clouds() {
        use std::path::{Path, PathBuf};
        assert_eq!(cloud_props_path(Path::new("/w/20261105T18-1/clouds.bgra")),
            Some(PathBuf::from("/w/20261105T18-1/clouds-props.bgra")));
        // render-isolated's frozen copies keep the pairing.
        assert_eq!(cloud_props_path(Path::new("/r/weather-files/clouds_texture-clouds.bgra")),
            Some(PathBuf::from("/r/weather-files/clouds_texture-clouds-props.bgra")));
    }

    /// earth_textured.frag with its cloud model included, as glslc sees it.
    fn earth_with_includes() -> String {
        include_str!("../shaders/earth_textured.frag")
            .replace("#include \"cloud_model.glsl\"", include_str!("../shaders/cloud_model.glsl"))
    }

    #[test]
    fn cloud_passes_share_the_earth_pass_constants_and_model() {
        let earth = include_str!("../shaders/earth_textured.frag");
        let constant = |source: &str, name: &str| -> String {
            let start = source.find(&format!("const {name}")).unwrap_or_else(|| panic!("{name} missing"));
            source[start..start + source[start..].find(';').unwrap()].to_owned()
        };
        for shader in [include_str!("../shaders/cloud_layer.frag"), include_str!("../shaders/cloud_bake.frag")] {
            assert!(shader.contains("#include \"cloud_model.glsl\""));
            assert!(shader.contains("#include \"cloud_volume.glsl\""));
            for name in ["float surface_radius", "float KM_PER_UNIT", "float R_GROUND", "float inv_two_pi", "float inv_pi"] {
                assert_eq!(constant(shader, name), constant(earth, name), "{name}");
            }
            // The push constants are the Earth pass's ShaderFrame.
            let block = |source: &str| {
                let start = source.find("uniform FrameData {").unwrap();
                source[start..start + source[start..].find("} frame;").unwrap()]
                    .lines().map(|line| line.split("//").next().unwrap().trim().to_owned())
                    .filter(|line| !line.is_empty()).collect::<Vec<_>>()
            };
            assert_eq!(block(shader), block(earth));
        }
        let layer = include_str!("../shaders/cloud_layer.frag");
        for name in ["float cloud_radius", "vec3 RAYLEIGH_SCATTERING", "vec3 AEROSOL_EXTINCTION",
                     "float AEROSOL_ALBEDO", "float AEROSOL_SCALE", "float AEROSOL_G", "float PI"] {
            assert_eq!(constant(layer, name), constant(earth, name), "{name}");
        }
        // The bake's grid and the pre-pass's reads of it agree with the
        // renderer's sizing and its far-view cut-off.
        let volume = include_str!("../shaders/cloud_volume.glsl");
        assert!(volume.contains("const float BAKE_MARGIN = 0.25;"));
        assert!(volume.contains(&format!("const float VOLUME_FAR_KM = {CLOUD_VOLUME_FAR_KM};")));
        let extent = cloud_layer::bake_extent(vk::Extent2D { width: 3440, height: 1440 });
        assert_eq!((extent.width, extent.height), (2580, 1080));
    }

    #[test]
    fn the_aurora_pass_agrees_with_the_earth_pass_and_the_renderer() {
        let earth = include_str!("../shaders/earth_textured.frag");
        let pass = include_str!("../shaders/aurora_layer.frag");
        let aurora = include_str!("../shaders/unreal_aurora.glsl");
        let profile = include_str!("../shaders/unreal_profile.glsl");
        let value = |source: &str, name: &str| -> String {
            let start = source.find(&format!("const {name} = ")).unwrap_or_else(|| panic!("{name} missing"));
            source[start..].split(" = ").nth(1).unwrap().split(';').next().unwrap().to_owned()
        };
        for name in ["float surface_radius", "float KM_PER_UNIT", "float PI"] {
            assert_eq!(value(pass, name), value(earth, name), "{name}");
        }
        let block = |source: &str| {
            let start = source.find("uniform FrameData {").unwrap();
            source[start..start + source[start..].find("} frame;").unwrap()]
                .lines().map(|line| line.split("//").next().unwrap().trim().to_owned())
                .filter(|line| !line.is_empty()).collect::<Vec<_>>()
        };
        assert_eq!(block(pass), block(earth));
        // Where the renderer thinks the ovals are is where the shader draws them.
        let [x, y, z] = AURORA_DIPOLE;
        assert_eq!(value(aurora, "vec3 UNREAL_DIPOLE"), format!("vec3({x}, {y}, {z})"));
        assert_eq!(value(aurora, "float UNREAL_AURORA_REACH").parse::<f32>().unwrap(), AURORA_REACH);
        let km = |name: &str| value(profile, name).parse::<f32>().unwrap();
        assert_eq!(km("float UP_AURORA_BOTTOM_KM") + km("float UP_AURORA_HEIGHT_KM"), AURORA_TOP_KM);
        assert!(earth.contains(&format!("(uint(frame.material_state.x) & {AURORA_DRAWN}u) != 0u")));
    }

    #[test]
    fn the_aurora_is_drawn_only_where_an_oval_can_be_in_view() {
        let over = |lat: f32, lon: f32, km: f32| {
            let (lat, lon) = (lat.to_radians(), lon.to_radians());
            let r = REFERENCE_SURFACE_RADIUS * (1.0 + km / crate::atmosphere::EARTH_RADIUS_KM);
            [r * lat.cos() * lon.cos(), -r * lat.cos() * lon.sin(), r * lat.sin()]
        };
        let night = |camera: [f32; 3]| camera.map(|v| -v);
        // From the station's height at night: Canada, the Baltic and south of
        // Australia have one, Arabia, India and the equator none.
        for (lat, lon) in [(51.0, -100.0), (51.0, 15.0), (-48.0, 135.0)] {
            let camera = over(lat, lon, 420.0);
            assert!(aurora_in_view(camera, night(camera)), "{lat} {lon}");
            assert!(!aurora_in_view(camera, camera), "by day over {lat} {lon}");
        }
        for (lat, lon) in [(26.3, 43.9), (20.0, 78.0), (0.0, 0.0)] {
            let camera = over(lat, lon, 420.0);
            assert!(!aurora_in_view(camera, night(camera)), "{lat} {lon}");
        }
        // From far out both ovals are.
        assert!(aurora_in_view(over(0.0, 0.0, 30_000.0), night(over(0.0, 0.0, 1.0))));
    }

    #[test]
    fn clouds_come_from_imagery_and_stars_are_independent_of_weather() {
        let earth = earth_with_includes();
        let earth = earth.as_str();
        let cloud_start = earth.find("float sample_cloud_density(").unwrap();
        let cloud_end = earth[cloud_start..].find("float city_signal_at(").unwrap() + cloud_start;
        // Model weather fields drive lightning only; clouds come from observed
        // imagery (NOAA GMGSI) when the feed provides it, else the NASA map.
        assert!(!earth[cloud_start..cloud_end].contains("frame.material_state"));
        assert!(!earth[cloud_start..cloud_end].contains("weather_fields"));
        assert!(earth.contains(
            "return live_clouds() ? live_cloud(mesh_uv0, cloud_normal, 0.0, props).x : nasa_cloud_opacity(mesh_uv0);"));
        let noise_start = earth.find("vec4 cloud_noise4(").unwrap();
        let noise_end = earth[noise_start..].find("float cell_spread(").unwrap() + noise_start;
        // Cloud detail is projected from the sphere, never sheared lat/lon
        // (only cirrus fibres follow the map's east-west, on purpose).
        assert!(earth[noise_start..noise_end].contains("vec3 n"));
        assert!(!earth[noise_start..noise_end].contains("cos_lat"));
        assert!(!earth[noise_start..noise_end].contains("map_uv"));
        // No static (2002) cloud map in the live clouds' morphology.
        let field_start = earth.find("vec3 cloud_field(").unwrap();
        let field_end = earth[field_start..].find("vec4 cloud_props(").unwrap() + field_start;
        assert!(!earth[field_start..field_end].contains("sample_nasa_clouds"));
        assert!(earth.contains("binding = 4) uniform sampler2D clouds_a"));
        assert!(earth.contains("binding = 11) uniform sampler2D weather_fields"));
        assert!(!earth.contains("texture(clouds_a, cell_center_uv)"));
        let stars = include_str!("../shaders/stars_textured.frag");
        assert!(stars.contains("fract(0.5 - longitude * inv_two_pi + star_dome_yaw_turns)"));
    }

    #[test]
    fn cloud_mips_use_continuous_gradients_before_tiling() {
        let shader = include_str!("../shaders/earth_textured.frag");
        // The NASA cloud map goes through sample_static (static VT or tail).
        let start = shader.find("vec4 sample_static(").unwrap();
        let end = shader[start..].find("// Terrain normal").unwrap() + start;
        let sampling = &shader[start..end];
        assert!(sampling.contains("dx.x -= round(dx.x)"));
        assert!(sampling.contains("dy.x -= round(dy.x)"));
        assert!(sampling.contains("textureGrad(tail, uv, dx, dy)"));
        assert!(!sampling.contains("texture("), "cloud maps must not derive mips from wrapped UVs");
        let start = shader.find("vec4 sample_nasa_clouds(").unwrap();
        let clouds = &shader[start..start + 200];
        assert!(clouds.contains("dFdx(map_uv), dFdy(map_uv)"));
        // Adjacent pixels straddling longitude zero must keep their small
        // footprint, including the half-scale mist and highly tiled noise.
        for tiling in [0.5_f32, 2.0, 4.0, 6.0, 14.0, 33.0] {
            for raw_delta in [0.0002_f32, -0.9998, 0.9998] {
                let gradient = (raw_delta - raw_delta.round()) * tiling;
                assert!((gradient.abs() - 0.0002 * tiling).abs() < 2.0e-6);
            }
        }
    }

    #[test]
    fn longitude_half_maps_do_not_filter_the_opposite_edge() {
        let shader = include_str!("../shaders/earth_textured.frag");
        assert!(shader.contains("preview_uv = half_map_uv(preview_uv, vec2(textureSize(day_color_west, 0)), dx, dy)"));
        assert!(shader.contains("ceil(max(log2(max(footprint, 1.0)), 0.0))"));
        assert!(shader.contains("clamp(uv.x, inset, 1.0 - inset)"));
        // The inset protects the coarser of both trilinear levels, not just
        // the base image. A one-texel mip must sample its center exactly.
        for width in [1024.0_f32, 4096.0] {
            for footprint in [0.01_f32, 1.0, 1.1, 3.9, 16.0, 1024.0, 8192.0] {
                let mip = footprint.max(1.0).log2().ceil();
                let inset = (0.5 * mip.exp2() / width).min(0.5);
                let coarse_width = (width / mip.exp2()).max(1.0);
                for u in [0.0_f32, 0.000001, 0.5, 0.999999, 1.0] {
                    let sampled = u.clamp(inset, 1.0 - inset);
                    assert!(sampled * coarse_width >= 0.5);
                    assert!((1.0 - sampled) * coarse_width >= 0.5);
                }
            }
        }
    }

    #[test]
    fn meter_draws_read_scene_luminance_without_the_exposure() {
        let shader = include_str!("../shaders/earth_textured.frag");
        assert!(shader.contains("layout(constant_id = 0) const int METER_MODE = 0;"));
        // Draw 1 keeps the night side at its own brightness, draw 2 drops it;
        // the camera's image keeps the night series' gain.
        assert!(shader.contains("return METER_MODE == 1 ? 1.0 : 0.0;"));
        // The night side's gain (held 1.5 stops back from the camera at EV
        // 19, night_lane) comes from the CPU, one lane.
        assert!(shader.contains("return abs(frame.material_state.y);"));
        assert!(!shader.contains("65536.0 /"), "the night series' exposure must not be written out again");
        // No exposure in the meter's output, and no lit/night flag anywhere:
        // a flag that moves with the exposure fed back into it.
        assert!(shader.contains("out_color = vec4(luminance, luminance, METER_MODE == 1 ? min(meter_city, luminance) : 0.0, coverage);"));
        assert!(!shader.contains("metered_lit"));
        // Kept only for the driver's register allocation (64, not 72).
        assert!(shader.contains("lit_ground ? coverage : -coverage"));
        let procedural = include_str!("../shaders/earth.frag");
        assert!(procedural.contains("layout(constant_id = 0) const int METER_MODE = 0;"));
    }

    #[test]
    fn textured_earth_marches_a_physical_atmosphere() {
        let shader = include_str!("../shaders/earth_textured.frag");
        // Precomputed Bruneton/Hillaire tables from sky.rs, not an analytic glow.
        assert!(shader.contains("binding = 17) uniform sampler2D sky_transmittance"));
        assert!(shader.contains("binding = 18) uniform sampler2D sky_multiscatter"));
        assert!(shader.contains("binding = 19) uniform sampler2D sky_irradiance"));
        assert!(shader.contains("void march("));
        assert!(shader.contains("multiscatter("));
        assert!(shader.contains("sky_irradiance_at("));
        assert!(shader.contains("rayleigh_phase"));
        assert!(shader.contains("aerosol_phase"));
        assert!(shader.contains("OZONE"));
        // Scene unit: white Lambertian under the zenith Sun at 1 AU is 1, so
        // in-scattered radiance (per steradian) carries the factor pi.
        assert!(shader.contains("PI * sun_irradiance"));
        assert!(shader.contains("solar_visibility"));
        // Per-channel transmittance leaves through the second blend source.
        assert!(shader.contains("layout(location = 0, index = 1) out vec4 out_transmittance"));
        // Night side: lightning, city underglow, OVATION aurora, airglow.
        assert!(shader.contains("storm_random(strike_cell, uint(phase))"));
        assert!(!shader.contains("phase * 5.31"));
        // Flashes: every cell on a clock of its own (no common beat), a new
        // flash in each slot (nothing repeats), the cells around the pixel
        // asked so that no glow is cut at a cell edge.
        assert!(shader.contains("storm_random4(strike_cell, 0u)"));
        assert!(shader.contains("float slot_time = time / FLASH_SLOT + own.x;"));
        // The nine cells are one loop whose count the compiler cannot see:
        // unrolled, it fetched all nine at once and the Earth shader went
        // from 64 to 116 registers, a quarter slower for every pixel.
        assert!(shader.contains("int cells = 9 + int(min(preexposure(), 0.0));"));
        assert!(shader.contains("for (int cell = 0; cell < cells; ++cell)"));
        assert!(!shader.contains("for (int dy = -1; dy <= 1; ++dy)"));
        assert!(!shader.contains("float life = 1.4"));
        assert!(!shader.contains("bloom_center"));
        // A flash (with the rest of the night side, night_gain) keeps its EV
        // 17.5 display brightness when the camera opens further (EV 19 at
        // night from the ISS burned every flash out to a white blob) and fades
        // smoothly where the cells asked end, so it is never cut.
        assert!(shader.contains("return abs(frame.material_state.y);"));
        assert!(shader.contains("FLASH_RADIANCE * night_gain(cloud_lamps_mu));"));
        assert!(shader.contains("float inside = 1.0 - smoothstep(1.0, 1.5,"));
        // A flash is on for its whole length or not at all: its chance is read
        // once, at the start of its slot (read at the current time the rate
        // drifted, and in the most active storms one flash in six started or
        // stopped halfway), and its tail is faded out where it ends instead
        // of cut.
        assert!(shader.contains("fract((phase - own.x) * (FLASH_SLOT / 9.0) + own.y)"));
        assert!(!shader.contains("fract(time * (1.0 / 9.0)"));
        assert!(shader.contains("float fade = 1.0 - smoothstep(finish - 0.2, finish, local);"));
        assert!(shader.contains("if (row < 0 || row >= size.y) continue;"));
        assert!(shader.contains("city_signal_cloud"));
        assert!(shader.contains("cloud_shadow"));
        assert!(shader.contains("cox_munk_glint"));
        assert!(!shader.contains("wave_slope"));
        assert!(shader.contains("aurora_emission"));
        assert!(shader.contains("OVATION"));
        assert!(shader.contains("aurora_top_radius"));
        assert!(shader.contains("557.7 nm"));
        assert!(shader.contains("textureLod(weather_fields, uv, 3.0).a"));
        assert!(shader.contains("night_airglow"));
        assert!(shader.contains("moonlight_scale()"));
        assert!(!shader.contains("aurora_oval"));

        // Cloud over ground, then the air in front of both; the surface is
        // opaque (transmittance zero) so stars cannot show through.
        let cloud_composite = shader.find("under = mix(under, cloud_colour, cloud_opacity);").unwrap();
        let air_composite = shader.find("radiance = above_radiance + above_transmittance * under;").unwrap();
        let opaque = shader[air_composite..].find("transmittance = vec3(0.0);").unwrap() + air_composite;
        assert!(cloud_composite < air_composite);
        assert!(air_composite < opaque);
    }

    #[test]
    fn every_body_shows_the_same_physical_sun() {
        let shader = include_str!("../shaders/stars_textured.frag");
        // Camera-relative Sun/Moon geometry arrives precomputed per frame.
        assert!(shader.contains("frame.celestial_sun_view.xyz"));
        assert!(shader.contains("frame.celestial_sun_view.w"));
        // The Moon is a sphere at its scene place, traced from the camera
        // (moon_body.glsl); eclipse geometry uses the same positions.
        assert!(shader.contains("frame.celestial_distances.x"));
        assert!(shader.contains("frame.celestial_distances.y"));
        assert!(shader.contains("frame.celestial_distances.w"));
        assert!(shader.contains("MoonHit moon = moon_hit(moon_near || !moon_beyond_air ? moon_offset : moon_centre - sky_camera, moon_radius, moon_ray,"));
        assert!(shader.contains("sun_position"));
        assert!(shader.contains("moon_centre"));
        assert!(shader.contains("sun_from_moon"));
        // One photosphere (limb-darkened disc, glow from the lens model) for
        // the Earth and the planets: no painted corona, no per-body branch.
        assert!(shader.contains("const float mean_radiance = 46200.0;"));
        assert!(!shader.contains("sun_aureole"));
        assert!(!shader.contains("sun_inner_corona"));
        assert!(!shader.contains("physical"));
        assert!(shader.contains("frame.moon_body_x.xyz"));
        assert!(shader.contains("eclipse_visibility"));
        assert!(shader.contains("earthshine"));
        // Lunar phase law with its opposition surge, and directional bluish
        // earthshine.
        assert!(shader.contains("float phase = moon_phase_function(phase_degrees);"));
        assert!(shader.contains("earth_facing"));
        let body = include_str!("../shaders/moon_body.glsl");
        assert!(body.contains("(1.0 + 0.4 * exp(-phase_degrees / 6.9))"));
    }

    #[test]
    fn physical_celestial_frame_fits_the_target_gpu_push_constant_budget() {
        assert_eq!(size_of::<ShaderFrame>(), 16 * 16);
        assert_eq!(size_of::<ShaderFrame>() % 16, 0);
        assert!(size_of::<ShaderFrame>() <= 256);
    }

    #[test]
    fn earth_sky_sun_and_lighting_share_the_texture_longitude_mirror() {
        let uniforms = FrameUniforms {
            sun_direction: [0.6, 0.8, 0.0],
            moon_direction: [0.0, 1.0, 0.0],
            ..FrameUniforms::default()
        };
        let viewport = LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        let earth = ShaderFrame::from_uniforms(uniforms, viewport, 0.0);
        let jupiter = ShaderFrame::from_uniforms(uniforms, viewport, 1.0);
        assert!((earth.sun_direction[0] - 0.6).abs() < 1.0e-6);
        assert!((earth.sun_direction[1] + 0.8).abs() < 1.0e-6);
        assert!((earth.sun_direction[3] - 0.0).abs() < 1.0e-6);
        // Every body shares the mirrored frame (the planets' unmirrored
        // one drew them east-west reversed).
        assert!((jupiter.sun_direction[1] + 0.8).abs() < 1.0e-6);
        assert!((jupiter.sun_direction[3] - 1.0).abs() < 1.0e-6);
        // Distant Sun: camera-relative view tracks the mirrored ECEF vector.
        assert!(earth.celestial_sun_view[1] < -0.5);
        assert!(jupiter.celestial_sun_view[1] < -0.5);
        // New Moon stays next to the Sun: both get the same longitude mirror.
        assert!(earth.camera_right[3] < -0.5);
        assert!(jupiter.camera_right[3] < -0.5);
        let shader = include_str!("../shaders/earth_textured.frag");
        assert!(
            !shader.contains("vec3(sun_raw.x, -sun_raw.y, sun_raw.z)"),
            "Earth lighting must not Y-mirror again; ShaderFrame already did"
        );
    }

    #[test]
    fn pinned_bgra_texture_requires_a_supported_native_image() {
        let supported = vk::FormatFeatureFlags::TRANSFER_DST
            | vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        assert!(validate_pinned_bgra_image_support("test", 16_384, 8_192, 16_384, supported).is_ok());
        assert!(validate_pinned_bgra_image_support("test", 16_384, 8_192, 8_192, supported).is_err());
        assert!(validate_pinned_bgra_image_support(
            "test",
            16_384,
            8_192,
            16_384,
            vk::FormatFeatureFlags::SAMPLED_IMAGE
        )
        .is_err());
    }

    #[test]
    fn slow_wait_tracker_flags_only_waits_over_the_threshold() {
        let mut tracker = SlowWaitTracker::default();
        assert!(!tracker.record(0.1));
        assert!(!tracker.record(SLOW_WAIT_THRESHOLD_MS - 1.0));
        assert!(tracker.record(SLOW_WAIT_THRESHOLD_MS));
        assert!(tracker.record(3000.0));
    }

    #[test]
    fn slow_wait_tracker_self_heals_after_the_consecutive_run() {
        let mut tracker = SlowWaitTracker::default();
        for _ in 0..SELF_HEAL_CONSECUTIVE_SLOW_WAITS - 1 {
            tracker.record(400.0);
        }
        assert!(!tracker.take_self_heal());
        tracker.record(400.0);
        assert!(tracker.take_self_heal());
        // The trip is consumed exactly once.
        assert!(!tracker.take_self_heal());
    }

    #[test]
    fn slow_wait_tracker_resets_its_run_on_a_fast_wait() {
        let mut tracker = SlowWaitTracker::default();
        tracker.record(400.0);
        tracker.record(400.0);
        tracker.record(0.2);
        tracker.record(400.0);
        assert!(!tracker.take_self_heal());
    }

    /// An output with no Vulkan objects (all handles null), as after a
    /// failed rebuild released them.
    fn released_output() -> OutputTarget {
        OutputTarget {
            surface: vk::SurfaceKHR::null(),
            swapchain: vk::SwapchainKHR::null(),
            format: vk::Format::B8G8R8A8_SRGB,
            extent: vk::Extent2D { width: 64, height: 64 },
            scene_extent: vk::Extent2D { width: 64, height: 64 },
            images: Vec::new(),
            views: Vec::new(),
            command_buffers: Vec::new(),
            image_available: vk::Semaphore::null(),
            render_finished: Vec::new(),
            in_flight: vk::Fence::null(),
            needs_recreate: false,
            viewport: LogicalRect::default(),
            debug_capture: None,
            output_name: "test".to_owned(),
            capture_supported: false,
            query_base: None,
            last_gpu_ticks: [0; 4],
            query_clock: 0,
            query_pending: 0,
            slow_waits: SlowWaitTracker::default(),
            hdr: None,
            cloud: None,
            bodies: Vec::new(),
            last_meter: None,
            failure: None,
            surface_lost: false,
            view: OutputView::Full,
            scene_complete: false,
            drawn_share: 1.0,
            retry_at: None,
            depth: 8,
            stills: None,
            still_commands: Vec::new(),
            still_view: None,
            still_margin: VIEW_RECT_MARGIN_PX,
            still_grain: 0.0,
            still_clock: 0,
            shows: Vec::new(),
            show_clock: 0,
            show_timed: None,
            last_show_ticks: 0,
            stale_images: Vec::new(),
        }
    }

    #[test]
    fn output_failures_are_contained_except_a_lost_device() {
        let mut target = released_output();
        assert!(!target.is_live());
        target.record_failure(1, "render failed", vk::Result::ERROR_OUT_OF_HOST_MEMORY.into()).unwrap();
        assert!(target.needs_recreate);
        assert!(!target.surface_lost);
        let logged = target.failure.clone().unwrap();
        // The same failure again is not a state change: nothing new to log.
        target.record_failure(1, "render failed", vk::Result::ERROR_OUT_OF_HOST_MEMORY.into()).unwrap();
        assert_eq!(target.failure.as_deref(), Some(logged.as_str()));
        target.record_failure(1, "swapchain rebuild failed", vk::Result::ERROR_SURFACE_LOST_KHR.into()).unwrap();
        assert!(target.surface_lost);
        let lost = target.record_failure(1, "render failed", vk::Result::ERROR_DEVICE_LOST.into());
        assert_eq!(lost.err().and_then(|error| vk_result(error.as_ref())), Some(vk::Result::ERROR_DEVICE_LOST));
        target.retry_at = Some(Instant::now());
        target.record_recovery(1);
        assert!(target.failure.is_none() && !target.surface_lost && target.retry_at.is_none());
    }

    #[test]
    fn timestamp_slots_never_share_a_slot_across_hotplugs() {
        let mut slots = TimestampSlots::new();
        // Wayland global names 7 and 39 collided under `id % 32`.
        let first = slots.acquire().unwrap();
        let second = slots.acquire().unwrap();
        assert_ne!(first, second);
        assert_eq!(first % TIMESTAMP_QUERIES_PER_OUTPUT, 0);
        // Unplug the first output, plug many: every live output keeps its own slot.
        slots.release(first);
        slots.release(first);
        let mut live = vec![second];
        while let Some(base) = slots.acquire() {
            assert!(!live.contains(&base));
            assert!(base + TIMESTAMP_QUERIES_PER_OUTPUT <= TIMESTAMP_OUTPUT_SLOTS * TIMESTAMP_QUERIES_PER_OUTPUT);
            live.push(base);
        }
        assert_eq!(live.len(), TIMESTAMP_OUTPUT_SLOTS as usize);
        // Exhausted: the next output is simply not timed.
        assert_eq!(slots.acquire(), None);
    }

    #[test]
    fn on_error_guard_runs_only_when_not_disarmed() {
        let ran = std::cell::Cell::new(0);
        {
            let _guard = OnError::new(|| ran.set(ran.get() + 1));
        }
        assert_eq!(ran.get(), 1);
        OnError::new(|| ran.set(ran.get() + 1)).disarm();
        assert_eq!(ran.get(), 1);
    }

    #[test]
    fn only_a_lost_device_or_surface_is_unrecoverable() {
        let lost: Box<dyn std::error::Error> = vk::Result::ERROR_DEVICE_LOST.into();
        assert_eq!(unrecoverable_render_error(lost.as_ref()), Some(vk::Result::ERROR_DEVICE_LOST));
        let surface: Box<dyn std::error::Error> = vk::Result::ERROR_SURFACE_LOST_KHR.into();
        assert_eq!(unrecoverable_render_error(surface.as_ref()), Some(vk::Result::ERROR_SURFACE_LOST_KHR));
        for error in [
            Box::<dyn std::error::Error>::from(vk::Result::ERROR_OUT_OF_DATE_KHR),
            Box::<dyn std::error::Error>::from(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY),
            Box::<dyn std::error::Error>::from("VT upload batch completed for the wrong tiles"),
        ] {
            assert_eq!(unrecoverable_render_error(error.as_ref()), None);
        }
    }

    pub(super) fn looking_at(camera: [f32; 3], target: [f32; 3]) -> FrameUniforms {
        let norm = |v: [f32; 3]| { let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt(); v.map(|c| c / l) };
        let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let forward = norm([target[0] - camera[0], target[1] - camera[1], target[2] - camera[2]]);
        let right = norm(cross([0.0, 0.0, 1.0], forward));
        let up = cross(forward, right);
        FrameUniforms {
            camera_position: camera,
            camera_distance: (camera[0] * camera[0] + camera[1] * camera[1] + camera[2] * camera[2]).sqrt(),
            forward,
            right,
            up,
            canvas: LogicalRect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 },
            tan_half_fov_x: 25.0_f32.to_radians().tan(),
            tan_half_fov_y: 25.0_f32.to_radians().tan() * 1080.0 / 1920.0,
            focus_x: 960.0,
            focus_y: 540.0,
            ..FrameUniforms::default()
        }
    }

    #[test]
    fn earth_box_follows_the_earth_wherever_the_camera_looks() {
        // Looking at the Earth's centre: the old centred box.
        let centred = looking_at([5.0 * SCENE_EARTH_RADIUS, 0.0, 0.0], [0.0; 3]);
        let [l, r, t, b] = projected_sphere_rect(&centred, [0.0; 3], SCENE_EARTH_RADIUS).unwrap();
        assert!(((l + r) * 0.5 - 960.0).abs() < 0.5 && ((t + b) * 0.5 - 540.0).abs() < 0.5);
        let (half_x, _) = projected_sphere_half_ndc(5.0 * SCENE_EARTH_RADIUS, SCENE_EARTH_RADIUS,
            centred.tan_half_fov_x, centred.tan_half_fov_y).unwrap();
        assert!(((r - l) * 0.5 - half_x * 960.0).abs() < 0.5, "{} vs {}", (r - l) * 0.5, half_x * 960.0);
        // From beside the Moon, looking 15 degrees right of the Earth: the
        // box sits left of centre, about 15 degrees over.
        let from_moon = [60.0 * SCENE_EARTH_RADIUS, 0.0, 0.0];
        let aside = [0.0, -60.0 * SCENE_EARTH_RADIUS * 15.0_f32.to_radians().tan(), 0.0];
        let mut uniforms = looking_at(from_moon, aside);
        uniforms.camera_distance = 60.0 * SCENE_EARTH_RADIUS;
        let [l, r, t, b] = projected_sphere_rect(&uniforms, [0.0; 3], SCENE_EARTH_RADIUS).unwrap();
        let centre_x = (l + r) * 0.5;
        let expected = 960.0 + (-15.0_f32).to_radians().tan() / uniforms.tan_half_fov_x * 960.0;
        assert!((centre_x - expected).abs().min((centre_x - (1920.0 - expected)).abs()) < 3.0, "{centre_x} vs {expected}");
        // 1.9 degrees across in a 50 degree view of 1920 px: ~73 px.
        assert!((65.0..85.0).contains(&(r - l)) && (65.0..85.0).contains(&(b - t)), "{}x{}", r - l, b - t);
        // Looking away: no box (no Earth pass).
        let away = looking_at(from_moon, [120.0 * SCENE_EARTH_RADIUS, 0.0, 0.0]);
        assert!(projected_sphere_rect(&away, [0.0; 3], SCENE_EARTH_RADIUS).is_none());
        // Inside the sphere: the whole canvas.
        let inside = looking_at([0.1, 0.0, 0.0], [1.0, 0.0, 0.0]);
        assert_eq!(projected_sphere_rect(&inside, [0.0; 3], SCENE_EARTH_RADIUS), Some([0.0, 1920.0, 0.0, 1080.0]));
    }

    fn at_the_moon(sun_behind_camera: bool) -> FrameUniforms {
        // The Moon 60 Earth radii out along +X (asset frame: mirrored Y is
        // irrelevant on the X axis); the camera 8 282 km from its centre on
        // the far side, looking back at it.
        let moon = 60.0 * SCENE_EARTH_RADIUS;
        let offset = 8_282.0 / 6_378.137 * SCENE_EARTH_RADIUS;
        let mut uniforms = looking_at([moon + offset, 0.0, 0.0], [moon, 0.0, 0.0]);
        uniforms.moon_direction = [1.0, 0.0, 0.0];
        uniforms.moon_distance_earth_radii = 60.0;
        uniforms.moon_radius_earth_radii = (1_737.4 / 6_378.137) as f32;
        uniforms.sun_direction = if sun_behind_camera { [1.0, 0.0, 0.0] } else { [-1.0, 0.0, 0.0] };
        uniforms.sun_distance_earth_radii = 23_455.0;
        uniforms
    }

    /// The Moon `degrees` off the point opposite the Sun, over the night side
    /// 420 km under the camera.
    fn moonlit_night(degrees: f32, phase_degrees: f32) -> FrameUniforms {
        let mut uniforms = looking_at([1.066 * SCENE_EARTH_RADIUS, 0.0, 0.0], [0.0; 3]);
        uniforms.sun_direction = [-1.0, 0.0, 0.0];
        uniforms.sun_distance_earth_radii = 23_455.0;
        uniforms.sun_radius_earth_radii = (695_700.0 / 6_378.137) as f32;
        uniforms.moon_direction = [degrees.to_radians().cos(), 0.0, degrees.to_radians().sin()];
        uniforms.moon_distance_earth_radii = 60.27;
        uniforms.moon_radius_earth_radii = (1_737.4 / 6_378.137) as f32;
        uniforms.moon_phase_angle_radians = phase_degrees.to_radians();
        uniforms
    }

    #[test]
    fn moonlight_follows_the_phase_the_distance_and_the_earths_shadow() {
        let share = |degrees, phase| moonlight_share(&moonlit_night(degrees, phase));
        assert!((share(6.0, 0.0) - 1.0).abs() < 1.0e-6);
        // A half Moon gives a tenth of a full one's light, not half.
        assert!((0.08..0.10).contains(&share(90.0, 90.0)), "{}", share(90.0, 90.0));
        assert!(share(180.0, 180.0) < 1.0e-3);
        let mut near = moonlit_night(6.0, 0.0);
        near.moon_distance_earth_radii = 56.0;
        assert!((moonlight_share(&near) - (60.27f64 / 56.0).powi(2)).abs() < 1.0e-5);
        // Totality, the umbra's edge (0.95 degrees at most at the Moon with
        // its own radius) and clear of the penumbra.
        assert!(share(0.0, 0.0) < 1.0e-9);
        let partial = share(0.95, 0.95);
        assert!(partial > 0.02 && partial < 0.98, "{partial}");
        assert!(share(1.8, 1.8) > 0.94);
    }

    #[test]
    fn the_max_look_moon_glows_at_night_only() {
        let strength = |uniforms: &FrameUniforms| {
            let frame = ShaderFrame::from_uniforms(*uniforms, LogicalRect::default(), 0.0);
            max_look_moon_halo(uniforms, &frame, [1.0; 3])[1]
        };
        let full = strength(&moonlit_night(6.0, 0.0));
        let half = strength(&moonlit_night(6.0, 90.0));
        assert!((full - 1.0).abs() < 1.0e-3, "{full}");
        assert!((0.4..0.6).contains(&half), "{half}");
        // The Sun up under the camera: none.
        let mut day = moonlit_night(6.0, 0.0);
        day.sun_direction = [1.0, 0.0, 0.0];
        day.moon_direction = [-1.0, 0.0, 0.1];
        assert_eq!(strength(&day), 0.0);
        // A Moon that fills the view is a lit ground, not a lamp.
        assert_eq!(strength(&at_the_moon(false)), 0.0);
    }

    #[test]
    fn the_max_look_night_is_lit_by_the_real_moon() {
        let night = include_str!("../shaders/unreal_night.glsl");
        let earth = include_str!("../shaders/earth_textured.frag");
        let clouds = include_str!("../shaders/unreal_earth.glsl");
        // The lane carries the moonlight, and something is left without it.
        assert!(night.contains("return frame.material_state.y;"));
        assert!(night.contains("const float UNREAL_NIGHT_SKY = 0.008;"));
        // The level's constant lamp no longer lights the night by itself.
        assert!(earth.contains("UP_MOONLIGHT * (1.0 - night_weight)"));
        assert!(clouds.contains("UP_NIGHT_CLOUDS_COLOR * moon_lift * (1.0 - night_weight)"));
        // Ground, sea, cloud and air all take it.
        for (shader, call) in [(earth, "unreal_night_light("), (earth, "unreal_moonglint("),
                               (earth, "unreal_moonlit_ground_air("),
                               (earth, "unreal_moonlit_limb_air("), (clouds, "unreal_night_light(")] {
            assert!(shader.contains(call), "{call}");
        }
    }

    #[test]
    fn a_moon_filling_the_view_is_metered_for_its_sunlit_ground() {
        let viewport = LogicalRect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let lit = moon_meter(&at_the_moon(true), viewport, true).expect("a near Moon is metered");
        assert_eq!(lit.weight, 1.0);
        let (covered, sunlit, luminance) = lit.texel(16, 9, 32, 18);
        assert!(covered > 0.99 && sunlit > 0.99, "{covered} {sunlit}");
        // Near full phase: normal albedo 0.13 with the opposition surge.
        assert!((0.1..0.25).contains(&luminance), "{luminance}");
        let (corner, _, _) = lit.texel(0, 0, 32, 18);
        assert_eq!(corner, 0.0, "the Moon is ~24 degrees across, the view 50");
        // Its night side is covered but dark (the Sun behind it).
        let dark = moon_meter(&at_the_moon(false), viewport, true).unwrap();
        let (covered, sunlit, luminance) = dark.texel(16, 9, 32, 18);
        assert!(covered > 0.99 && sunlit == 0.0 && luminance == 0.0);
        // From the Earth the Moon is half a degree: not the meter's.
        let mut from_earth = looking_at([1.1 * SCENE_EARTH_RADIUS, 0.0, 0.0], [60.0 * SCENE_EARTH_RADIUS, 0.0, 0.0]);
        from_earth.moon_direction = [1.0, 0.0, 0.0];
        from_earth.moon_distance_earth_radii = 60.0;
        from_earth.moon_radius_earth_radii = (1_737.4 / 6_378.137) as f32;
        assert!(moon_meter(&from_earth, viewport, true).is_none());
        assert!(moon_meter(&at_the_moon(true), viewport, false).is_none(), "other bodies have no Moon");
    }

    #[test]
    fn stars_behind_the_moon_are_culled_in_the_frame_they_are_drawn_in() {
        let uniforms = at_the_moon(true);
        let viewport = LogicalRect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 };
        let frame = StarFrame::from_uniforms(uniforms, viewport, 1920, 1920, 0.0, 1.0);
        // The view axis (straight at the Moon) in J2000, as the vertex
        // shader dots catalogue directions with the basis.
        let axis = [frame.view_forward[0], frame.view_forward[1], frame.view_forward[2]];
        let dot = axis[0] * frame.moon[0] + axis[1] * frame.moon[1] + axis[2] * frame.moon[2];
        assert!(dot > frame.moon[3], "a star dead ahead is behind the Moon");
        let apparent = (1_737.4_f32 / 8_282.0).asin();
        assert!((frame.moon[3] - apparent.cos()).abs() < 1.0e-3);
        // Day exposure far from the Earth: no stars; night exposure: stars.
        assert_eq!(frame.params[2], 0.0);
        let night = StarFrame::from_uniforms(uniforms, viewport, 1920, 1920, 0.0, 2.0_f32.powi(14));
        assert_eq!(night.params[2], 1.0);
        let other_body = StarFrame::from_uniforms(uniforms, viewport, 1920, 1920, 3.0, 1.0);
        assert!(other_body.moon[3] > 1.0, "no Moon to hide stars off Earth");
    }

    #[test]
    fn a_near_moon_is_exposed_as_the_artemis_crew_shot_it() {
        let settle = |moon: Option<(f32, f32)>| {
            let mut controller = ExposureController::new();
            let reading = post::MeterReading { log2_luminance: -5.0, coverage: 0.5, sunlit: 1.0, moon, ..Default::default() };
            let start = Instant::now();
            for frame in 0..400 {
                controller.update(Some(reading), None, false, start + Duration::from_millis(50 * frame));
            }
            controller.ev
        };
        // The Earthset frames: the crew's EV100 14, a stop over sunny 16.
        assert!((settle(Some((-5.2, 1.0))) - 1.0).abs() < 0.05);
        // Full Moon: Looney 11 still, never darker.
        assert!((settle(Some((-2.4, 1.0))) - 1.0).abs() < 0.05);
        // A thin crescent opens up, by three stops at most.
        let crescent = settle(Some((-7.5, 1.0)));
        assert!((crescent - 3.3).abs() < 0.1, "{crescent}");
        assert!((settle(Some((-12.0, 1.0))) - 4.0).abs() < 0.05);
        // A Moon that is a sliver of the subject leaves the Earth's key alone.
        let earth = settle(None);
        assert!((settle(Some((-5.2, 0.1))) - earth).abs() < 0.05);
    }

    /// A planet is shot at sunny 16 for its own sunlight, a dark one up to
    /// 1.5 stops over, a bright one a stop under: Venus's clouds (0.72 AU)
    /// a stop under its sunny 16, dark
    /// Mercury near perihelion (0.31 AU) at -3.37 + 1.5, below the Earth's
    /// floor, and dim Neptune (29.9 AU) metered inside its range.
    #[test]
    fn a_planet_is_exposed_for_its_own_sunlight() {
        let settle = |au: f32, log2_luminance: f32| {
            let mut controller = ExposureController::new();
            controller.planet = Some(1.0 / (au * au));
            let reading = post::MeterReading { log2_luminance, coverage: 0.3, sunlit: 1.0, ..Default::default() };
            let start = Instant::now();
            for frame in 0..400 {
                controller.update(Some(reading), None, false, start + Duration::from_millis(50 * frame));
            }
            controller.ev
        };
        let sunny_16 = |au: f32| 2.0 * au.log2();
        // Venus's clouds: the snow rule, a stop under sunny 16.
        assert!((settle(0.722, 2.0) - (sunny_16(0.722) - 1.0)).abs() < 0.05);
        let mercury = settle(0.311, -6.0);
        assert!((mercury - (sunny_16(0.311) + 1.5)).abs() < 0.05, "{mercury}");
        assert!(mercury < ExposureController::MIN_EV);
        // A reading as bright as sunlit snow there: the floor, a stop under.
        assert!((settle(29.878, -8.0) - (sunny_16(29.878) - 1.0)).abs() < 0.05);
        // Neptune's own disc (true albedo 0.6 under 1/893 of the Sun's
        // light, log2 -10.5) is metered inside the range.
        let neptune = settle(29.878, -10.5);
        assert!(neptune > sunny_16(29.878) - 1.0 && neptune < sunny_16(29.878) + 1.5, "{neptune}");
    }
}

#[cfg(test)]
mod sky_frame {
    use super::*;

    /// The catalogue and the Milky Way are where the sky is, at any hour:
    /// Regulus beside the Sun at their 2026-08-23 conjunction (0.47-0.55
    /// degrees apart). With the scene's mirror left in, Regulus landed 156.7
    /// degrees away six hours later and right only near the Greenwich plane.
    #[test]
    fn the_sky_is_not_mirrored_at_any_hour() {
        let (ra, dec) = (152.092_96_f32.to_radians(), 11.967_21_f32.to_radians());
        let regulus = [dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin()];
        for hours in [0, 4, 6, 9, 12, 18] {
            let state = crate::astronomy::celestial_state(1_787_443_200 + hours * 3600).unwrap();
            let m = state.eqj_to_world;
            let sun = state.sun_direction;
            let sun_eqj = [0, 1, 2].map(|c| (0..3).map(|row| m[row][c] * sun[row]).sum::<f32>());
            let truth = (0..3).map(|c| sun_eqj[c] * regulus[c]).sum::<f32>().clamp(-1.0, 1.0).acos().to_degrees();
            for body in [0.0, 3.0] {
                // A camera at the scene origin looking at the Sun (scene frame).
                let mut uniforms = super::tests::looking_at([0.0; 3], [sun[0], -sun[1], sun[2]]);
                uniforms.star_eqj_to_world = m;
                let frame = StarFrame::from_uniforms(uniforms, LogicalRect { x: 0.0, y: 0.0, width: 1920.0, height: 1080.0 }, 1920, 1920, body, 1.0);
                let along = (0..3).map(|c| regulus[c] * frame.view_forward[c]).sum::<f32>();
                let seen = along.clamp(-1.0, 1.0).acos().to_degrees();
                assert!((seen - truth).abs() < 0.15, "{hours} h, body {body}: catalogue {seen:.2} vs {truth:.2}");
            }
            // The panorama: the unmirrored ray turned by the sidereal angle
            // reads the Sun's right ascension (precession since J2000 aside).
            let angle = m[0][1].atan2(m[0][0]);
            let (sn, cs) = angle.sin_cos();
            let ray = [sun[0], sun[1], sun[2]]; // unmirrored scene ray at the Sun
            let inertial = [cs * ray[0] - sn * ray[1], sn * ray[0] + cs * ray[1]];
            let looked_up = inertial[1].atan2(inertial[0]).to_degrees().rem_euclid(360.0);
            let true_ra = sun_eqj[1].atan2(sun_eqj[0]).to_degrees().rem_euclid(360.0);
            let error = (looked_up - true_ra + 540.0).rem_euclid(360.0) - 180.0;
            assert!(error.abs() < 0.6, "{hours} h: panorama RA {looked_up:.2} vs {true_ra:.2}");
            let shader = include_str!("../shaders/stars_textured.frag");
            // (`sky_ray`: the ray, bent at the Earth's limb by refraction.)
            assert!(shader.contains("asset_to_equator_of_date(vec3(sky_ray.x, -sky_ray.y, sky_ray.z))"));
        }
    }
}
