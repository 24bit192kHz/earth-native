//! CPU virtual-texture feedback matching the Earth textured fragment projection.
//!
//! Feedback is intentionally independent of Vulkan and disk I/O. A renderer can
//! collect it after building its output viewports, then hand the requests to the
//! virtual-texture streamer on the following frame.

use std::collections::BTreeMap;

use crate::{
    camera::SCENE_EARTH_RADIUS,
    earthvt::{LayerDescriptor, TextureChannel, TileKey, TileRequest},
    vulkan::{FrameUniforms, LogicalRect},
};

const SURFACE_RADIUS: f32 = SCENE_EARTH_RADIUS;
const PI: f32 = std::f32::consts::PI;
const TWO_PI: f32 = 2.0 * PI;

/// One display view consumed by [`Feedback::collect_requests`].
#[derive(Clone, Copy, Debug)]
pub struct OutputDescriptor {
    pub viewport: LogicalRect,
    pub physical_extent: [u32; 2],
}

/// Must equal `VT_MIP_BIAS` in `shaders/earth_textured.frag`: the single
/// shared bias added to log2(texels-per-pixel) on both the CPU estimator
/// below and the GPU `sample_day_vt`. Keep at 0.0 (no over/under-fetch).
pub const VT_MIP_BIAS: f32 = 0.0;

/// Limits for bounded CPU feedback work.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FeedbackConfig {
    /// Maximum number of ray samples generated for any one output.
    pub max_rays_per_output: usize,
    /// Maximum number of deduplicated requests returned for a frame.
    pub max_requests: usize,
    /// Bias applied after the projected texel footprint is converted to a mip.
    pub mip_bias: f32,
}

impl Default for FeedbackConfig {
    fn default() -> Self {
        Self {
            max_rays_per_output: 16_384,
            max_requests: 16_384,
            mip_bias: VT_MIP_BIAS,
        }
    }
}

/// CPU feedback collector. It has no mutable state and can be reused per frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct Feedback {
    pub config: FeedbackConfig,
}

impl Feedback {
    /// The deduplicated visible tile requests of every output for one
    /// frame, highest priority (most covered pixels) first.
    pub fn collect_requests(
        self,
        uniforms: FrameUniforms,
        outputs: &[OutputDescriptor],
        layers: &[LayerDescriptor],
        frame: u64,
    ) -> Vec<TileRequest> {
        let mut priorities = BTreeMap::<TileKey, u32>::new();

        for &output in outputs {
            let (grid_x, grid_y) = grid_dimensions(output, self.config.max_rays_per_output);
            if grid_x == 0 || grid_y == 0 || !output.viewport.is_valid() {
                continue;
            }
            let pixel_dx = output.viewport.width / output.physical_extent[0] as f32;
            let pixel_dy = output.viewport.height / output.physical_extent[1] as f32;
            for sample_y in 0..grid_y {
                for sample_x in 0..grid_x {
                    let x = (sample_x as f32 + 0.5) / grid_x as f32;
                    let y = (sample_y as f32 + 0.5) / grid_y as f32;
                    let Some((uv, uv_dx, uv_dy)) = surface_uv_differentials(
                        uniforms,
                        output.viewport.x + x * output.viewport.width,
                        output.viewport.y + y * output.viewport.height,
                        pixel_dx,
                        pixel_dy,
                    ) else {
                        continue;
                    };
                    for &layer in layers {
                        // The max-realism look reads the day map along the
                        // footprint; everything else once, as coarse as its
                        // longer side.
                        let mip = if uniforms.live_cloud_unreal && layer.channel == TextureChannel::DayColor {
                            footprint_mip(layer, uv_dx, uv_dy)
                        } else {
                            estimate_mip_from_differentials(layer, uv_dx, uv_dy, self.config.mip_bias)
                        };
                        let Some((mip_tiles_x, mip_tiles_y)) = layer.tile_grid(mip) else {
                            continue;
                        };
                        let key = TileKey::new(
                            layer.id,
                            mip,
                            tile_coordinate(uv[0], mip_tiles_x),
                            tile_coordinate_clamped(uv[1], mip_tiles_y),
                        );
                        let priority = priorities.entry(key).or_default();
                        *priority = priority.saturating_add(1);
                    }
                }
            }
        }

        // The look also reads the hue of the land around: a handful of tiles,
        // which stand in for the finer ones until those are loaded.
        if uniforms.live_cloud_unreal {
            let around: Vec<_> = priorities.iter()
                .filter(|(key, _)| key.mip < GROUND_HUE_LEVEL && layers.iter()
                    .any(|layer| layer.id == key.layer && layer.channel == TextureChannel::DayColor && layer.mip_count > GROUND_HUE_LEVEL))
                .map(|(key, priority)| {
                    let up = GROUND_HUE_LEVEL - key.mip;
                    (TileKey::new(key.layer, GROUND_HUE_LEVEL, key.x >> up, key.y >> up), *priority)
                })
                .collect();
            for (key, share) in around {
                let priority = priorities.entry(key).or_default();
                *priority = priority.saturating_add(share);
            }
        }

        let mut requests = priorities
            .into_iter()
            .map(|(key, priority)| TileRequest::visible(key, priority, frame))
            .collect::<Vec<_>>();
        requests.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| left.key.cmp(&right.key))
        });
        requests.truncate(self.config.max_requests);

        requests
    }
}

