//! What a frame is made of, whatever draws it: the camera and the light the
//! shaders are given, the exposure, the place of each world on the screen,
//! the tiles a view wants, and the pictures a smooth motion is made of. The
//! Vulkan renderer (vulkan.rs) and the web wallpaper's (webgl.rs) share it.

use std::time::Instant;

use ash::vk;

use crate::{
    camera::SCENE_EARTH_RADIUS,
    earthvt::{LayerDescriptor, TileKey, TileRequest},
    vulkan::RendererResult,
};

// The reference actor's bounds are wider than its visible Earth shell. These
// normalized radii are calibrated against the 5.5x main capture on the active
// 4520x2560 desktop: the surface projects to about 1398 pixels and the
// surface remains calibrated while atmosphere height uses physical units.
pub const REFERENCE_SURFACE_RADIUS: f32 = SCENE_EARTH_RADIUS;

// Physical 100 km atmosphere in the same units as the visible Earth.
pub const REFERENCE_ATMOSPHERE_RADIUS: f32 = crate::atmosphere::normalized_top_radius(SCENE_EARTH_RADIUS);

pub const REFERENCE_GLOW_RADIUS: f32 = REFERENCE_ATMOSPHERE_RADIUS;

// NASA A-ring outer edge, conservatively bounded for any axial orientation.
pub const REFERENCE_RING_RADIUS: f32 = SCENE_EARTH_RADIUS * (140_600.0 / 60_268.0) + 0.002;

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

pub fn serialize_body_points<S: serde::Serializer>(points: &[BodyPoint; MAX_BODY_POINTS], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(points.iter())
}

pub fn clouds_env_disabled() -> bool {
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| std::env::var_os("EARTH_NATIVE_NO_CLOUDS").is_some())
}

impl FrameUniforms {
    /// The globes beside the drawn body with their slots, the farther first.
    pub fn globes_by_distance(&self) -> Vec<(usize, &Globe)> {
        let mut globes: Vec<(usize, &Globe)> = self.globes.iter().enumerate().filter(|(_, globe)| globe.body().is_some()).collect();
        let distance = |globe: &Globe| globe.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt() / globe.units.max(1.0e-12);
        globes.sort_by(|(_, a), (_, b)| distance(b).total_cmp(&distance(a)));
        globes
    }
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
pub struct ShaderFrame {
    pub camera_position_distance: [f32; 4],
    pub camera_forward: [f32; 4],
    pub camera_right: [f32; 4],
    pub camera_up: [f32; 4],
    pub viewport_rect: [f32; 4],
    pub canvas_rect: [f32; 4],
    pub sun_direction: [f32; 4],
    pub projection_tangents: [f32; 4],
    pub celestial_distances: [f32; 4],
    pub moon_body_x: [f32; 4],
    pub moon_body_y: [f32; 4],
    pub moon_body_z: [f32; 4],
    pub celestial_state: [f32; 4],
    // Precomputed per-frame celestial geometry, in scene space. The star pass
    // previously recomputed these camera-relative directions, apparent radii,
    // and the sidereal sin/cos pair per fragment; the padding slots of
    // moon_body_x/y/z carry (sidereal sine, sidereal cosine, sun-gate
    // threshold = cos(sun apparent radius * 40)). Moon-disc smoothstep edges
    // use the otherwise unused celestial_state.x and material_state.w lanes.
    pub celestial_sun_view: [f32; 4],
    pub celestial_moon_view: [f32; 4],
    pub material_state: [f32; 4],
}

/// Push constants of the per-star quads (`stars_points.vert`). The camera
/// basis is expressed in J2000 so the vertex shader only needs dot products.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StarFrame {
    pub view_right: [f32; 4],
    pub view_up: [f32; 4],
    pub view_forward: [f32; 4],
    pub projection_tangents: [f32; 4],
    pub canvas_rect: [f32; 4],
    pub viewport_rect: [f32; 4],
    pub params: [f32; 4],
    pub observer: [f32; 4],
    /// The Moon from the camera in J2000 and the cosine of its apparent
    /// radius: catalogue stars behind its disc are culled (w = 2: none).
    pub moon: [f32; 4],
}

