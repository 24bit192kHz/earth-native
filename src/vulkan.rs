use std::{collections::{HashMap, HashSet}, env, ffi::CString, time::Instant};

use ash::{vk, Entry, Instance};

use crate::{
    asset_bundle::{RenderQuality, ValidatedBundle},
    camera::SCENE_EARTH_RADIUS,
    day_color::{
        load_optional_cloud_previews, load_optional_day_color_hemispheres,
        load_optional_desert_cloud_mask, load_optional_height_preview, load_optional_moon_preview,
        load_optional_night_emission, load_optional_planet_previews,
        load_optional_saturn_ring_preview, load_optional_surface_normal_hemispheres,
        load_optional_tiling_noise, CloudPreviews, DayColorHemispheres, DesertCloudMaskPreview,
        HeightPreview, MoonPreview, NightEmissionPreview, PlanetPreviews, RingPreview,
        SurfaceNormalHemispheres, TilingNoisePreview,
    },
    debug_capture,
    earthvt::{LayerDescriptor, PixelFormat, TextureChannel},
    star_panorama::{load_optional_star_panorama, StarPanorama, StarPanoramaFormat},
    vt_feedback::Feedback,
    vt_streamer::{StreamKind, UploadJob, VirtualTextureStreamer},
};

mod capture;
mod day_color_textures;
mod device;
mod exposure;
mod frame;
mod memory;
mod output;
mod pipeline;
mod post;
#[cfg(test)]
mod tests;
mod textures;
mod vt;

use capture::DebugCapture;
use device::DeviceState;
use exposure::{camera_settings, sunrise_in_view, ExposureController};
use output::{OutputTarget, OUTPUT_RETRY_INTERVAL};
use textures::PinnedBgraTexture;
use vt::{
    VtKind, STATIC_VT_BUDGET_ENV, STATIC_VT_DEFAULT_BUDGET_MB, STATIC_VT_ENV, VT_BUDGET_ENV,
    VT_DEFAULT_BUDGET_MB, VT_ENV,
};

// `post` refers to these as `super::create_graphics_pipeline` / `super::Blend`.
use pipeline::{create_graphics_pipeline, Blend};

pub use frame::FrameUniforms;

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
const REFERENCE_RING_RADIUS: f32 = SCENE_EARTH_RADIUS * (136_775.0 / 60_268.0) + 0.002;
// Unreal's raw export preserves its native BGRA8 byte order. This sRGB format
// interprets those bytes directly and returns linear RGB from texture().
const STAR_PANORAMA_FORMAT: vk::Format = vk::Format::B8G8R8A8_SRGB;
const STAR_PANORAMA_BC1_FORMAT: vk::Format = vk::Format::BC1_RGB_SRGB_BLOCK;
const LINEAR_PREVIEW_FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;
// Offline block-compressed NASA previews (see NativeRenderer/bcn.py).
const PREVIEW_BC3_SRGB_FORMAT: vk::Format = vk::Format::BC3_SRGB_BLOCK;
const PREVIEW_BC3_LINEAR_FORMAT: vk::Format = vk::Format::BC3_UNORM_BLOCK;
const PREVIEW_BC4_FORMAT: vk::Format = vk::Format::BC4_UNORM_BLOCK;
const PREVIEW_BC5_FORMAT: vk::Format = vk::Format::BC5_UNORM_BLOCK;
/// Atmosphere lookup tables (sky.rs). Linear filtering, sampling and transfer
/// of this format are mandatory in Vulkan, so no feature query is needed.
const SKY_LUT_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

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

/// The native window a Vulkan output presents to.
#[derive(Clone, Copy, Debug)]
pub enum SurfaceSource {
    /// A wlr-layer-shell background surface.
    Wayland { display: *mut vk::wl_display, surface: *mut vk::wl_surface },
    /// An Xorg desktop-type window on an XCB connection.
    Xcb { connection: *mut vk::xcb_connection_t, window: vk::xcb_window_t },
}