fn grid_dimensions(output: OutputDescriptor, max_rays: usize) -> (usize, usize) {
    if max_rays == 0 || output.physical_extent[0] == 0 || output.physical_extent[1] == 0 {
        return (0, 0);
    }
    let width = output.physical_extent[0] as usize;
    let height = output.physical_extent[1] as usize;
    let aspect = width as f64 / height as f64;
    let mut grid_x = ((max_rays as f64 * aspect).sqrt().ceil() as usize)
        .max(1)
        .min(width);
    let mut grid_y = ((max_rays as f64 / aspect).sqrt().ceil() as usize)
        .max(1)
        .min(height);
    while grid_x.saturating_mul(grid_y) > max_rays {
        if grid_x >= grid_y && grid_x > 1 {
            grid_x -= 1;
        } else if grid_y > 1 {
            grid_y -= 1;
        } else {
            break;
        }
    }
    (grid_x, grid_y)
}

#[cfg(test)]
fn surface_uv_at_global(
    uniforms: FrameUniforms,
    _viewport: LogicalRect,
    x: f32,
    y: f32,
) -> Option<[f32; 2]> {
    let canonical_x = 2.0 * (x - uniforms.focus_x) / uniforms.canvas.width;
    let canonical_y = 2.0 * (uniforms.focus_y - y) / uniforms.canvas.height;
    let ray = normalize(add(
        uniforms.forward,
        add(
            scale(uniforms.right, canonical_x * uniforms.tan_half_fov_x),
            scale(uniforms.up, canonical_y * uniforms.tan_half_fov_y),
        ),
    ))?;
    let distance = sphere_intersection(uniforms.camera_position, ray, SURFACE_RADIUS);
    if distance <= 0.0 {
        return None;
    }
    let point = add(uniforms.camera_position, scale(ray, distance));
    let normal = normalize(point)?;
    let longitude = normal[1].atan2(normal[0]);
    Some([
        fract(0.5 - longitude / TWO_PI),
        0.5 - normal[2].clamp(-1.0, 1.0).asin() / PI,
    ])
}

