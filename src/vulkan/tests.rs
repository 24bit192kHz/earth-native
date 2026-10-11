use std::{mem::size_of, time::{Duration, Instant}};

use ash::vk;

use crate::{camera::SCENE_EARTH_RADIUS, earthvt::TileKey};

use super::{
    post, unrecoverable_render_error, vk_result, LogicalRect, OnError, Renderer,
    REFERENCE_ATMOSPHERE_RADIUS, REFERENCE_SURFACE_RADIUS,
};
use super::device::{TimestampSlots, TIMESTAMP_OUTPUT_SLOTS, TIMESTAMP_QUERIES_PER_OUTPUT};
use super::exposure::ExposureController;
use super::frame::{projected_sphere_half_ndc, sky_daylight_gate, FrameUniforms, ShaderFrame};
use super::output::{
    OutputTarget, SlowWaitTracker, SELF_HEAL_CONSECUTIVE_SLOW_WAITS, SLOW_WAIT_THRESHOLD_MS,
};
use super::textures::validate_pinned_bgra_image_support;
use super::vt::{VtSlotAllocator, VtSlotState};

#[test]
fn dusk_compensation_fades_with_the_sunlit_weight() {
    // A dusk key ten stops under the day key: the target moves by a
    // small step for a small change in how sunlit the key is, never by
    // the whole difference between half and full compensation.
    let dusk = ExposureController::DAY_LUMINANCE_LOG2 - 10.0;
    let half = ExposureController::target_for(dusk, 1.0);
    let full = ExposureController::target_for(dusk, 0.0);
    assert!(full - half > 3.0, "half {half:.2} full {full:.2}");
    let nearly = ExposureController::target_for(dusk, 0.95);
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
    let day = post::MeterReading { log2_luminance: ExposureController::DAY_LUMINANCE_LOG2, sunlit: 1.0, band_log2: None };
    exposure.update(Some(day), None, false, start);
    exposure.update(Some(day), None, false, start + Duration::from_millis(33));
    assert!(exposure.ev <= 1.5, "first frames {:.2} EV over", exposure.ev);
    exposure.update(Some(day), None, false, start + Duration::from_millis(400));
    assert!(exposure.ev < 0.1, "{:.2}", exposure.ev);
    // Back to the night: still the slow ~0.9 s easing.
    let night = post::MeterReading { log2_luminance: -21.4, sunlit: 0.0, band_log2: None };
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
    let planet = ShaderFrame::from_uniforms(uniforms, LogicalRect::default(), 1.0);
    assert_eq!(&planet.moon_body_y[..3], &[0.0, 1.0, 0.0]);
}

