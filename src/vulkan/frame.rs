//! Per-frame uniform data: the host-side `FrameUniforms` and the push-constant
//! blocks (`ShaderFrame`, `StarFrame`) derived from them.

use crate::camera::SCENE_EARTH_RADIUS;

use super::LogicalRect;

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
    pub camera_position: [f32; 3],
    pub camera_distance: f32,
    pub forward: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub canvas: LogicalRect,
    pub sun_direction: [f32; 3],
    pub moon_direction: [f32; 3],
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
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct ShaderFrame {
    pub(super) camera_position_distance: [f32; 4],
    pub(super) camera_forward: [f32; 4],
    pub(super) camera_right: [f32; 4],
    pub(super) camera_up: [f32; 4],
    pub(super) viewport_rect: [f32; 4],
    pub(super) canvas_rect: [f32; 4],
    pub(super) sun_direction: [f32; 4],
    pub(super) projection_tangents: [f32; 4],
    pub(super) celestial_distances: [f32; 4],
    pub(super) moon_body_x: [f32; 4],
    pub(super) moon_body_y: [f32; 4],
    pub(super) moon_body_z: [f32; 4],
    pub(super) celestial_state: [f32; 4],
    // Precomputed per-frame celestial geometry, in scene space. The star pass
    // previously recomputed these camera-relative directions, apparent radii,
    // and the sidereal sin/cos pair per fragment; the padding slots of
    // moon_body_x/y/z carry (sidereal sine, sidereal cosine, sun-gate
    // threshold = cos(sun apparent radius * 40)). Moon-disc smoothstep edges
    // use the otherwise unused celestial_state.x and material_state.w lanes.
    pub(super) celestial_sun_view: [f32; 4],
    pub(super) celestial_moon_view: [f32; 4],
    pub(super) material_state: [f32; 4],
}

/// Push constants of the per-star quads (`stars_points.vert`). The camera
/// basis is expressed in J2000 so the vertex shader only needs dot products.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct StarFrame {
    pub(super) view_right: [f32; 4],
    pub(super) view_up: [f32; 4],
    pub(super) view_forward: [f32; 4],
    pub(super) projection_tangents: [f32; 4],
    pub(super) canvas_rect: [f32; 4],
    pub(super) viewport_rect: [f32; 4],
    pub(super) params: [f32; 4],
    pub(super) observer: [f32; 4],
}

/// The sky's daylight gate, as `sky_daylight_gate` in stars_textured.frag:
/// 1 when the Sun is at least 20 degrees below the camera's nadir horizon,
/// 0 from 5 degrees below it. `sun` is the Earth-scene Sun (Y-mirrored, as
/// the sky shader reads it).
pub(super) fn sky_daylight_gate(camera: [f32; 3], sun: [f32; 3]) -> f32 {
    let dot: f32 = (0..3).map(|i| camera[i] * sun[i]).sum();
    let length = |v: [f32; 3]| v.iter().map(|c| c * c).sum::<f32>().sqrt();
    let cosine = dot / (length(camera) * length(sun)).max(1.0e-12);
    let t = ((cosine + 0.0872) / -0.2548).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl StarFrame {
    pub(super) fn from_uniforms(uniforms: FrameUniforms, viewport: LogicalRect, physical_width: u32, body_selector: f32) -> Self {
        // world = M * eqj, so a world-space basis vector b is M^T b in J2000.
        let m = uniforms.star_eqj_to_world;
        let to_eqj = |b: [f32; 3]| -> [f32; 3] {
            [0, 1, 2].map(|column| (0..3).map(|row| m[row][column] * b[row]).sum())
        };
        let (right, up, forward) = (to_eqj(uniforms.right), to_eqj(uniforms.up), to_eqj(uniforms.forward));
        let observer = to_eqj(uniforms.camera_position);
        let v = uniforms.star_aberration;
        let years = (uniforms.unix_seconds as f64 - crate::star_catalog::EPOCH_UNIX_SECONDS)
            / crate::star_catalog::SECONDS_PER_JULIAN_YEAR;
        // Earth only: the other bodies keep their sky (no atmosphere to gate).
        let gate = if body_selector == 0.0 {
            sky_daylight_gate(uniforms.camera_position, [uniforms.sun_direction[0], -uniforms.sun_direction[1], uniforms.sun_direction[2]])
        } else {
            1.0
        };
        Self {
            view_right: [right[0], right[1], right[2], v[0]],
            view_up: [up[0], up[1], up[2], v[1]],
            view_forward: [forward[0], forward[1], forward[2], v[2]],
            projection_tangents: [uniforms.tan_half_fov_x, uniforms.tan_half_fov_y, uniforms.focus_x, uniforms.focus_y],
            canvas_rect: [uniforms.canvas.x, uniforms.canvas.y, uniforms.canvas.width, uniforms.canvas.height],
            viewport_rect: [viewport.x, viewport.y, viewport.width, viewport.height],
            params: [years as f32, physical_width as f32 / viewport.width.max(1.0), gate, 0.0],
            observer: [observer[0], observer[1], observer[2], 0.0],
        }
    }
}

impl ShaderFrame {
    pub(super) fn from_uniforms(uniforms: FrameUniforms, viewport: LogicalRect, body_selector: f32) -> Self {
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
        let (sun_direction, moon_direction) = if body_selector == 0.0 {
            (
                mirror_earth_texture_longitude(uniforms.sun_direction),
                mirror_earth_texture_longitude(uniforms.moon_direction),
            )
        } else {
            (uniforms.sun_direction, uniforms.moon_direction)
        };
        let body = crate::body::Body::ALL[body_selector as usize];
        let scene_units_per_earth_radius = SCENE_EARTH_RADIUS
            * (crate::astronomy::EARTH_EQUATORIAL_RADIUS_KM / body.equatorial_radius_km()) as f32;
        let mut world_to_body = uniforms.moon_world_to_body;
        if body == crate::body::Body::Earth {
            // The Moon's surface normal shares the mirrored scene Y axis.
            for row in &mut world_to_body { row[1] = -row[1]; }
        }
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
            // +32 clouds off (EARTH_NATIVE_NO_CLOUDS, texture review).
            material_state: [(u32::from(uniforms.nasa_materials) + u32::from(uniforms.nasa_clouds)
                + 4 * u32::from(uniforms.live_clouds)
                + 8 * u32::from(uniforms.live_clouds && uniforms.live_aerosol)
                + 16 * u32::from(uniforms.live_clouds && uniforms.live_sea_ice)
                + 32 * u32::from(std::env::var_os("EARTH_NATIVE_NO_CLOUDS").is_some())) as f32,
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

pub(super) fn mirror_earth_texture_longitude(direction: [f32; 3]) -> [f32; 3] {
    [direction[0], -direction[1], direction[2]]
}

pub(super) fn projected_sphere_half_ndc(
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