/// Surface uv at a canvas point and its change per physical pixel in x and
/// y, from ray differentials: one ray cast and one atan2/asin instead of the
/// three casts of 1-pixel finite differences (the feedback's largest cost).
/// For a hit point p = o + t r on the sphere with normal n, a change dr of
/// the unit ray moves it by dp = t (dr - r (dr . n) / (r . n)).
fn surface_uv_differentials(
    uniforms: FrameUniforms,
    x: f32,
    y: f32,
    pixel_dx: f32,
    pixel_dy: f32,
) -> Option<([f32; 2], [f32; 2], [f32; 2])> {
    let canonical_x = 2.0 * (x - uniforms.focus_x) / uniforms.canvas.width;
    let canonical_y = 2.0 * (uniforms.focus_y - y) / uniforms.canvas.height;
    let unnormalized = add(
        uniforms.forward,
        add(
            scale(uniforms.right, canonical_x * uniforms.tan_half_fov_x),
            scale(uniforms.up, canonical_y * uniforms.tan_half_fov_y),
        ),
    );
    let length = dot(unnormalized, unnormalized).sqrt();
    if !length.is_finite() || length <= f32::EPSILON {
        return None;
    }
    let ray = scale(unnormalized, length.recip());
    let distance = sphere_intersection(uniforms.camera_position, ray, SURFACE_RADIUS);
    if distance <= 0.0 {
        return None;
    }
    let point = add(uniforms.camera_position, scale(ray, distance));
    let normal = normalize(point)?;
    let facing = dot(ray, normal);
    let (nx, ny, nz) = (normal[0], normal[1], normal[2]);
    let equatorial = (nx * nx + ny * ny).max(1.0e-12);
    let polar = (1.0 - nz * nz).max(1.0e-12).sqrt();
    let differential = |step: [f32; 3]| -> [f32; 2] {
        // Change of the unit ray, then of the hit point, then of the uv.
        let ray_step = scale(add(step, scale(ray, -dot(ray, step))), length.recip());
        let point_step = if facing.abs() > 1.0e-6 {
            scale(add(ray_step, scale(ray, -dot(ray_step, normal) / facing)), distance)
        } else {
            [f32::INFINITY; 3]
        };
        let normal_step = scale(point_step, SURFACE_RADIUS.recip());
        [
            -(nx * normal_step[1] - ny * normal_step[0]) / equatorial / TWO_PI,
            -normal_step[2] / (PI * polar),
        ]
    };
    let step_x = scale(uniforms.right, uniforms.tan_half_fov_x * 2.0 * pixel_dx / uniforms.canvas.width);
    let step_y = scale(uniforms.up, -uniforms.tan_half_fov_y * 2.0 * pixel_dy / uniforms.canvas.height);
    let longitude = ny.atan2(nx);
    let uv = [fract(0.5 - longitude / TWO_PI), 0.5 - nz.clamp(-1.0, 1.0).asin() / PI];
    Some((uv, differential(step_x), differential(step_y)))
}

/// `estimate_mip` from per-pixel uv differentials.
fn estimate_mip_from_differentials(layer: LayerDescriptor, dx: [f32; 2], dy: [f32; 2], bias: f32) -> u16 {
    let Some((base_width, base_height)) = layer.mip_dimensions(0) else {
        return 0;
    };
    let footprint = [dx, dy]
        .into_iter()
        .map(|d| (d[0] * base_width as f32).hypot(d[1] * base_height as f32))
        .filter(|texels| texels.is_finite())
        .fold(1.0_f32, f32::max);
    let mip = (footprint.log2() + bias).floor().max(0.0) as u16;
    mip.min(layer.mip_count.saturating_sub(1))
}

/// The day map's level the max-realism look takes the deserts' hue from: the
/// same constant in `shaders/earth_textured.frag`.
const GROUND_HUE_LEVEL: u16 = 5;

/// Reads along the long axis of a pixel's footprint: `GROUND_READS` in
/// `shaders/earth_textured.frag`.
const GROUND_READS: f32 = 4.0;

/// The level `sample_day_vt_along` reads there for a pixel with these
/// differentials: its footprint is an ellipse, and up to `GROUND_READS` reads
/// share its long axis.
fn footprint_mip(layer: LayerDescriptor, dx: [f32; 2], dy: [f32; 2]) -> u16 {
    let Some((base_width, base_height)) = layer.mip_dimensions(0) else {
        return 0;
    };
    let texels = |d: [f32; 2]| [d[0] * base_width as f32, d[1] * base_height as f32];
    let (a, b) = (texels(dx), texels(dy));
    let square = [a[0] * a[0] + b[0] * b[0], a[1] * a[1] + b[1] * b[1]];
    let across = a[0] * a[1] + b[0] * b[1];
    let mean = 0.5 * (square[0] + square[1]);
    let half = 0.5 * (square[0] - square[1]);
    let spread = (half * half + across * across).sqrt();
    let (major, minor) = ((mean + spread).sqrt(), (mean - spread).max(0.0).sqrt());
    let coarsest = layer.mip_count.saturating_sub(1);
    if !major.is_finite() {
        return coarsest;
    }
    let reads = (major / minor.max(1.0) - 0.5).ceil().clamp(1.0, GROUND_READS);
    let mip = minor.max(major / reads).max(1.0).log2().floor() as u16;
    mip.min(coarsest)
}