#[test]
fn solar_parallax_uses_selected_body_kilometres() {
    let uniforms = FrameUniforms { camera_position: [0.0, 4.0, 0.0], ..FrameUniforms::default() };
    for body in crate::body::Body::ALL {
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
    let stars = include_str!("../../shaders/stars_textured.frag");
    assert!(stars.contains("if (body == 0 && moon_alpha > 0.0)"));
    assert!(stars.contains("textureGrad(moon_albedo, moon_uv, moon_dx, moon_dy)"));
}

#[test]
fn star_panorama_sampling_folds_antimeridian_gradients() {
    // fract() wraps the panorama value but not its screen derivative;
    // implicit LOD would collapse to the coarsest mip in a sky strip.
    let stars = include_str!("../../shaders/stars_textured.frag");
    assert!(stars.contains("textureGrad(star_panorama, panorama_uv + erosion * vec2(1.0, 1.0), panorama_dx, panorama_dy)"));
    assert!(!stars.contains("texture(star_panorama,"));
}

#[test]
fn planet_sampling_folds_antimeridian_gradients() {
    // atan's branch cut spikes implicit derivatives at the wraparound;
    // every equirect body sampler must use wrap-folded explicit gradients.
    let earth = include_str!("../../shaders/earth.frag");
    assert!(
        earth.contains("textureGrad(planet_texture, uv, planet_dx, planet_dy)"),
        "planet_texture must sample with folded gradients"
    );
    assert!(
        !earth.contains("texture(planet_texture,"),
        "planet_texture must not use implicit LOD across the cut"
    );
    assert!(earth.contains("textureGrad(saturn_ring_texture, ring_uv, ring_dx, ring_dy)"));
    assert!(!earth.contains("texture(saturn_ring_texture,"));
}

#[test]
fn seam_gradients_are_computed_in_uniform_flow() {
    // dFdx/dFdy inside a divergent branch are undefined at silhouette
    // quads; textureGrad with precomputed gradients is well-defined.
    // These pins guard the evaluation order, not the rendered result.
    let earth = include_str!("../../shaders/earth.frag");
    let grad = earth.find("vec2 planet_dx = dFdx(planet_uv)").unwrap();
    let branch = earth.find("if (body_distance > 0.0)").unwrap();
    assert!(grad < branch, "planet gradients must precede the hit branch");
    let stars = include_str!("../../shaders/stars_textured.frag");
    let grad = stars.find("vec2 moon_dx = dFdx(moon_uv)").unwrap();
    let branch = stars.find("if (body == 0 && moon_alpha > 0.0)").unwrap();
    assert!(grad < branch, "moon gradients must precede the disc branch");
    let grad = stars.find("vec2 panorama_dx = dFdx(panorama_uv)").unwrap();
    let branch = stars.find("if (closest < 0.0 && hidden > 0.0)").unwrap();
    assert!(grad < branch, "panorama gradients must precede the early-out");
    let moon_grad = stars.find("vec2 moon_dx = dFdx(moon_uv)").unwrap();
    assert!(moon_grad < branch, "moon gradients must precede the planet occlusion early-out");
    let ring_grad = earth.find("vec2 ring_dx = dFdx(ring_uv)").unwrap();
    let ring_gate = earth.find("if (abs(ray.z) < 1.0e-7) return vec4(0.0);").unwrap();
    assert!(ring_grad < ring_gate, "ring gradients must precede the silhouette gates");
    let earth_width = earth.find("float horizon_width = max(fwidth(sunlight), 1.0e-4);").unwrap();
    let earth_discard = earth.find("if (atmosphere_distance < 0.0)").unwrap();
    assert!(earth_width < earth_discard, "earth fwidth must precede the atmosphere discard");
    let textured = include_str!("../../shaders/earth_textured.frag");
    let map_dx = textured.find("vec2 map_dx = dFdx(map_uv)").unwrap();
    let tex_discard = textured.find("if (!in_air && sphere_intersection(camera, ray, night_glow_top_radius) < 0.0)").unwrap();
    assert!(map_dx < tex_discard, "earth_textured map gradients must precede discard");
}

#[test]
fn clouds_come_from_imagery_and_stars_are_independent_of_weather() {
    let earth = include_str!("../../shaders/earth_textured.frag");
    let cloud_start = earth.find("float sample_cloud_density(").unwrap();
    let cloud_end = earth[cloud_start..].find("float city_signal_at(").unwrap() + cloud_start;
    // Model weather fields drive lightning only; clouds come from observed
    // imagery (NOAA GMGSI) when the feed provides it, else the NASA map.
    assert!(!earth[cloud_start..cloud_end].contains("frame.material_state"));
    assert!(!earth[cloud_start..cloud_end].contains("weather_fields"));
    assert!(earth.contains(
        "return live_clouds() ? live_cloud_opacity(mesh_uv0, cloud_normal) : nasa_cloud_opacity(mesh_uv0);"));
    let noise_start = earth.find("float cloud_noise(").unwrap();
    let noise_end = earth[noise_start..].find("float cloud_detail(").unwrap() + noise_start;
    // Cloud detail is projected from the sphere, never sheared lat/lon.
    assert!(earth[noise_start..noise_end].contains("vec3 n"));
    assert!(!earth[noise_start..noise_end].contains("cos_lat"));
    assert!(earth.contains("binding = 4) uniform sampler2D clouds_a"));
    assert!(earth.contains("binding = 11) uniform sampler2D weather_fields"));
    assert!(!earth.contains("texture(clouds_a, cell_center_uv)"));
    let stars = include_str!("../../shaders/stars_textured.frag");
    assert!(stars.contains("fract(0.5 - longitude * inv_two_pi + star_dome_yaw_turns)"));
}

#[test]
fn cloud_mips_use_continuous_gradients_before_tiling() {
    let shader = include_str!("../../shaders/earth_textured.frag");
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
    let shader = include_str!("../../shaders/earth_textured.frag");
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
fn meter_and_shader_agree_on_the_night_series() {
    let shader = include_str!("../../shaders/earth_textured.frag");
    // One number, in both places: the meter undoes the gain the shader applies.
    let definition = format!("const float NIGHT_SERIES_PREEXPOSURE = {:.1};", post::NIGHT_SERIES_PREEXPOSURE);
    assert!(shader.contains(&definition), "the shader's night series is not the meter's: {definition}");
    assert!(shader.contains("max(1.0, NIGHT_SERIES_PREEXPOSURE / preexposure())"));
    // Flashes are held 1.5 stops back from the camera at EV 19 (flash_gain).
    assert!(shader.contains("min(1.0, 2.8 * NIGHT_SERIES_PREEXPOSURE / preexposure())"));
    assert!(!shader.contains("65536.0 /"), "the night series' exposure must not be written out again");
    // The flag is the alpha's sign alone: a smooth ramp left the meter a
    // coverage that was not one across the twilight band.
    assert!(shader.contains("bool metered_lit = true;"));
    assert!(shader.contains("metered_lit ? coverage : -coverage"));
    assert!(!shader.contains("2.0 * metered_lit"));
}

#[test]
fn textured_earth_marches_a_physical_atmosphere() {
    let shader = include_str!("../../shaders/earth_textured.frag");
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
    // A flash keeps its EV 16 display brightness when the camera opens up
    // (EV 19 at night from the ISS burned every flash out to a white blob)
    // and fades smoothly where the cells asked end, so it is never cut.
    assert!(shader.contains("float flash_gain()"));
    assert!(shader.contains("FLASH_RADIANCE * night_gain(cloud_mu) * flash_gain()"));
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
    let shader = include_str!("../../shaders/stars_textured.frag");
    // Camera-relative Sun/Moon geometry arrives precomputed per frame.
    assert!(shader.contains("frame.celestial_sun_view.xyz"));
    assert!(shader.contains("frame.celestial_sun_view.w"));
    assert!(shader.contains("frame.celestial_moon_view.xyz"));
    assert!(shader.contains("frame.celestial_moon_view.w"));
    // Eclipse geometry still derives scene-space positions from the
    // Earth-fixed directions inside the moon-disc branch.
    assert!(shader.contains("frame.celestial_distances.x"));
    assert!(shader.contains("frame.celestial_distances.y"));
    assert!(shader.contains("sun_position"));
    assert!(shader.contains("moon_position"));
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
    // Lunar opposition surge and directional bluish earthshine.
    assert!(shader.contains("phase_surge"));
    assert!(shader.contains("earth_facing"));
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
    assert!((jupiter.sun_direction[1] - 0.8).abs() < 1.0e-6);
    assert!((jupiter.sun_direction[3] - 1.0).abs() < 1.0e-6);
    // Distant Sun: camera-relative view tracks the mirrored ECEF vector.
    assert!(earth.celestial_sun_view[1] < -0.5);
    assert!(jupiter.celestial_sun_view[1] > 0.5);
    // New Moon stays next to the Sun: both get the same longitude mirror.
    assert!(earth.camera_right[3] < -0.5);
    assert!(jupiter.camera_right[3] > 0.5);
    let shader = include_str!("../../shaders/earth_textured.frag");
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
        query_pending: false,
        slow_waits: SlowWaitTracker::default(),
        hdr: None,
        last_meter: None,
        failure: None,
        surface_lost: false,
        retry_at: None,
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