/// The sky's daylight gate, as `sky_daylight_gate` in stars_textured.frag:
/// 1 when the Sun is at least 20 degrees below the camera's nadir horizon,
/// 0 from 5 degrees below it. `sun` is the Earth-scene Sun (Y-mirrored, as
/// the sky shader reads it).
pub fn sky_daylight_gate(camera: [f32; 3], sun: [f32; 3]) -> f32 {
    let dot: f32 = (0..3).map(|i| camera[i] * sun[i]).sum();
    let length = |v: [f32; 3]| v.iter().map(|c| c * c).sum::<f32>().sqrt();
    let cosine = dot / (length(camera) * length(sun)).max(1.0e-12);
    let t = ((cosine + 0.0872) / -0.2548).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `sky_gate` in stars_textured.frag: near the Earth the daylight gate,
/// from 3 to 6 Earth radii out the exposure itself (stars only at a night
/// exposure, EV 6-12 and up), so the sky beside a sunlit Moon is black.
pub fn sky_gate(camera: [f32; 3], sun: [f32; 3], preexposure: f32) -> f32 {
    let near_earth = sky_daylight_gate(camera, sun);
    let by_exposure = smoothstep(6.0, 12.0, preexposure.max(1.0e-6).log2());
    let distance = camera.iter().map(|c| c * c).sum::<f32>().sqrt() / SCENE_EARTH_RADIUS;
    let away = smoothstep(3.0, 6.0, distance);
    near_earth + (by_exposure - near_earth) * away
}

/// The Moon's centre in the camera's (longitude-mirrored) scene frame and
/// its radius, scene units.
pub fn moon_scene_sphere(uniforms: &FrameUniforms) -> ([f32; 3], f32) {
    let m = uniforms.moon_direction;
    let length = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt().max(1.0e-6);
    let distance = uniforms.moon_distance_earth_radii.max(1.0) * SCENE_EARTH_RADIUS / length;
    ([m[0] * distance, -m[1] * distance, m[2] * distance], uniforms.moon_radius_earth_radii.max(1.0e-4) * SCENE_EARTH_RADIUS)
}

impl StarFrame {
    pub fn from_uniforms(uniforms: FrameUniforms, viewport: LogicalRect, physical_width: u32, scene_width: u32, body_selector: f32, preexposure: f32) -> Self {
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
    pub fn from_uniforms(uniforms: FrameUniforms, viewport: LogicalRect, body_selector: f32) -> Self {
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

pub fn mirror_earth_texture_longitude(direction: [f32; 3]) -> [f32; 3] {
    [direction[0], -direction[1], direction[2]]
}

#[cfg(test)]
pub fn projected_sphere_half_ndc(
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
pub fn projected_sphere_rect(uniforms: &FrameUniforms, centre: [f32; 3], radius: f32) -> Option<[f32; 4]> {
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

/// Camera auto-exposure, like an ISS photographer's: sunlit scenes, even
/// dark ocean, are shot near one "sunny 16" exposure (pre-exposure 1-1.9); night
/// series are long high-ISO exposures that render moonlit cloud nearly as
/// bright as daylight while city lights saturate (Earth Observation night
/// frames are ~15-19 stops above day frames).
pub struct ExposureController {
    pub ev: f32,
    pub target_ev: f32,
    pub last_update: Option<Instant>,
    pub snap_frames: u32,
    /// Frames after a cut whose meter reading still describes the view
    /// before it.
    pub stale_frames: u32,
    pub frame: u32,
    /// After a cut, allow fast closing while delayed meter frames settle.
    /// Otherwise a last night-class key in snap_frames can strand a new
    /// twilight view several stops too bright behind the continuous limiter.
    pub cut_settle_seconds: f32,
    /// While the user steers the camera (drag, look/fly keys, zoom) the
    /// subject itself changes: adapt at the camera's own pace, not the
    /// twilight limiter's, which took ~35 s to open onto the night side and
    /// left a pan from night onto dusk-lit ground up to 15 stops too bright.
    pub steering_seconds: f32,
    /// The night series' own exposure (EV, at most 16) and its target.
    pub night_ev: f32,
    pub night_target_ev: f32,
    /// The sunrise arc as last classified (`sunrise_in_view` with hysteresis).
    pub sunrise: bool,
    /// Another body than the Earth is the subject, under this much sunlight
    /// (relative to 1 AU): exposed as a photographer would there, sunny 16
    /// scaled by the sunlight (log2 of 1/irradiance stops: Jupiter +4.7,
    /// Neptune +9.8) with up to 1.5 stops more for a dark subject and one
    /// less for a snow-bright one (the photographer's snow rule: Enceladus,
    /// Europa, Venus's clouds, which at sunny 16 clipped white). Metered
    /// to the day key outright, dark Mercury came out white like Venus.
    pub planet: Option<f32>,
    /// On a flight between two bodies: how far the camera has opened up to
    /// the stars, from 0 (one of them fills the view and is exposed for) to
    /// 1 (both are points).
    pub flight: Option<f32>,
}

impl ExposureController {
    pub const DAY_LUMINANCE_LOG2: f32 = -1.32; // 85th percentile of a sunlit scene ~0.4
    pub const ADAPTATION: f32 = 1.0;
    pub const MIN_EV: f32 = -1.5;
    pub const MAX_EV: f32 = 19.0;
    pub const TIME_CONSTANT_S: f32 = 0.9;

    pub fn new() -> Self {
        Self { ev: 0.0, target_ev: 0.0, last_update: None, snap_frames: 4, stale_frames: 0, frame: 0, cut_settle_seconds: 2.0, steering_seconds: 0.0,
            night_ev: Self::NIGHT_SERIES_EV, night_target_ev: Self::NIGHT_SERIES_EV, sunrise: false, planet: None, flight: None }
    }

    /// Daylight scenes, even dark ocean, are shot near the "sunny 16"
    /// exposure: within this many stops of the day key the camera opens up
    /// by only part of the deficit (a low Sun or open ocean is lifted as
    /// the footage's auto exposure does, and stays darker than noon desert).
    pub const DAY_LATITUDE_STOPS: f32 = 1.5;
    /// The Moon's exposure, a stop over the Earth's sunny-16 day key (EV 0).
    pub const MOON_EV: f32 = 1.0;
    /// Between the planets, with both of them points: a star field exposure
    /// (the sky gate opens from EV 6 to 12).
    pub const DEEP_SPACE_EV: f32 = 13.0;
    /// Stops between the day key and the crew's Moon exposure at their key.
    pub const MOON_KEY_OFFSET: f32 = 2.88;
    pub const DAY_COMPENSATION: f32 = 0.6;
    pub const DAY_MAX_LIFT_STOPS: f32 = 0.9;
    /// Beyond that latitude a sunlit key (a low Sun, dusk) opens up by half
    /// its deficit: the footage's camera keeps near the day exposure while
    /// the ground darkens (L 0.12 -> 0.03-0.05 at dusk), where full
    /// compensation lifted a dusk view to daylight (L 0.10 with the Sun 3
    /// degrees up at nadir). A night key still opens fully, and a key
    /// partly raised by a crescent in between (`MeterReading::sunlit`).
    pub const DUSK_COMPENSATION: f32 = 0.5;

    /// The night series' exposure ceiling: EV 16, unless the night side's
    /// own key needs less.
    pub const NIGHT_SERIES_EV: f32 = 16.0;

    /// With the Sen look the day lift is off: Sen's live ISS camera holds
    /// its daylight exposure as the Sun sinks (07 Nov 09:33 UTC, Sun 13
    /// degrees up: its frame matched ours at the high-Sun exposure, where
    /// the 0.9-stop lift left ours 1.5x brighter than Sen's).
    pub fn day_compensation() -> f32 {
        if sen_exposure() { 0.0 } else { Self::DAY_COMPENSATION }
    }

    pub fn target_for(log2_luminance: f32, sunlit: f32, city: f32) -> f32 {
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
    pub fn contrast(&self) -> f32 {
        1.22 + Self::NIGHT_EXTRA_CONTRAST * self.night_weight()
    }

    /// How far the exposure is into the night series (EV 4 -> 12, eased):
    /// post.frag's night-only grading (lamp colours kept, cores held below
    /// clipping) follows it, sent as the fraction above 1 of the grade lane.
    pub fn night_weight(&self) -> f32 {
        let night = ((self.ev - 4.0) / 8.0).clamp(0.0, 1.0);
        night * night * (3.0 - 2.0 * night)
    }

    pub const NIGHT_EXTRA_CONTRAST: f32 = 0.0;

    /// Light adaptation (toward a lower exposure) is fast, as for the eye
    /// and a camera's highlight protection; dark adaptation keeps the slow
    /// constant. Symmetric easing left the daylit Earth white for seconds
    /// after a look at the night sky (EV 17 -> 0 at ~1 stop per second).
    pub const LIGHT_TIME_CONSTANT_S: f32 = 0.12;
    pub const MAX_OVEREXPOSURE_STOPS: f32 = 1.5;
    // At the twilight/night metering boundary the decoded key can fall by
    // several stops in one frame. A camera opening onto darkness should
    // not visibly jump with that classification. Keep the existing easing
    // near the target, but bound changes during a continuous twilight shot.
    // Explicit camera/time cuts still snap to their newly metered exposure.
    pub const MAX_TWILIGHT_STOPS_PER_S: f32 = 0.5;
    // A key within the ordinary day lift plus highlight-protection latitude
    // is bright enough to require fast closing instead of twilight easing.
    pub const TWILIGHT_MIN_EV: f32 = Self::DAY_MAX_LIFT_STOPS + Self::MAX_OVEREXPOSURE_STOPS;
    // Unlimited adaptation outlasts the steering input by this much: ~2
    // dark-adaptation time constants, so a pan ends near its new exposure.
    pub const STEERING_HOLD_S: f32 = 2.0;

    pub fn steer(&mut self) {
        self.steering_seconds = Self::STEERING_HOLD_S;
    }

    /// A cut to another view. The readings of the next frames were metered
    /// on the old view: a night exposure carried into a daylit view was a
    /// white flash. Until the new view has been metered the cut is shown at
    /// the daylight exposure, where sunlit ground is right or dark and the
    /// night side (which has its own exposure) looks as it will.
    pub fn cut(&mut self) {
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

    pub fn update(&mut self, reading: Option<MeterReading>, sun_cap: Option<f32>, sunrise_in_view: bool, now: Instant) {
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
    pub fn fly(&mut self, subject: f32, stars: f32, now: Instant) {
        let dt = self.last_update.map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32());
        self.last_update = Some(now);
        self.snap_frames = 0;
        let ease = 1.0 - (-dt / Self::LIGHT_TIME_CONSTANT_S).exp();
        self.ev += (subject + (Self::DEEP_SPACE_EV - subject) * stars - self.ev) * ease;
        self.night_ev += (self.night_target_ev - self.night_ev) * ease;
        self.frame = self.frame.wrapping_add(1);
    }

    pub fn converging(&self) -> bool {
        self.snap_frames > 0 || (self.target_ev - self.ev).abs() > 0.03
    }
}

/// The Sun on or up to 10 degrees above the Earth's limb (half set counts),
/// in or near the frame: the sunrise and sunset arc, which the meter then
/// exposes for (post.rs `band_log2`). Before sunrise the footage keeps the
/// night exposure, aurora and lights bright beside the blue limb. The uniforms' Sun has the opposite Y
/// sign to the camera vectors (the shader frame mirrors it).
pub fn sunrise_in_view(uniforms: &FrameUniforms) -> bool {
    sunrise_in_view_within(uniforms, 0.0, 0.0)
}

/// `sunrise_in_view` with the window widened by `extra_reach` (radians off
/// the axis) and `extra_limb` (degrees over the limb at either end).
pub fn sunrise_in_view_within(uniforms: &FrameUniforms, extra_reach: f64, extra_limb: f64) -> bool {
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
pub fn disc_visibility(camera_km: [f64; 3], direction: [f64; 3], angular_radius: f64, air: bool) -> ([f64; 3], [f64; 3]) {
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

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VtParams {
    pub base_dimensions_mip_count_enabled: [u32; 4],
    pub page_table_dimensions_slots_tile_size: [u32; 4],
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
    pub slots: Vec<VtSlotState>,
    pub last_used: Vec<u64>,
    pub clock: u64,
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

    pub fn cancel_pending(&mut self, slot: u32, key: TileKey, evicted: Option<TileKey>) {
        if let Some(state) = self.slots.get_mut(slot as usize) {
            *state = evicted.map(VtSlotState::Resident).unwrap_or(VtSlotState::Free);
            if matches!(*state, VtSlotState::Resident(_)) {
                self.last_used[slot as usize] = self.clock;
            }
        }
        let _ = key;
    }
}

/// Levels of the static layers that stream (32K, 16K, 8K); coarser ones are
/// the resident tails.
/// Width of the static layers' resident tails (tools/earth-bake static-vt,
/// tools/night-viirs-bake): the virtual texture streams every finer level,
/// three at 32768 wide, four at 65536.
pub const STATIC_TAIL_WIDTH: u32 = 4096;

/// Never ask for more tiles than the pool holds. Past it every upload
/// evicted a tile still on screen, which the next feedback asked for again:
/// the night lights over a zoomed India swapped between sharp and blurry
/// chunks. The least-covered tiles (`requests` sorted by coverage, coarse
/// parents first) wait; their area keeps the next coarser level, steadily.
pub fn fit_requests_to_slots(requests: &mut Vec<TileRequest>, slots: usize) {
    requests.truncate(slots.saturating_sub(slots / 10).max(1));
}

pub fn static_vt_mips(layer: LayerDescriptor) -> u16 {
    let levels = (layer.base_width / STATIC_TAIL_WIDTH).max(1).ilog2() as u16;
    layer.mip_count.min(levels.max(1))
}

/// Frames between CPU feedback passes when the view moves smoothly.
pub const VT_FEEDBACK_INTERVAL: u64 = 6;

pub fn key_page(layer: LayerDescriptor, key: TileKey) -> (u32, u32) {
    let (tiles_x, tiles_y) = layer.tile_grid(key.mip).unwrap_or((1, 1));
    (key.x.min(tiles_x.saturating_sub(1)), key.y.min(tiles_y.saturating_sub(1)))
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

/// Per-frame camera state shared by every output.
#[derive(Clone, Copy)]
pub struct CameraSettings {
    pub preexposure: f32,
    /// The night series' exposure in EV (ExposureController::night_ev),
    /// packed beside the weather flag (`night_lane`).
    pub night_ev: f32,
    pub post: PostFrame,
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
pub const AURORA_GAIN: f32 = 150.0;

pub const AURORA_MOONLIT_REFERENCE: f32 = 8.4e-9;

/// Bit of `material_state.x`: the max look's aurora layers hold this picture's.
pub const AURORA_DRAWN: f32 = 4096.0;

/// The geomagnetic pole in the shaders' frame, how far from it the oval comes
/// (sine) and the height the curtains end at, as in unreal_aurora.glsl.
pub const AURORA_DIPOLE: [f32; 3] = [0.04677, 0.15109, 0.98741];

pub const AURORA_REACH: f32 = 0.49;

pub const AURORA_TOP_KM: f32 = 321.0;

/// Whether the max look's aurora can be in a picture taken from `camera`: over
/// the night side (`unreal_aurora_recorded`), with a part of either oval above
/// the horizon. Without one the picture skips the aurora's pass.
pub fn aurora_in_view(camera: [f32; 3], sun: [f32; 3]) -> bool {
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

pub fn aurora_display_gain(nadir_moonlight: f32) -> f32 {
    (AURORA_GAIN / (1.0 + nadir_moonlight.max(0.0) / AURORA_MOONLIT_REFERENCE)).max(2.0)
}

/// Moonlight at the camera's nadir from a shader frame, as the shader sees
/// it (moonlight_scale x the Moon's elevation there).
pub fn nadir_moonlight(frame: &ShaderFrame) -> f32 {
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
pub const NIGHT_SIDE_SCALE: f32 = 0.7;

pub fn night_side_scale(night_ev: f32) -> f32 {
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
pub const NIGHT_HOLD: f32 = 1.4;

/// The hold before 2026-11-06 (EV 17.5), which the aurora keeps.
pub const AURORA_NIGHT_HOLD: f32 = 2.8;

/// material_state.y: the night side's display gain over the camera's
/// exposure (earth_textured.frag night_gain), its sign the weather-valid
/// flag: the night series over the camera, held `NIGHT_HOLD` past it (as
/// lightning always was), times `night_side_scale`.
pub fn night_lane(weather_flag: f32, night_ev: f32, preexposure: f32) -> f32 {
    let ratio = (night_ev.exp2() / preexposure.max(1.0e-6)).clamp(1.0e-6, 1.0e9);
    let gain = ratio.max(1.0) * (NIGHT_HOLD * ratio).min(1.0) * night_side_scale(night_ev);
    if weather_flag > 0.5 { gain } else { -gain }
}

/// The aurora rides on the night gain (earth_textured.frag night_sky) but
/// keeps the display brightness it was calibrated with: this factor on its
/// lane undoes the night-side scale and the lower hold.
pub fn aurora_night_compensation(night_ev: f32, preexposure: f32) -> f32 {
    let ratio = (night_ev.exp2() / preexposure.max(1.0e-6)).clamp(1.0e-6, 1.0e9);
    (AURORA_NIGHT_HOLD * ratio).min(1.0) / ((NIGHT_HOLD * ratio).min(1.0) * night_side_scale(night_ev))
}

/// Display-relative strength of the Sun's lens glare (see `camera_settings`).
pub const SUN_GLARE: f64 = 0.12;

/// EARTH_NATIVE_LOOK: unset or `sen`, Sen's live ISS camera (its daytime
/// colour grade in post.frag and its exposure, see `day_compensation`);
/// `physical`, the raw-camera / EPIC colours and exposure of before;
/// `sen-ungraded`, Sen's exposure without the grade (to fit the grade).
pub fn look_mode() -> &'static str {
    static LOOK: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LOOK.get_or_init(|| match std::env::var("EARTH_NATIVE_LOOK").as_deref() {
        Ok("physical") => "physical".to_owned(),
        Ok("sen-ungraded") => "sen-ungraded".to_owned(),
        _ => "sen".to_owned(),
    })
}

/// The daytime Sen grade of the camera stage (post.frag).
pub fn sen_look() -> bool {
    look_mode() == "sen"
}

/// Sen's exposure behaviour (no day lift).
pub fn sen_exposure() -> bool {
    look_mode() != "physical"
}

/// Pre-exposure of the standalone IncredibleEarth80K max-realism look
/// (manual exposure matching UE5's Sun 13 lux / f/4 / EV bias 9).
pub const UNREAL_PREEXPOSURE: f32 = 1.92;

pub fn unreal_preexposure() -> f32 {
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
pub fn moonlight_share(uniforms: &FrameUniforms) -> f64 {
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
pub fn max_look_moon_halo(uniforms: &FrameUniforms, frame: &ShaderFrame, visible: [f64; 3]) -> [f32; 4] {
    let camera = uniforms.camera_position;
    let length = camera.iter().map(|c| c * c).sum::<f32>().sqrt().max(1.0e-6);
    let sun_height = (0..3).map(|c| camera[c] / length * frame.celestial_sun_view[c]).sum::<f32>();
    let night = 1.0 - smoothstep(-0.12, 0.02, sun_height);
    let small = 1.0 - smoothstep(0.02, 0.06, frame.celestial_moon_view[3]);
    let strength = moonlight_share(uniforms).powf(0.3) * f64::from(night * small);
    [visible[0] * strength, visible[1] * strength, visible[2] * strength, 1.0].map(|v| v as f32)
}

pub fn camera_settings(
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
pub fn moon_meter(uniforms: &FrameUniforms, viewport: LogicalRect, earth: bool) -> Option<MoonMeter> {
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
    Some(MoonMeter {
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
pub fn disc_uncovered(back: [f32; 4], front: [f32; 4]) -> f64 {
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

/// Validate the opt-in scene scale without accepting NaN, infinities or a
/// larger-than-output allocation. Missing/invalid values preserve native size.
pub fn parse_render_scale(value: Option<&str>) -> f32 {
    value.and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && (0.5..=1.0).contains(value))
        .unwrap_or(1.0)
}

pub fn scaled_render_extent(output: vk::Extent2D, scale: f32) -> vk::Extent2D {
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
pub fn scale_scene_coordinates(frame: &mut ShaderFrame, output: vk::Extent2D, scene: vk::Extent2D) {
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
pub fn scaled_render_scissor(rect: vk::Rect2D, output: vk::Extent2D, scene: vk::Extent2D) -> vk::Rect2D {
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

/// True when the opaque Earth sphere strictly covers every pixel of `viewport`
/// and the Moon cannot sit in front of the Earth (allows skipping both star passes).
pub fn earth_covers_viewport(uniforms: &FrameUniforms, viewport: LogicalRect) -> bool {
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

/// The part of an output's `extent` the drawn body can touch.
pub fn body_scissor(uniforms: &FrameUniforms, area: LogicalRect, extent: vk::Extent2D, body_selector: f32) -> Option<vk::Rect2D> {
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
    let [left, right, top, bottom] = projected_sphere_rect(uniforms, [0.0; 3], scissor_radius)?;
    let local_left = ((left - area.x) / area.width * extent.width as f32)
        .floor()
        .clamp(0.0, extent.width as f32) as u32;
    let local_right = ((right - area.x) / area.width
        * extent.width as f32)
        .ceil()
        .clamp(0.0, extent.width as f32) as u32;
    let local_top = ((top - area.y) / area.height * extent.height as f32)
        .floor()
        .clamp(0.0, extent.height as f32) as u32;
    let local_bottom = ((bottom - area.y) / area.height
        * extent.height as f32)
        .ceil()
        .clamp(0.0, extent.height as f32) as u32;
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

// ---------------------------------------------------------- the other worlds --

/// At most this many bodies a frame (the planets, the brightest moons,
/// dwarf planets and asteroids in view, brightest first).
pub const MAX_BODY_POINTS: usize = 64;

/// One body as the camera sees it, in the scene frame.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct BodyPoint {
    /// Unit direction from the camera; w: angular radius (radians).
    pub direction_radius: [f32; 4],
    /// Unit direction from the body to the Sun; w: its distance from the
    /// camera in the drawn body's scene units (what is in front of what).
    pub sun_direction: [f32; 4],
    /// rgb: the sunlit disc's radiance at normal incidence (Lambert albedo
    /// x colour x sunlight at the body, in the renderer's units); w: the
    /// whole disc's irradiance at the camera, in sunlight-at-1-AU units.
    pub radiance_flux: [f32; 4],
}

/// The body the body pass draws, for the bodies earth.frag has no
/// built-in branch for (ids 9 and up: the Sun, Pluto, moons, dwarf
/// planets, asteroids): its shape, light and the bodies that shade it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct DrawnBody {
    /// x: b/a, y: c/a (triaxial radii over the equatorial a); z: the true
    /// (Lambert-equivalent) albedo the map is scaled to; w: Minnaert's k,
    /// or <= 0 for Lunar-Lambert.
    pub shape: [f32; 4],
    /// x: 1 when a map is resident (else the mean albedo and colour; a
    /// grey map is tinted by `colour`, earth.frag); y: the fitted icy
    /// law's A on the brightest terrain (0: other laws); z: 1 to draw it
    /// emissive (the Sun); w: 1 when a relief map is resident.
    pub look: [f32; 4],
    /// rgb: the body's mean colour (linear, luminance 1); w: the fitted
    /// icy law's phase coefficient per degree.
    pub colour: [f32; 4],
    /// Up to four bodies that can eclipse it (its planet, or a planet's
    /// big moons): xyz centre relative to the drawn body's centre in its
    /// scene units (its radius is 0.78), w radius in the same units (0:
    /// none).
    pub occluders: [[f32; 4]; 4],
    /// Light from its planet on it (planetshine): xyz unit direction to
    /// the planet (scene frame), w the planet's irradiance there in
    /// sunlight-at-1-AU units (0: none).
    pub shine: [f32; 4],
    /// rgb: the planet's colour (luminance 1); w: unused.
    pub shine_colour: [f32; 4],
    /// Haze around the globe (`Body::haze`): x normal optical depth at
    /// 550 nm, y scale height and z top over the radius, w the
    /// Henyey-Greenstein g; x 0: none.
    pub haze: [f32; 4],
    /// rgb: Minnaert's k for red, green, blue (`Body::limb`); w: unused.
    pub limb: [f32; 4],
}

/// At most this many globes are drawn beside the drawn body.
pub const MAX_GLOBES: usize = 2;

/// Another globe near enough to show its map: the planet seen from its moon,
/// and in a flight both its ends. The body pass draws it like the drawn body
/// (same shader, its own frame), so which of them is "the drawn body" makes
/// no difference to the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct Globe {
    /// `Body::id`; 0 (the Earth): none.
    pub id: f32,
    /// The camera from its centre, in its scene units (its radius is 0.78).
    pub camera_position: [f32; 3],
    /// Its Sun and its axes, as `FrameUniforms` has the drawn body's.
    pub sun_direction: [f32; 3],
    pub sun_distance_earth_radii: f32,
    pub world_to_fixed: [[f32; 3]; 3],
    pub look: DrawnBody,
    /// A length in its scene units over the same length in the drawn body's.
    pub units: f32,
    /// It hides the drawn body where they overlap, not the other way round.
    pub in_front: bool,
}

impl Globe {
    /// The frame it is drawn with, in place of the drawn body.
    pub fn uniforms(&self, uniforms: &FrameUniforms) -> FrameUniforms {
        FrameUniforms {
            camera_position: self.camera_position,
            camera_distance: self.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt(),
            sun_direction: self.sun_direction,
            sun_distance_earth_radii: self.sun_distance_earth_radii,
            moon_world_to_body: self.world_to_fixed,
            live_cloud_unreal: false,
            ..*uniforms
        }
    }

    pub fn body(&self) -> Option<crate::body::Body> {
        (self.id >= 1.0).then(|| crate::body::Body::from_index(self.id as usize)).flatten()
    }

    /// Its angular radius as the camera sees it.
    pub fn angular_radius(&self) -> f32 {
        let distance = self.camera_position.iter().map(|c| c * c).sum::<f32>().sqrt();
        (crate::camera::SCENE_EARTH_RADIUS / distance.max(1.0e-9)).min(1.0).asin()
    }
}

/// The uniform block's layout (std140: arrays of vec4 only).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BodyPointsBlock {
    pub count: [u32; 4],
    pub points: [BodyPoint; MAX_BODY_POINTS],
    pub drawn: DrawnBody,
}

// ---------------------------------------------------------- the camera stage --

/// Push constants of `post.frag`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PostFrame {
    /// x: log-space contrast of the grade, y: grade strength (1 Earth, 0 other bodies
    /// planet presentation), z: frame seed, w: sensor noise at mid-grey.
    pub tone: [f32; 4],
    /// tan half-FOV x/y, optical centre x/y in canvas units.
    pub projection: [f32; 4],
    pub canvas: [f32; 4],
    pub viewport: [f32; 4],
    /// Camera-space direction (right, up, forward) and angular radius.
    pub sun: [f32; 4],
    /// Unoccluded-and-transmitted solar irradiance reaching the lens,
    /// pre-exposed, RGB; w = 1 when the Sun is in front of the camera.
    pub sun_light: [f32; 4],
    pub moon: [f32; 4],
    pub moon_light: [f32; 4],
    /// Camera-space direction to the Earth's centre and its angular radius
    /// (0: no limb antialiasing, another body or a pass without a scene).
    pub earth: [f32; 4],
    /// x: 1 stores display-encoded values (not an sRGB format), y: one step
    /// of what shows it, for the dither.
    pub finish: [f32; 4],
}

/// Scene-referred luminance statistics from one completed frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct MeterReading {
    /// log2 of the metering key: the 85th-percentile Earth luminance (exposure
    /// removed), in the renderer's units (white Lambertian under a zenith Sun
    /// = 1).
    pub log2_luminance: f32,
    /// Fraction of the frame the Earth and its air cover.
    pub coverage: f32,
    /// How far the key is sunlit or twilit Earth at its own 85th percentile
    /// (1), not a bright band, a crescent or the night side (0): the camera
    /// then opens up for only part of a deficit, as a low Sun and dusk
    /// darken the ground in the footage at one exposure. It fades over the
    /// first stop the highlight or crescent rule raises the key: a flag
    /// here closed the exposure by ~4 stops in one frame at dusk, when the
    /// last of a crescent's share left the frame.
    pub sunlit: f32,
    /// log2 key for a thin sunlit band far over the key (the sunrise and
    /// sunset arc), which the controller uses while the Sun is near the
    /// limb in front of the camera.
    pub band_log2: Option<f32>,
    /// Share of the key that is city light (0-1): a frame filled by a city
    /// is exposed for its lights, as a photographer does through a long lens.
    pub city: f32,
    /// log2 key of the night side alone and its city share, when the night
    /// side is a real part of the frame: the night series' own exposure
    /// (`night_gain` in earth_textured.frag) is held to it.
    pub night_log2: Option<f32>,
    pub night_city: f32,
    /// log2 key of the sunlit Moon alone and its share of the metering
    /// weight, when a near Moon is in frame (`MoonMeter`): the camera then
    /// exposes for it as a photographer does ("Looney 11"), its lit
    /// highlands where the Earth's day key would sit.
    pub moon: Option<(f32, f32)>,
}

/// One meter texel of the Earth: its scene luminance, its weight (coverage,
/// centre-weighted) and how much of its light is sunlit or twilit rather
/// than the night side's own (0-1).
pub struct MeterSample {
    pub luminance: f32,
    pub weight: f32,
    pub lit: f32,
    pub city: f32,
}

/// The key's share of the Earth's metering weight: the luminance at the
/// 85th percentile, averaged in stops over the 80th-90th so that it slides
/// instead of jumping when that percentile crosses from one kind of light
/// to another (twilight to night is ~3 stops between neighbouring texels).
/// Returns the key, how sunlit it is and its city-light share. `samples`
/// are sorted by luminance.
pub fn windowed_key(samples: &[MeterSample], total: f32) -> (f32, f32, f32) {
    const WINDOW: (f32, f32) = (0.80, 0.90);
    let (mut accumulated, mut log_sum, mut lit_sum, mut window_weight) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
    let mut city_sum = 0.0_f32;
    for sample in samples {
        let start = accumulated.max(WINDOW.0 * total);
        accumulated += sample.weight;
        let end = accumulated.min(WINDOW.1 * total);
        if end > start {
            let share = end - start;
            log_sum += share * sample.luminance.log2();
            lit_sum += share * sample.lit;
            city_sum += share * sample.city;
            window_weight += share;
        }
        if accumulated >= WINDOW.1 * total {
            break;
        }
    }
    if window_weight <= 0.0 {
        return samples.last().map_or((1.0, 1.0, 0.0), |s| (s.luminance, s.lit, s.city));
    }
    ((log_sum / window_weight).exp2(), lit_sum / window_weight, city_sum / window_weight)
}

/// Scene luminance above which a meter texel holds sunlit Earth: a tenth
/// of a percent of white under a zenith Sun, far over moonlit cloud
/// (~1e-6) and city lights, and still under a crescent at a low Sun.
pub const DAYLIGHT_FLOOR: f32 = 1.0e-3;

/// What the exposure meter's small picture of the Earth says: its `texels`
/// (red the scene's luminance, green the sunlit part of it, blue the city
/// lights', alpha the coverage), row by row.
///
/// Metering follows how the ISS photographs are exposed: for the lit part
/// of the scene. The key is the 85th percentile of the Earth's luminance
/// (area-weighted, mildly centre-weighted), so a half-lit globe or a
/// terminator view is exposed for daylight and the night side falls to
/// black, while an all-night view opens up for moonlight and lights.
/// Sunlit sky elements hold the exposure down only when they are a real
/// part of the frame (over 3 %, like the sunrise band from the ISS): a
/// thin lit limb around a night globe (~1 %), the Sun or the Moon
/// saturate like city lights, and the bloom compresses them (post.frag),
/// as the adapted eye sees the night side and the stars past them. The
/// 99th percentile used before kept a daylight exposure for that thin
/// rim. A frame without the Earth is a starfield.
///
/// The Earth's night side is drawn at an exposure of its own (EV 16,
/// `night_gain` in earth_textured.frag), so the camera's image cannot be
/// metered: no single factor undoes a texel that holds both twilight
/// and night light. The meter reads two small draws of the Earth in
/// scene luminance instead (post.rs `record_meter_begin`): red with the night
/// side at its own brightness, green without it, alpha the coverage.
/// No camera exposure enters them, so the target cannot chase it.
pub fn read_meter(texels: impl Iterator<Item = [f32; 4]>, width: usize, height: usize, preexposure: f32, moon: Option<&MoonMeter>,
    min_share: f32) -> Option<MeterReading> {
    let mut samples: Vec<MeterSample> = Vec::with_capacity(width * height);
    let mut whole_frame: Vec<f32> = Vec::with_capacity(width * height);
    let mut moon_samples: Vec<MeterSample> = Vec::new();
    let mut coverage = 0.0_f64;
    for (index, texel) in texels.enumerate() {
        // Overflowed half floats are the brightest texels in frame, not
        // missing data: skipping them once locked the meter at a night
        // exposure while twilight blew the frame out.
        let [total, sunlit, city, a] = texel.map(|value| if value.is_infinite() { 65504.0 } else { value });
        if total.is_nan() || sunlit.is_nan() || city.is_nan() || a.is_nan() {
            continue;
        }
        let mut a = a.clamp(0.0, 1.0);
        let (mut total, mut sunlit, mut city) = (total, sunlit, city);
        if let Some(moon) = moon {
            let (covered, lit, luminance) = moon.texel(index % width, index / width, width, height);
            if covered > 0.0 {
                // The Moon hides what is behind it; its night side is no
                // subject (black as the sky beside it, as the Earth's
                // airless night side below): only its sunlit part counts.
                // Counted, a dark Moon filling the view opened the camera
                // to a night exposure and the Earth beside it bloomed white.
                let keep = 1.0 - covered * moon.weight;
                let moon_light = luminance * moon.weight;
                total = total * keep + moon_light;
                sunlit = sunlit * keep + moon_light;
                city *= keep;
                a = a * keep + lit * moon.weight;
                if lit > 0.0 && luminance > DAYLIGHT_FLOOR * lit {
                    let x = ((index % width) as f32 + 0.5) / width as f32 - 0.5;
                    let y = ((index / width) as f32 + 0.5) / height as f32 - 0.5;
                    moon_samples.push(MeterSample { luminance: (luminance / lit).clamp(1.0e-12, 4.0),
                        weight: lit * moon.weight * (1.0 - (x * x + y * y)), lit: 1.0, city: 0.0 });
                }
            }
        }
        coverage += f64::from(a);
        whole_frame.push(total.clamp(1.0e-12, 4.0));
        if a < 0.25 {
            continue;
        }
        let x = ((index % width) as f32 + 0.5) / width as f32 - 0.5;
        let y = ((index / width) as f32 + 0.5) / height as f32 - 0.5;
        let centre = 1.0 - (x * x + y * y);
        let lit = if total > 0.0 { (sunlit / total).clamp(0.0, 1.0) } else { 0.0 };
        let city = if total > 0.0 { (city / total).clamp(0.0, 1.0) } else { 0.0 };
        samples.push(MeterSample { luminance: (total / a).clamp(1.0e-12, 4.0), weight: a * centre, lit, city });
    }
    let coverage = (coverage / (width * height) as f64) as f32;
    whole_frame.sort_by(|a, b| a.total_cmp(b));
    let p97 = whole_frame
        .get(((whole_frame.len() as f32 * 0.97) as usize).min(whole_frame.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0);
    // The band keeps its colours (orange, white, blue) at ~1.5 stops
    // over the key; at 3 stops over it was a featureless white arc.
    let highlight = if p97 > 2.0e-3 { p97 / 3.0 } else { 0.0 };
    let p995 = whole_frame
        .get(((whole_frame.len() as f32 * 0.995) as usize).min(whole_frame.len().saturating_sub(1)))
        .copied()
        .unwrap_or(0.0);
    let total: f32 = samples.iter().map(|s| s.weight).sum();
    let moon_total: f32 = moon_samples.iter().map(|s| s.weight).sum();
    let moon = (moon_total > 0.0 && total > 0.0).then(|| {
        moon_samples.sort_by(|a, b| a.luminance.total_cmp(&b.luminance));
        (windowed_key(&moon_samples, moon_total).0.log2(), (moon_total / total).clamp(0.0, 1.0))
    });
    // A near Moon in frame is a subject however little of it shows.
    if total < min_share * (width * height) as f32 && moon.is_none() {
        // No Earth in frame: the sky has a fixed brightness, so keep
        // the exposure (no flash when the Earth comes back into view).
        return None;
    }
    samples.sort_by(|a, b| a.luminance.total_cmp(&b.luminance));
    // Meter the lit part: an airless night side is black, and with a
    // crescent it took the 85th percentile, so the exposure opened up
    // until the crescent was a white blot. Sunlit light under ~1/500 of
    // the brightest lit percent is not part of the subject (eased over
    // two stops and over 40-60 % sunlit, so no texel drops out at
    // once). The Earth's night side (moonlight, cities, aurora) is a
    // subject in its own right: it stays, and outweighs a thin twilight
    // arc as the night footage's exposure does, with the arc blooming
    // over it.
    let lit: Vec<f32> = samples.iter().filter(|s| s.lit >= 0.5).map(|s| s.luminance).collect();
    if let Some(&reference) = lit.get((lit.len() * 99 / 100).min(lit.len().saturating_sub(1))) {
        let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
        for sample in &mut samples {
            // Only texels mostly sunlit are judged: the night side under
            // a little sunlit high air stays a subject (weighted by its
            // sunlit share, the aurora view at 1500 km lost a fifth of
            // its night texels and was metered for the limb, +0.7 EV).
            let sunlit = smooth(((sample.lit - 0.4) / 0.2).clamp(0.0, 1.0));
            let bright = smooth(((sample.luminance / (reference * 1.0e-3)).log2() / 2.0).clamp(0.0, 1.0));
            sample.weight *= 1.0 - sunlit * (1.0 - bright);
        }
    }
    let total: f32 = samples.iter().map(|s| s.weight).sum();
    // A thin arc may bloom over the night side, but a crescent that is a
    // real part of the globe is the subject: from 1.5 % of the Earth's
    // area to 4 % its median is held to ~1.5 stops over the key. The
    // night key alone once put a wide crescent at EV 17, a white blot.
    // Daylight is found by brightness over the whole frame: a thin
    // crescent falls mostly in meter texels it shares with the night
    // side, which read under the coverage cut (8 of 217 Earth texels for
    // a crescent of ~5 %).
    let daylit = &whole_frame[whole_frame.partition_point(|&l| l < DAYLIGHT_FLOOR)..];
    let earth_texels = coverage * (width * height) as f32;
    let lit_share = if earth_texels > 0.0 { daylit.len() as f32 / earth_texels } else { 0.0 };
    let crescent = daylit.get(daylit.len() / 2).map_or(0.0, |median| median / 2.8);
    let blend = ((lit_share - 0.015) / 0.025).clamp(0.0, 1.0);
    let (key, key_lit, key_city) = windowed_key(&samples, total);
    // The night side's own key, from the texels weighted by how far
    // they are not sunlit: the sunrise band is judged against it while
    // the night side holds most of the frame, so a bright sunlit air
    // band over a night limb stays a band (a thin coloured line beside
    // the Sun) rather than becoming the subject.
    let night_samples: Vec<MeterSample> = samples.iter()
        .map(|s| MeterSample { luminance: s.luminance, weight: s.weight * (1.0 - s.lit), lit: 0.0, city: s.city })
        .collect();
    let night_total: f32 = night_samples.iter().map(|s| s.weight).sum();
    let night_key = (night_total > 0.0).then(|| windowed_key(&night_samples, night_total));
    let band_reference = match night_key {
        Some((night, ..)) if night_total > 0.5 * total => night.min(key),
        _ => key,
    };
    // A thin sunlit band ten stops and more over the key: the twilight
    // arc at sunrise and sunset in a frame metered for the night side.
    // Exposed only once it filled 3 % of the frame, the arc sat 2^5-2^7
    // over white, a thick white band that swallowed the Sun. The meter's
    // texels each average ~30x30 pixels, so a band a few pixels thick
    // reads several times dimmer than it is: its brightest half percent
    // is held at the key, which leaves the arc's core a few stops over
    // white and its outer layers coloured, a thin line as in ISS
    // footage. The controller applies it only with the Sun near the
    // limb in view: a twilit limb in a night view stays overexposed, as
    // the footage's night exposure keeps the aurora and lights bright.
    let band = if p995 > 1024.0 * band_reference { p995 } else { 0.0 };
    if std::env::var_os("EARTH_NATIVE_METER_DEBUG").is_some() {
        eprintln!("meter: moon={moon:?} pre={preexposure:.3e} key={key:.3e} lit={key_lit:.2} p97={p97:.3e} highlight={highlight:.3e} p995={p995:.3e} band={band:.3e} lit_share={lit_share:.3} crescent={crescent:.3e} blend={blend:.2} earth_weight={total:.1} texels={}", width * height);
    }
    let metered = key;
    // Log-space blend: a partial share closes down by part of the stops.
    let key = key.max(highlight);
    let key = if crescent > key { key * (crescent / key).powf(blend) } else { key };
    Some(MeterReading {
        log2_luminance: key.log2(),
        coverage,
        sunlit: (key_lit * (1.0 - (key / metered).log2())).clamp(0.0, 1.0),
        band_log2: (band > key).then(|| band.log2()),
        city: key_city,
        // The night side's own key once it holds a tenth of the frame's
        // metering weight; under that it is a sliver beside the day.
        night_log2: night_key.filter(|_| night_total > 0.1 * total).map(|(night, ..)| night.log2()),
        night_city: night_key.map_or(0.0, |(.., city)| city),
        moon,
    })
}

/// The Moon as the exposure meter sees it, traced on the CPU from the
/// frame's geometry over the meter grid (4x4 rays a texel): it is drawn by
/// the star pass, outside the Earth's meter draws. Only a Moon over ~1
/// degree across counts, fully from ~3.4 degrees (as stars_textured.frag
/// stops compressing it): then it is the subject, and a view filled by it
/// (Orion 8 282 km from its centre) is exposed for its sunlit ground. The
/// small Moon seen from the Earth keeps out of the meter, as before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoonMeter {
    pub camera: [f32; 3],
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    /// tan of the half field of view (x, y).
    pub tan_half: [f32; 2],
    /// Projection centre and canvas size (global canvas units).
    pub focus: [f32; 2],
    pub canvas: [f32; 2],
    /// The output's viewport in global canvas units (x, y, width, height).
    pub viewport: [f32; 4],
    pub centre: [f32; 3],
    pub radius: f32,
    /// Unit vector from the Moon to the Sun.
    pub sun: [f32; 3],
    /// Sunlight at the Moon relative to 1 AU.
    pub sun_irradiance: f32,
    /// Share of a texel's Moon the meter takes (0-1, by apparent size).
    pub weight: f32,
}

impl MoonMeter {
    /// Moon-covered share of meter texel (x, y) of a `width` x `height`
    /// grid, the sunlit part of that share, and the luminance there
    /// premultiplied by the covered share, in the meter's units (white
    /// Lambertian under a zenith Sun at 1 AU = 1).
    pub fn texel(&self, x: usize, y: usize, width: usize, height: usize) -> (f32, f32, f32) {
        const SUBSAMPLES: usize = 4;
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (mut covered, mut lit, mut luminance) = (0.0_f32, 0.0_f32, 0.0_f32);
        for sy in 0..SUBSAMPLES {
            for sx in 0..SUBSAMPLES {
                let u = (x as f32 + (sx as f32 + 0.5) / SUBSAMPLES as f32) / width as f32;
                let v = (y as f32 + (sy as f32 + 0.5) / SUBSAMPLES as f32) / height as f32;
                let global = [self.viewport[0] + u * self.viewport[2], self.viewport[1] + v * self.viewport[3]];
                let ndc = [2.0 * (global[0] - self.focus[0]) / self.canvas[0], 2.0 * (self.focus[1] - global[1]) / self.canvas[1]];
                let ray = [0, 1, 2].map(|c| self.forward[c] + self.right[c] * ndc[0] * self.tan_half[0] + self.up[c] * ndc[1] * self.tan_half[1]);
                let length = dot(ray, ray).sqrt().max(1.0e-9);
                let ray = ray.map(|c| c / length);
                let to_centre = [0, 1, 2].map(|c| self.centre[c] - self.camera[c]);
                let along = dot(to_centre, ray);
                let perpendicular = [0, 1, 2].map(|c| to_centre[c] - ray[c] * along);
                let miss_squared = dot(perpendicular, perpendicular);
                if along <= 0.0 || miss_squared >= self.radius * self.radius {
                    continue;
                }
                let t = along - (self.radius * self.radius - miss_squared).sqrt();
                // The Earth (radius 0.78 at the origin) in front hides it.
                let b = dot(self.camera, ray);
                let disc = b * b - dot(self.camera, self.camera) + 0.78 * 0.78;
                if disc > 0.0 && -b - disc.sqrt() > 0.0 && -b - disc.sqrt() < t {
                    continue;
                }
                covered += 1.0;
                let point = [0, 1, 2].map(|c| self.camera[c] + ray[c] * t - self.centre[c]);
                let normal = point.map(|c| c / self.radius);
                let incidence = dot(normal, self.sun);
                if incidence <= 0.0 {
                    continue;
                }
                lit += 1.0;
                let emission = (-dot(normal, ray)).max(0.02);
                let phase = (-dot(self.sun, ray)).clamp(-1.0, 1.0).acos().to_degrees();
                luminance += 0.13 * self.sun_irradiance * moon_photometry(incidence, emission, phase);
            }
        }
        let n = (SUBSAMPLES * SUBSAMPLES) as f32;
        (covered / n, lit / n, luminance / n)
    }
}

/// Lunar-Lambert reflectance factor with the regolith's phase function, as
/// stars_textured.frag shades the Moon (moon_body.glsl).
pub fn moon_photometry(incidence: f32, emission: f32, phase_degrees: f32) -> f32 {
    let g = phase_degrees;
    let lommel = (1.0 - 0.019 * g + 2.42e-4 * g * g - 1.46e-6 * g * g * g).clamp(0.0, 1.0);
    let lighting = incidence * (1.0 + (2.0 / (incidence + emission) - 1.0) * lommel);
    let phase = 10f32.powf(-0.4 * 0.008 * g) * (1.0 + 0.4 * (-g / 6.9).exp());
    lighting * phase
}

// -------------------------------------------------- frames between pictures --

/// The three stills a moment is made of, and the next one being drawn.
pub const STILLS: usize = 4;

/// The sphere the ground and the clouds are moved on: between sea level and
/// the cloud tops (km). Both are then at most ~1.5 % off in distance from
/// the ISS, a tenth of a pixel where stills are six pixels apart.
pub const MIDDLE_HEIGHT_KM: f64 = 4.0;

/// Past the limb the depth fades to infinity between these heights (km):
/// the airglow's layer (~90 km) stays put, the stars above it only turn.
pub const SKY_FROM_KM: f64 = 110.0;

pub const SKY_AT_KM: f64 = 220.0;

pub const KM: f64 = SCENE_EARTH_RADIUS as f64 / 6378.137;

/// The resampling kernel's a (cubic convolution; -0.5 is Catmull-Rom), and
/// how much the stills are sharpened for it (post.frag `sharpened`: the share
/// of each neighbour taken away). Read between its pixels a still loses a
/// tenth of its detail at 0.34 cycles a pixel and a quarter at 0.42, on
/// average over the pixel grid; together the two keep it as sharp as a frame
/// drawn in full up to there.
pub const KERNEL_A: f64 = -0.62;

pub const SHARPEN: f32 = 0.0417;

/// The camera of a still or of a shown frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// The moment shown, in seconds on the caller's clock.
    pub at: f64,
    pub position: [f64; 3],
    pub forward: [f64; 3],
    pub right: [f64; 3],
    pub up: [f64; 3],
    pub tan_half_fov: [f64; 2],
    pub focus: [f64; 2],
    pub canvas: [f64; 2],
    /// How far right and down of its pixels' centres it sampled the scene.
    pub aside: [f64; 2],
}

pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Shot {
    pub fn new(at: f64, uniforms: &FrameUniforms) -> Self {
        let wide = |v: [f32; 3]| v.map(f64::from);
        Self {
            at,
            position: wide(uniforms.camera_position),
            forward: wide(uniforms.forward),
            right: wide(uniforms.right),
            up: wide(uniforms.up),
            tan_half_fov: [f64::from(uniforms.tan_half_fov_x), f64::from(uniforms.tan_half_fov_y)],
            focus: [f64::from(uniforms.focus_x), f64::from(uniforms.focus_y)],
            canvas: [f64::from(uniforms.canvas.width), f64::from(uniforms.canvas.height)],
            aside: [0.0; 2],
        }
    }

    /// The rectangle an output's picture covers when it is sampled `aside`.
    pub fn viewport(&self, viewport: LogicalRect, extent: vk::Extent2D) -> LogicalRect {
        LogicalRect {
            x: viewport.x + self.aside[0] as f32 * viewport.width / extent.width.max(1) as f32,
            y: viewport.y + self.aside[1] as f32 * viewport.height / extent.height.max(1) as f32,
            ..viewport
        }
    }

    /// Pixel (x, y) of an output looks along (`[0] + x [2]`, `[1] + y [3]`, 1).
    pub fn rays(&self, viewport: LogicalRect, extent: vk::Extent2D) -> [f64; 4] {
        let axis = |tangent: f64, canvas: f64| 2.0 * tangent / canvas.max(1.0e-6);
        let x = axis(self.tan_half_fov[0], self.canvas[0]);
        let y = axis(self.tan_half_fov[1], self.canvas[1]);
        [
            x * (f64::from(viewport.x) - self.focus[0]),
            y * (self.focus[1] - f64::from(viewport.y)),
            x * f64::from(viewport.width) / f64::from(extent.width.max(1)),
            -y * f64::from(viewport.height) / f64::from(extent.height.max(1)),
        ]
    }

    /// The other way: (x/z, y/z) in this camera is pixel `[0] + v [2]`, ...
    pub fn image(&self, viewport: LogicalRect, extent: vk::Extent2D) -> [f64; 4] {
        let [x, y, dx, dy] = self.rays(viewport, extent);
        [-x / dx - self.aside[0], -y / dy - self.aside[1], 1.0 / dx, 1.0 / dy]
    }

    /// Takes a direction in `from`'s camera, with one over its distance, to
    /// the pixel this picture has it at (rows of homogeneous x, y, w).
    pub fn pixel_of(&self, from: &Self, viewport: LogicalRect, extent: vk::Extent2D) -> [[f64; 4]; 3] {
        let travelled = [0, 1, 2].map(|c| from.position[c] - self.position[c]);
        let [x, y, z] = [self.right, self.up, self.forward]
            .map(|axis| [dot(axis, from.right), dot(axis, from.up), dot(axis, from.forward), dot(axis, travelled)]);
        let image = self.image(viewport, extent);
        let row = |v: [f64; 4], start: f64, scale: f64| [0, 1, 2, 3].map(|c| v[c] * scale + z[c] * start);
        [row(x, image[0], image[2]), row(y, image[1], image[3]), z]
    }
}

/// Where still number `n` samples the scene: a sequence whose neighbours,
/// taken two, three or four at a time, spread evenly over a pixel (the
/// plastic number's additive recurrence).
pub fn aside(n: u32) -> [f64; 2] {
    [0.754_877_666_246_692_7, 0.569_840_290_998_053_3].map(|step: f64| (0.5 + step * f64::from(n)).fract() - 0.5)
}

/// Push constants of `between.frag`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BetweenFrame {
    pub rays: [f32; 4],
    pub centre: [f32; 4],
    pub shell: [f32; 4],
    pub to_still: [[[f32; 4]; 3]; 3],
    pub share: [f32; 4],
    pub finish: [f32; 4],
}

/// How a swapchain wants its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Finish {
    /// The image stores display-encoded values (not an sRGB format).
    pub encoded: bool,
    /// One step of the display (1/255 or 1/1023): what the dither spreads.
    pub step: f32,
    /// Strength of the sensor noise at mid-grey: it belongs to the frame
    /// shown, not to the ground a still is moved with.
    pub grain: f32,
}

impl BetweenFrame {
    /// The frame `shown`, made of three stills by their shares.
    pub fn new(shown: &Shot, stills: [&Shot; 3], share: [f64; 3], viewport: LogicalRect, extent: vk::Extent2D, finish: Finish, seed: f32) -> Self {
        let narrow = |v: [f64; 4]| v.map(|c| c as f32);
        let radius = f64::from(SCENE_EARTH_RADIUS) + MIDDLE_HEIGHT_KM * KM;
        let centre = [shown.right, shown.up, shown.forward].map(|axis| -dot(axis, shown.position));
        let outside = (dot(shown.position, shown.position) - radius * radius).max(1.0e-9);
        Self {
            rays: narrow(shown.rays(viewport, extent)),
            centre: narrow([centre[0], centre[1], centre[2], outside]),
            shell: narrow([radius, (SKY_FROM_KM - MIDDLE_HEIGHT_KM) * KM, (SKY_AT_KM - MIDDLE_HEIGHT_KM) * KM, f64::from(seed)]),
            to_still: stills.map(|still| still.pixel_of(shown, viewport, extent).map(narrow)),
            share: narrow([share[0], share[1], share[2], KERNEL_A]),
            finish: [if finish.encoded { 1.0 } else { 0.0 }, finish.step, finish.grain, 0.0],
        }
    }
}

/// What a moment is made of: three stills, in time, and what each weighs
/// (a still with nothing beside it stands in for its neighbours at 0).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Around {
    pub stills: [usize; 3],
    pub share: [f64; 3],
}

impl Around {
    pub fn uses(&self, still: usize) -> bool {
        (0..3).any(|i| self.stills[i] == still && self.share[i] > 0.0)
    }
}

/// What one of an output's stills holds.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeldStill {
    /// What it shows; None before it is drawn or after `forget`.
    pub shot: Option<Shot>,
    /// Drawn whole, not only where windows left it visible.
    pub whole: bool,
    /// Its pixels were written at least once (they may then be kept).
    pub written: bool,
}

/// An output's stills, reused in turn.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeldStills(pub [HeldStill; STILLS]);

impl HeldStills {
    /// The pictures are stale (another view, another time): draw new ones.
    pub fn forget(&mut self) {
        self.0.iter_mut().for_each(|still| still.shot = None);
    }

    /// The first and the last moment the stills hold.
    pub fn span(&self) -> Option<(f64, f64)> {
        let times = || self.0.iter().filter_map(|still| still.shot.map(|shot| shot.at));
        Some((times().reduce(f64::min)?, times().reduce(f64::max)?))
    }

    /// A still may be drawn without taking one that `at` or a later moment
    /// needs.
    pub fn has_room(&self, at: f64) -> bool {
        self.around(at, f64::INFINITY).is_none_or(|around| (0..STILLS).any(|i| !around.uses(i)
            && self.0[i].shot.is_none_or(|shot| shot.at < at)))
    }

    /// The still to draw next: an unused one, else the oldest.
    pub fn next(&self) -> usize {
        (0..STILLS)
            .min_by(|&a, &b| {
                let at = |i: usize| self.0[i].shot.map_or(f64::NEG_INFINITY, |shot| shot.at);
                at(a).total_cmp(&at(b))
            })
            .unwrap_or(0)
    }

    pub fn drawn(&mut self, index: usize, shot: Shot, whole: bool) {
        self.0[index] = HeldStill { shot: Some(shot), whole, written: true };
    }

    /// The stills a moment is made of. Past the last one it is that one
    /// alone, up to `past` seconds after it. None: a new still is needed
    /// first.
    pub fn around(&self, at: f64, past: f64) -> Option<Around> {
        let mut shots: Vec<(usize, f64)> = self.0.iter().enumerate()
            .filter_map(|(i, still)| still.shot.map(|shot| (i, shot.at))).collect();
        shots.sort_by(|x, y| x.1.total_cmp(&y.1));
        // A hair of slack: a still made for exactly this moment counts.
        let slack = 1.0e-4;
        let (first, last) = (shots.first()?.1, shots.last()?.1);
        if at < first - slack || at > last + past.max(slack) {
            return None;
        }
        let nearest = (0..shots.len()).min_by(|&x, &y| (shots[x].1 - at).abs().total_cmp(&(shots[y].1 - at).abs()))?;
        let before = nearest.checked_sub(1).map(|i| shots[i]);
        let after = shots.get(nearest + 1).copied();
        let (still, time) = shots[nearest];
        // Where the moment lies between the points halfway to the still
        // before (-0.5) and to the one after (0.5).
        let step = if at >= time { after.map(|(_, then)| then - time) } else { before.map(|(_, then)| time - then) }
            .or_else(|| before.map(|(_, then)| time - then));
        let x = step.map_or(0.0, |step| ((at - time) / step.max(1.0e-6)).clamp(-0.5, 0.5));
        let (earlier, later) = (0.5 * (0.5 - x) * (0.5 - x), 0.5 * (0.5 + x) * (0.5 + x));
        let share = [if before.is_some() { earlier } else { 0.0 }, 0.0, if after.is_some() { later } else { 0.0 }];
        Some(Around {
            stills: [before.map_or(still, |(i, _)| i), still, after.map_or(still, |(i, _)| i)],
            share: [share[0], 1.0 - share[0] - share[2], share[2]],
        })
    }

    /// Every still in it was drawn whole.
    pub fn is_whole(&self, around: &Around) -> bool {
        (0..STILLS).all(|i| !around.uses(i) || self.0[i].whole)
    }

    /// The last still drawn whole, alone.
    pub fn whole(&self) -> Option<Around> {
        let whole = self.0.iter().enumerate().filter(|(_, still)| still.whole);
        let (last, _) = whole.filter_map(|(i, still)| still.shot.map(|shot| (i, shot.at))).max_by(|x, y| x.1.total_cmp(&y.1))?;
        Some(Around { stills: [last; 3], share: [0.0, 1.0, 0.0] })
    }
}