fn sphere_intersection(origin: [f32; 3], direction: [f32; 3], radius: f32) -> f32 {
    let b = dot(origin, direction);
    let c = dot(origin, origin) - radius * radius;
    let discriminant = b * b - c;
    if discriminant < 0.0 {
        return -1.0;
    }
    let root = discriminant.sqrt();
    let near = -b - root;
    if near > 0.0 {
        near
    } else {
        -b + root
    }
}

#[cfg(test)]
fn estimate_mip(
    layer: LayerDescriptor,
    center: [f32; 2],
    right: Option<[f32; 2]>,
    down: Option<[f32; 2]>,
    bias: f32,
) -> u16 {
    let Some((base_width, base_height)) = layer.mip_dimensions(0) else {
        return 0;
    };
    let footprint = [right, down]
        .into_iter()
        .flatten()
        .map(|uv| {
            let du = wrapped_distance(uv[0], center[0]) * base_width as f32;
            let dv = (uv[1] - center[1]).abs() * base_height as f32;
            // Mirror the shader's length(dx*dimensions): L2, not L-infinity,
            // so diagonal gradients estimate the same mip the GPU requests.
            du.hypot(dv)
        })
        .fold(1.0_f32, f32::max);
    let mip = (footprint.log2() + bias).floor().max(0.0) as u16;
    mip.min(layer.mip_count.saturating_sub(1))
}

fn tile_coordinate(uv: f32, tiles: u32) -> u32 {
    if tiles == 0 {
        return 0;
    }
    ((uv.clamp(0.0, 1.0 - f32::EPSILON) * tiles as f32).floor() as u32) % tiles
}

fn tile_coordinate_clamped(uv: f32, tiles: u32) -> u32 {
    if tiles == 0 {
        return 0;
    }
    (uv.clamp(0.0, 1.0 - f32::EPSILON) * tiles as f32).floor() as u32
}

#[cfg(test)]
fn wrapped_distance(left: f32, right: f32) -> f32 {
    let distance = (left - right).abs();
    distance.min(1.0 - distance)
}

fn fract(value: f32) -> f32 {
    value - value.floor()
}

fn dot(left: [f32; 3], right: [f32; 3]) -> f32 {
    left[0] * right[0] + left[1] * right[1] + left[2] * right[2]
}

fn add(left: [f32; 3], right: [f32; 3]) -> [f32; 3] {
    [left[0] + right[0], left[1] + right[1], left[2] + right[2]]
}

fn scale(value: [f32; 3], scalar: f32) -> [f32; 3] {
    [value[0] * scalar, value[1] * scalar, value[2] * scalar]
}