pub struct Renderer {
    // Keeps libvulkan loaded until every instance-owned object is destroyed.
    _entry: Entry,
    instance: Instance,
    surface_loader: ash::khr::surface::Instance,
    wayland_surface_loader: Option<ash::khr::wayland_surface::Instance>,
    xcb_surface_loader: Option<ash::khr::xcb_surface::Instance>,
    device: Option<DeviceState>,
    outputs: HashMap<u32, OutputTarget>,
    suspended_outputs: HashSet<u32>,
    // A CPU-side descriptor kept only until its one-time, device-local upload.
    star_panorama: Option<StarPanorama>,
    // Stage-three fixed-resolution source previews. Production uses `.earthvt`
    // atlases, but these make the analytical material path testable now.
    day_color: Option<DayColorHemispheres>,
    surface_normals: Option<SurfaceNormalHemispheres>,
    night_emission: Option<NightEmissionPreview>,
    cloud_previews: Option<CloudPreviews>,
    tiling_noise: Option<TilingNoisePreview>,
    desert_cloud_mask: Option<DesertCloudMaskPreview>,
    height_preview: Option<HeightPreview>,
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

    pub fn body(&self) -> crate::body::Body {
        self.current_body
    }

    /// The loaded weather/aurora manifest, if any.
    pub fn weather_state(&self) -> Option<&crate::weather::WeatherState> {
        self.weather.as_ref()
    }