fn normalize(value: [f32; 3]) -> Option<[f32; 3]> {
    let length = dot(value, value).sqrt();
    (length.is_finite() && length > f32::EPSILON).then(|| scale(value, length.recip()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::earthvt::{PixelFormat, TextureChannel};

    fn layer(id: u16, width: u32, height: u32, mip_count: u16) -> LayerDescriptor {
        LayerDescriptor {
            id,
            channel: TextureChannel::DayColor,
            format: PixelFormat::Bc7,
            mip_count,
            base_width: width,
            base_height: height,
            first_index: 0,
            index_count: 0,
            flags: 0,
        }
    }

    fn output(width: u32, height: u32) -> OutputDescriptor {
        OutputDescriptor {
            viewport: LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            physical_extent: [width, height],
        }
    }

    /// The ray differentials request the same mips as the 1-pixel finite
    /// differences they replace, from the ISS window to the globe.
    #[test]
    fn differentials_match_finite_difference_mips() {
        let layer = layer(1, 65_536, 32_768, 17);
        let canvas = LogicalRect { x: 0.0, y: 0.0, width: 3440.0, height: 1440.0 };
        // Camera position, forward, right, up and tan(half horizontal FOV).
        type Pose = ([f32; 3], [f32; 3], [f32; 3], [f32; 3], f32);
        let poses: [Pose; 3] = [
            // ISS at 420 km looking at the horizon (pitched ~25 degrees down).
            ([0.78 * (1.0 + 420.0 / 6378.137), 0.0, 0.0], [-0.42, 0.9075, 0.0], [0.0, 0.0, 1.0], [0.9075, 0.42, 0.0], 0.8098),
            // Globe from 12 Earth radii, 50 degree lens.
            ([0.0, -9.36, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0.4631),
            // Oblique globe view near a pole.
            ([2.0, -3.0, 4.5], [-0.3714, 0.5571, -0.7428], [0.8321, 0.5547, 0.0], [-0.4120, 0.6180, 0.6695], 0.6),
        ];
        let (mut total, mut equal) = (0, 0);
        for (camera, forward, right, up, tan_x) in poses {
            let uniforms = FrameUniforms {
                camera_position: camera, forward, right, up,
                tan_half_fov_x: tan_x, tan_half_fov_y: tan_x * 1440.0 / 3440.0,
                focus_x: 1720.0, focus_y: 720.0, canvas,
                ..FrameUniforms::default()
            };
            for sy in 0..60 {
                for sx in 0..140 {
                    let (x, y) = ((sx as f32 + 0.5) * 3440.0 / 140.0, (sy as f32 + 0.5) * 1440.0 / 60.0);
                    let Some((uv, dx, dy)) = surface_uv_differentials(uniforms, x, y, 1.0, 1.0) else { continue };
                    let Some(reference) = surface_uv_at_global(uniforms, canvas, x, y) else { continue };
                    assert!((uv[0] - reference[0]).abs() < 1.0e-5 && (uv[1] - reference[1]).abs() < 1.0e-5);
                    // On the limb a neighbour ray misses and the finite
                    // difference falls back to one texel (mip 0) where the
                    // differentials see the true, huge footprint; compare
                    // where the old method was valid.
                    let (Some(right), Some(down)) = (
                        surface_uv_at_global(uniforms, canvas, x + 1.0, y),
                        surface_uv_at_global(uniforms, canvas, x, y + 1.0),
                    ) else { continue };
                    let expected = estimate_mip(layer, reference, Some(right), Some(down), 0.0);
                    let got = estimate_mip_from_differentials(layer, dx, dy, 0.0);
                    assert!(expected.abs_diff(got) <= 1, "mip {got} vs {expected} at {x},{y}");
                    total += 1;
                    equal += usize::from(expected == got);
                }
            }
        }
        assert!(total > 3_000, "{total} samples");
        eprintln!("differentials: {equal}/{total} mips equal to the finite difference");
        assert!(equal as f64 >= 0.995 * total as f64, "{equal}/{total} mips equal");
    }

    #[test]
    fn seam_uses_short_wrapped_distance_and_wraps_tile_x() {
        assert!((wrapped_distance(0.998, 0.002) - 0.004).abs() < 0.0001);
        assert_eq!(tile_coordinate(1.0, 8), 7);
        assert_eq!(tile_coordinate(0.0, 8), 0);
    }

    #[test]
    fn mip_estimate_is_bounded_by_layer_pyramid() {
        let layer = layer(1, 65_536, 32_768, 8);
        assert_eq!(
            estimate_mip(layer, [0.5, 0.5], Some([0.501, 0.5]), None, 0.0),
            6
        );
        assert_eq!(
            estimate_mip(layer, [0.5, 0.5], Some([0.501, 0.5]), None, 20.0),
            7
        );
    }
    #[test]
    fn diagonal_gradient_matches_l2_mip() {
        let layer = layer(1, 65_536, 32_768, 8);
        // Exactly 1.5 texels per axis: L-infinity requests mip 0, L2 mip 1.
        let uv = [0.5 + 1.5 / 65_536.0, 0.5 + 1.5 / 32_768.0];
        assert_eq!(estimate_mip(layer, [0.5, 0.5], Some([uv[0], 0.5]), None, 0.0), 0);
        assert_eq!(estimate_mip(layer, [0.5, 0.5], Some(uv), None, 0.0), 1);
    }

    /// The level the max look's ground is read at, for footprints of so many
    /// texels: the short side's while `GROUND_READS` reads span the long one.
    #[test]
    fn a_slanted_footprint_keeps_the_level_of_its_short_side() {
        let layer = layer(1, 131_072, 65_536, 18);
        let mip = |across: f32, along: f32, turn: f32| {
            let (s, c) = turn.sin_cos();
            // Two differentials that are not the ellipse's own axes.
            let texel = |p: [f32; 2]| [(p[0] * c - p[1] * s) / 131_072.0, (p[0] * s + p[1] * c) / 65_536.0];
            footprint_mip(layer, texel([across * 0.6, along * 0.8]), texel([-across * 0.8, along * 0.6]))
        };
        for turn in [0.0, 0.5, 1.3, 2.9] {
            assert_eq!([mip(0.5, 0.5, turn), mip(1.1, 1.1, turn), mip(4.4, 4.4, turn)], [0, 0, 2]);
            assert_eq!([mip(1.1, 3.9, turn), mip(4.4, 16.0, turn)], [0, 2]);
            // Beyond four reads the long side decides.
            assert_eq!([mip(1.1, 9.0, turn), mip(1.1, 70.0, turn)], [1, 4]);
        }
        assert_eq!(footprint_mip(layer, [f32::INFINITY, 0.0], [0.0, 0.0]), 17);
        let shader = include_str!("../shaders/earth_textured.frag");
        assert!(shader.contains(&format!("const float GROUND_READS = {GROUND_READS:.1};")));
        assert!(shader.contains(&format!("const int GROUND_HUE_LEVEL = {GROUND_HUE_LEVEL};")));
    }

    #[test]
    fn the_max_look_also_asks_for_the_hue_level() {
        let config = FeedbackConfig { max_rays_per_output: 64, ..FeedbackConfig::default() };
        let levels = |unreal: bool| {
            let uniforms = FrameUniforms { live_cloud_unreal: unreal, ..FrameUniforms::default() };
            let requests = Feedback { config }.collect_requests(uniforms, &[output(4096, 4096)], &[layer(3, 131_072, 65_536, 18)], 1);
            let fine: Vec<_> = requests.iter().map(|r| r.key).filter(|key| key.mip < GROUND_HUE_LEVEL).collect();
            let hue: Vec<_> = requests.iter().map(|r| r.key).filter(|key| key.mip == GROUND_HUE_LEVEL).collect();
            (fine, hue)
        };
        let (fine, hue) = levels(true);
        assert!(!fine.is_empty());
        for key in fine {
            let up = GROUND_HUE_LEVEL - key.mip;
            assert!(hue.contains(&TileKey::new(key.layer, GROUND_HUE_LEVEL, key.x >> up, key.y >> up)), "{key:?}");
        }
        let (fine, hue) = levels(false);
        assert!(!fine.is_empty() && hue.is_empty());
    }

    #[test]
    fn requests_are_deduplicated_and_priority_is_visible_coverage() {
        let config = FeedbackConfig { max_rays_per_output: 64, ..FeedbackConfig::default() };
        let requests = Feedback { config }.collect_requests(
            FrameUniforms::default(),
            &[output(64, 64)],
            &[layer(3, 256, 256, 1)],
            9,
        );
        assert!(!requests.is_empty());
        assert!(requests
            .windows(2)
            .all(|pair| pair[0].key != pair[1].key));
        assert!(requests
            .iter()
            .all(|request| request.kind == crate::earthvt::RequestKind::Visible));
        assert!(requests.windows(2).all(|pair| {
            pair[0].priority > pair[1].priority
                || (pair[0].priority == pair[1].priority && pair[0].key <= pair[1].key)
        }));
    }

    #[test]
    fn identical_multi_output_views_share_one_request_set() {
        let config = FeedbackConfig {
            max_rays_per_output: 64,
            ..FeedbackConfig::default()
        };
        let one = (Feedback { config }).collect_requests(
            FrameUniforms::default(),
            &[output(64, 64)],
            &[layer(3, 256, 256, 1)],
            4,
        );
        let two = (Feedback { config }).collect_requests(
            FrameUniforms::default(),
            &[output(64, 64), output(64, 64)],
            &[layer(3, 256, 256, 1)],
            4,
        );
        assert_eq!(one.len(), two.len());
        assert_eq!(one[0].key, two[0].key);
    }
}