    pub fn has_weather_animation(&self) -> bool {
        self.weather.is_some() && self.current_body == crate::body::Body::Earth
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
        let surface_normals = load_optional_surface_normal_hemispheres(day_color.is_some())?;
        let night_emission = load_optional_night_emission(day_color.is_some())?;
        let cloud_previews = load_optional_cloud_previews(day_color.is_some())?;
        let tiling_noise = load_optional_tiling_noise(cloud_previews.is_some())?;
        let desert_cloud_mask = load_optional_desert_cloud_mask(cloud_previews.is_some())?;
        let height_preview = load_optional_height_preview(cloud_previews.is_some())?;
        let moon_preview = load_optional_moon_preview()?;
        let planet_previews = load_optional_planet_previews()?;
        let saturn_ring_preview = load_optional_saturn_ring_preview()?;
        let entry = unsafe { Entry::load()? };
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
        if !has_wayland && !has_xcb {
            return Err("Vulkan loader offers neither VK_KHR_wayland_surface nor VK_KHR_xcb_surface".into());
        }
        let mut extensions = vec![vk::KHR_SURFACE_NAME.as_ptr()];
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
            vt_feedback_frame: 0,
            vt_feedback_view: None,
            vt_errors: [None, None],
            star_panorama,
            day_color,
            surface_normals,
            night_emission,
            cloud_previews,
            tiling_noise,
            desert_cloud_mask,
            height_preview,
            moon_preview,
            planet_previews,
            saturn_ring_preview,
            debug_scene_name: "day-earth".to_owned(),
            weather: None,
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
        })
    }

    pub fn status_fields(&self) -> String {
        let channels = self.channels_label.as_str();
        let vt_bytes = self.vt_streamer.as_ref().map(|streamer| streamer.residency().resident_bytes()).unwrap_or(0);
        // GPU frame timing from the timestamp queries, summed over outputs
        // (each renders its own frame): stars, Earth, camera stage (mip
        // pyramid, glare, tone curve).
        let (gpu_total_ms, gpu_star_ms, gpu_earth_ms, gpu_post_ms) = match self.device.as_ref() {
            Some(device) => {
                let mut ticks = [0u64; 3];
                for target in self.outputs.values() {
                    let [top, after_stars, after_earth, after_post] = target.last_gpu_ticks;
                    if after_post > after_earth && after_earth >= after_stars && after_stars >= top {
                        ticks[0] += after_stars - top;
                        ticks[1] += after_earth - after_stars;
                        ticks[2] += after_post - after_earth;
                    }
                }
                let period = f64::from(device.timestamp_period_ns) / 1_000_000.0;
                let [star, earth, post] = ticks.map(|value| value as f64 * period);
                (star + earth + post, star, earth, post)
            }
            None => (0.0, 0.0, 0.0, 0.0),
        };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let weather = self.weather.as_ref().map(|state| format!("{} weather_utc={} weather_age_hours={:.1} aurora=NOAA-OVATION aurora_utc={} lightning=simulated",
            state.age_label(now), state.valid_unix_utc, (now - state.valid_unix_utc) as f64 / 3600.0, state.aurora_unix_utc)).unwrap_or_else(|| "unavailable".to_owned());
        let textures = self.textures_label;
        let live = self.weather.as_ref().filter(|_| self.live_clouds_bound);
        let clouds = match live {
            Some(state) if state.live_clouds(now).is_some() => "NOAA-GMGSI",
            _ if self.nasa_clouds => "NASA",
            _ => "authored",
        };
        let aerosol = match live {
            Some(state) if state.live_clouds(now).is_some() && state.live_aerosol(now) => "NOAA-GEFS",
            _ => "climatology",
        };
        let sea_ice = match live {
            Some(state) if state.live_clouds(now).is_some() && state.live_sea_ice(now) => "OSI-SAF",
            _ => "none",
        };
        format!("vt_tiles={} static_tiles={} suspended_outputs={} body={} quality={} hdr={} stars={} textures={textures} clouds={clouds} aerosol={aerosol} sea_ice={sea_ice} star_map=reference weather={weather} vt_vram_mb={:.1} channels={channels} gpu_ms={gpu_total_ms:.2}(star={gpu_star_ms:.2},earth={gpu_earth_ms:.2},post={gpu_post_ms:.2})", self.vt_wanted_tiles.0, self.vt_wanted_tiles.1, self.outputs.keys().filter(|id| self.suspended_outputs.contains(id)).count(), self.current_body.name(), self.render_quality.name(), "swapchain-sdr", self.star_format, vt_bytes as f64 / (1024.0 * 1024.0))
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

    /// Power events may arrive before the output's first configure.
    pub fn set_output_suspended(&mut self, output_id: u32, suspended: bool) -> bool {
        if suspended {
            self.suspended_outputs.insert(output_id)
        } else {
            self.suspended_outputs.remove(&output_id)
        }
    }

    pub fn all_outputs_suspended(&self) -> bool {
        !self.outputs.is_empty()
            && self.outputs.keys().all(|id| self.suspended_outputs.contains(id))
    }

    pub fn reload_weather(&mut self) -> RendererResult<()> {
        if !self.nasa_materials {
            return Err("weather requires the NASA data material".into());
        }
        let state = crate::weather::WeatherState::load()?.ok_or("weather manifest is not configured")?;
        if self.weather.as_ref().map_or(true, |old| old.sha256 != state.sha256) {
            self.pending_weather = Some(state);
        } else {
            self.weather = Some(state);
        }
        Ok(())
    }

    fn apply_weather(&mut self) -> RendererResult<()> {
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

    /// Evict the Earth preview stack and Moon albedo while a non-Earth body
    /// is selected; restore them before Earth presents again. Runs ahead of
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
                    self.surface_normals.as_ref(),
                    self.night_emission.as_ref(),
                    self.cloud_previews.as_ref(),
                    self.desert_cloud_mask.as_ref(),
                    self.height_preview.as_ref(),
                )?;
                // The evicted stack dropped the live weather upload; re-queue
                // it so `apply_weather` restores binding 11 this same frame.
                if self.weather.is_some() && self.pending_weather.is_none() {
                    self.pending_weather = self.weather.clone();
                }
            }
        } else if self.day_color.is_some() {
            let Some(device_state) = self.device.as_mut() else { return Ok(()); };
            if let Some(textures) = device_state.day_color_textures.as_mut() {
                textures.evict_earth_stack(&device_state.device)?;
            }
        }
        let Some(device_state) = self.device.as_mut() else { return Ok(()); };
        if let Some(star_texture) = device_state.star_texture.as_mut() {
            star_texture.sync_moon(
                &device_state.device,
                self.current_body,
                self.moon_preview.as_ref(),
            )?;
        }
        Ok(())
    }

    pub fn render(&mut self, mut uniforms: FrameUniforms) -> RendererResult<bool> {
        if Self::body_residency_enabled() {
            self.sync_body_residency()?;
        }
        if let Err(error) = self.apply_weather() {
            eprintln!("weather upload failed; retaining previous fields: {error}");
            self.pending_weather = None;
        }
        uniforms.nasa_materials = self.nasa_materials;
        uniforms.nasa_clouds = self.nasa_clouds;
        if let Some(weather) = &self.weather {
            uniforms.weather_valid_unix_utc = weather.valid_unix_utc;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            if (now - weather.aurora_unix_utc).abs() < 6 * 3600 {
                uniforms.aurora_valid_unix_utc = weather.aurora_unix_utc;
            }
            // Off-Earth eviction drops the texture; the flag follows it.
            let resident = self.device.as_ref()
                .and_then(|device| device.day_color_textures.as_ref())
                .is_some_and(|textures| textures.earth_resident);
            uniforms.live_clouds = self.live_clouds_bound && resident && weather.live_clouds(now).is_some();
            uniforms.live_aerosol = uniforms.live_clouds && weather.live_aerosol(now);
            uniforms.live_sea_ice = uniforms.live_clouds && weather.live_sea_ice(now);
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
        // Swap the resident planet texture when the body changed: only the
        // selected body's albedo (and Saturn's ring) stays in VRAM.
        if let Some(device_state) = self.device.as_mut() {
            if let Some(star_texture) = device_state.star_texture.as_mut() {
                star_texture.planets.swap(
                    &device_state.device,
                    star_texture.descriptor_set,
                    self.current_body,
                    &self.planet_previews,
                    self.saturn_ring_preview.as_ref(),
                )?;
            }
        }
        let Some(device) = self.device.as_ref() else {
            return Ok(false);
        };
        let Some(pipeline) = device.pipeline.as_ref() else {
            return Ok(false);
        };
        let mut needs_redraw = self.pending_weather.is_some()
            || !self.vt_pending_jobs.is_empty()
            || self.vt_streamer.as_ref().is_some_and(VirtualTextureStreamer::busy)
            || !self.static_pending_jobs.is_empty()
            || self.static_streamer.as_ref().is_some_and(VirtualTextureStreamer::busy);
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
        let sunrise = earth && sunrise_in_view(&uniforms);
        self.exposure.update(reading, None, sunrise, Instant::now());
        needs_redraw |= self.exposure.converging();
        let camera = camera_settings(uniforms, body_selector, &self.exposure, earth);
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
            // A skipped frame (starved acquire, fence timeout) is not on
            // screen: keep the caller's frame dirty so it is retried.
            match target.render(device, pipeline, uniforms, body_selector, &camera) {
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

    /// Jump cuts (camera or time set over IPC) re-meter instead of easing,
    /// so a capture right after the cut is correctly exposed.
    pub fn snap_exposure(&mut self) {
        self.exposure.cut();
    }

    pub fn exposure_ev(&self) -> f32 {
        self.exposure.ev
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
                if let Some(mut virtual_texture) = device.virtual_texture.take() {
                    virtual_texture.destroy(&device.device, device.command_pool);
                }
                if let Some(mut static_texture) = device.static_texture.take() {
                    static_texture.destroy(&device.device, device.command_pool);
                }
                if let Some(texture) = device.star_texture.as_ref() {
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
