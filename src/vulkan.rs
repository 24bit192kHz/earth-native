use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::CString,
    io::Cursor,
    mem::size_of,
    time::{Duration, Instant},
};

use ash::{util::read_spv, vk, Device, Entry, Instance};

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
    debug_capture::{self, PixelOrder},
    earthvt::{LayerDescriptor, PixelFormat, TextureChannel},
    star_panorama::{load_optional_star_panorama, StarPanorama, StarPanoramaFormat},
    vt_feedback::Feedback,
    vt_streamer::{StreamKind, UploadJob, VirtualTextureStreamer},
};

mod day_color_textures;
mod exposure;
mod frame;
mod memory;
mod post;
#[cfg(test)]
mod tests;
mod textures;
mod vt;

use day_color_textures::PinnedDayColorTextures;
use exposure::{camera_settings, sunrise_in_view, CameraSettings, ExposureController};
use frame::{projected_sphere_half_ndc, ShaderFrame, StarFrame};
use memory::find_readback_memory_type;
use post::{HdrTarget, PostFrame, PostPipeline, HDR_FORMAT};
use textures::{upload_sky_luts, PinnedBgraTexture, PinnedStarTexture, StarTextureResources};
use vt::{
    VirtualTexture, VtKind, STATIC_VT_BUDGET_ENV, STATIC_VT_DEFAULT_BUDGET_MB, STATIC_VT_ENV,
    VT_BUDGET_ENV, VT_DEFAULT_BUDGET_MB, VT_ENV,
};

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

const DEBUG_CAPTURE_INTERVAL: Duration = Duration::from_secs(1);
// GPU frame timing: three timestamp queries per output (frame top, after the
// star draw, after the Earth draw), addressed by output id in a shared pool.
const TIMESTAMP_QUERIES_PER_OUTPUT: u32 = 4;
const TIMESTAMP_OUTPUT_SLOTS: u32 = 32;
// GPU timing is a diagnostics side channel for the status line, sampled once
// every N presented frames per output instead of every frame.
const TIMESTAMP_SAMPLE_EVERY: u32 = 30;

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
    pipeline: Option<Pipeline>,
    star_texture: Option<PinnedStarTexture>,
    // This set-0 material stays resident even when previews are absent. The
    // VT day-colour path is set 1 and can therefore be enabled independently.
    day_color_textures: Option<PinnedDayColorTextures>,
    virtual_texture: Option<VirtualTexture>,
    static_texture: Option<VirtualTexture>,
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
    /// One additive quad per catalogue star, with its own push-constant block.
    star_points_layout: vk::PipelineLayout,
    star_points: vk::Pipeline,
    /// Camera stage: HDR scene target -> swapchain.
    post: PostPipeline,
}

fn uses_textured_celestial_pass(has_panorama: bool, has_moon: bool) -> bool {
    has_panorama || has_moon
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

struct OutputTarget {
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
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
    // First query of this output's slot in DeviceState::timestamp_pool
    // (None once every slot is taken: the output is then not timed).
    query_base: Option<u32>,
    // Raw ticks from the last completed frame: [frame top, after star draw,
    // after Earth draw]. Multiply by DeviceState::timestamp_period_ns.
    /// Frame top, after stars, after the Earth, after the camera stage.
    last_gpu_ticks: [u64; 4],
    // Sample every N submissions, read after that submission's fence signals.
    query_clock: u32,
    query_pending: bool,
    slow_waits: SlowWaitTracker,
    /// Scene-referred radiance target of the camera stage (created on first
    /// render, once the pipeline exists; rebuilt with the extent).
    hdr: Option<HdrTarget>,
    /// Exposure metering of the last completed frame.
    last_meter: Option<post::MeterReading>,
    /// The failure last logged for this output, so a persistent error is
    /// reported once per change instead of every frame.
    failure: Option<String>,
    /// The last failure was VK_ERROR_SURFACE_LOST_KHR.
    surface_lost: bool,
    /// Earliest next swapchain rebuild after a failed one.
    retry_at: Option<Instant>,
}

/// Back-off between swapchain rebuild attempts of a failing output.
const OUTPUT_RETRY_INTERVAL: Duration = Duration::from_secs(1);

struct DebugCapture {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    capacity: vk::DeviceSize,
    monitor_name: String,
    output_name: String,
    pixel_order: PixelOrder,
    pending: bool,
    last_written: Option<Instant>,
    periodic: bool,
    resume_scene: Option<String>,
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
            _ => return Err("debug screenshot readback requires an 8-bit RGBA swapchain".into()),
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
        let pixels = bytes.to_vec();
        device.unmap_memory(self.memory);
        if !debug_capture::submit_frame(&self.output_name, extent.width, extent.height,
            pixels, self.pixel_order, serde_json::json!({"uniforms": uniforms,
                "body_id": body_selector, "viewport": viewport,
                "body_radius_km": crate::body::Body::ALL[body_selector as usize].equatorial_radius_km(),
                "camera_altitude_km": (uniforms.camera_distance as f64 / SCENE_EARTH_RADIUS as f64 - 1.0)
                    * crate::body::Body::ALL[body_selector as usize].equatorial_radius_km(),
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
        let extensions = [vk::KHR_SWAPCHAIN_NAME.as_ptr()];
        let mut features13 = vk::PhysicalDeviceVulkan13Features::default()
            .dynamic_rendering(true)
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
        let create_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_info)
            .enabled_extension_names(&extensions)
            .enabled_features(&base_features)
            .push_next(&mut features13);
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
            pipeline: None,
            star_texture: None,
            day_color_textures: None,
            virtual_texture: None,
            static_texture: None,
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
        let surface_normals = self.surface_normals.as_ref();
        let night_emission = self.night_emission.as_ref();
        let cloud_previews = self.cloud_previews.as_ref();
        let tiling_noise = self.tiling_noise.as_ref();
        let desert_cloud_mask = self.desert_cloud_mask.as_ref();
        let height_preview = self.height_preview.as_ref();
        let moon_preview = self.moon_preview.as_ref();
        let planet_previews = &self.planet_previews;
        let saturn_ring_preview = self.saturn_ring_preview.as_ref();
        let pipeline = Pipeline::create(&device.device, color_format)?;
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
        let built = (|| -> RendererResult<Vec<PinnedBgraTexture>> {
            if uses_textured_celestial_pass(star_panorama.is_some(), moon_preview.is_some()) || planet_previews.any() {
                star_texture = Some(PinnedStarTexture::create(
                    &device.device,
                    &star_resources,
                    star_panorama,
                    moon_preview,
                    self.current_body,
                    planet_previews,
                    saturn_ring_preview,
                )?);
            }
            day_color_textures = Some(match day_color {
                Some(hemispheres) => PinnedDayColorTextures::create(
                    &device.device,
                    &star_resources,
                    hemispheres,
                    surface_normals,
                    night_emission,
                    cloud_previews,
                    tiling_noise,
                    desert_cloud_mask,
                    height_preview,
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
            static_texture = Some(VirtualTexture::create_disabled(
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
            )?);
            upload_sky_luts(&device.device, &star_resources)
        })();
        let sky_luts = match built {
            Ok(luts) => luts,
            Err(error) => {
                unsafe {
                    if let Some(mut texture) = static_texture {
                        texture.destroy(&device.device, device.command_pool);
                    }
                    if let Some(mut texture) = vt {
                        texture.destroy(&device.device, device.command_pool);
                    }
                    if let Some(textures) = day_color_textures.as_ref() {
                        textures.destroy(&device.device);
                    }
                    if let Some(texture) = star_texture.as_ref() {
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

impl Pipeline {
    fn create(device: &Device, color_format: vk::Format) -> RendererResult<Self> {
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
            .descriptor_count(42)];
        let descriptor_pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(2)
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
                .descriptor_count(6),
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
        let push_constants = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(size_of::<ShaderFrame>() as u32)];
        let set_layouts = [star_descriptor_set_layout, vt_descriptor_set_layout];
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
        let earth_textured = create_graphics_pipeline(
            device,
            vertex_module,
            earth_textured_module,
            layout,
            HDR_FORMAT,
            Blend::Transmittance,
        );
        unsafe {
            device.destroy_shader_module(vertex_module, None);
            device.destroy_shader_module(stars_procedural_module, None);
            device.destroy_shader_module(stars_textured_module, None);
            device.destroy_shader_module(earth_module, None);
            device.destroy_shader_module(earth_textured_module, None);
        }
        let earth_textured = match earth_textured {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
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
                        device.destroy_pipeline(stars_procedural, None);
                        device.destroy_pipeline(stars_textured, None);
                        device.destroy_pipeline(earth_procedural, None);
                        device.destroy_pipeline(earth_textured, None);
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
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline(earth_textured, None);
                    device.destroy_pipeline(star_points, None);
                    device.destroy_pipeline_layout(star_points_layout, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        Ok(Self {
            post,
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
        })
    }

    unsafe fn destroy(&self, device: &Device) {
        self.post.destroy(device);
        device.destroy_pipeline(self.stars_procedural, None);
        device.destroy_pipeline(self.stars_textured, None);
        device.destroy_pipeline(self.earth_procedural, None);
        device.destroy_pipeline(self.earth_textured, None);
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
    let entry_name = CString::new("main")?;
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex_module)
            .name(&entry_name),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment_module)
            .name(&entry_name),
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
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let color_blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&color_attachment);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let color_formats = [color_format];
    let mut rendering_info =
        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&color_formats);
    let pipeline_info = [vk::GraphicsPipelineCreateInfo::default()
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
        let surface_format = formats
            .iter()
            .copied()
            .find(|format| {
                format.format == vk::Format::B8G8R8A8_SRGB
                    && format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
            })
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
        // FIFO already provides compositor pacing; asking for an extra image
        // duplicates a full-resolution BGRA surface per output and increases
        // VRAM without improving image quality. Use the surface minimum while
        // respecting the implementation's advertised bounds.
        let min_image_count = capabilities.min_image_count.max(1).min(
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
        // Handles start null and lists empty (destroying a null handle is a
        // no-op), so any failure below releases what was created so far,
        // the new swapchain included.
        let mut target = Self {
            surface,
            swapchain,
            format: surface_format.format,
            extent,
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
            // `query_clock % TIMESTAMP_SAMPLE_EVERY == 0`, otherwise the last
            // sample is reused by status_fields.
            query_clock: 0,
            query_pending: false,
            slow_waits: SlowWaitTracker::default(),
            hdr: None,
            last_meter: None,
            failure: None,
            surface_lost: false,
            retry_at: None,
        };
        let built = (|| -> RendererResult<()> {
            unsafe {
                target.images = device.swapchain_loader.get_swapchain_images(swapchain)?;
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
        self.last_meter = None;
        self.query_pending = false;
        self.needs_recreate = true;
    }

    fn render(
        &mut self,
        device: &DeviceState,
        pipeline: &Pipeline,
        uniforms: FrameUniforms,
        body_selector: f32,
        camera: &CameraSettings,
    ) -> RendererResult<bool> {
        unsafe {
            let capture_buffer = self.debug_capture.as_mut().and_then(|capture| {
                capture.is_due().then_some(capture.buffer)
            });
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
            // Sampled 1/N frames; in between the last sample stays put.
            let query_base = self.query_base.unwrap_or(0);
            let sample_gpu = self.query_base.is_some() && self.query_clock % TIMESTAMP_SAMPLE_EVERY == 0;
            let mut ticks = [0u64; TIMESTAMP_QUERIES_PER_OUTPUT as usize];
            if self.query_pending
                && device
                .device
                .get_query_pool_results(
                    device.timestamp_pool,
                    query_base,
                    &mut ticks,
                    vk::QueryResultFlags::TYPE_64,
                )
                .is_ok()
            {
                self.last_gpu_ticks = ticks;
                self.query_pending = false;
            }
            // The same fence covers the last frame's metering copy.
            if let Some(hdr) = self.hdr.as_mut() {
                if hdr.pending_preexposure.is_some() {
                    hdr.meter_preexposure = hdr.pending_preexposure;
                    self.last_meter = hdr.read_meter();
                }
            }
            if self.hdr.as_ref().map(|hdr| hdr.extent) != Some(self.extent) {
                if let Some(old) = self.hdr.take() {
                    old.destroy(&device.device);
                }
                self.hdr = Some(HdrTarget::create(&device.device, device.memory_properties, &pipeline.post, self.extent)?);
                self.last_meter = None;
            }
            let hdr = self.hdr.as_ref().expect("HDR target created above");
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
            // Non-blocking acquire: timeout 0 polls the compositor for an
            // image without stalling the render thread or churning the
            // swapchain. When the compositor is starving (not releasing
            // images - a known NVIDIA + Hyprland explicit-sync pattern) the
            // frame is skipped and retried on the next timer tick.
            //
            // Recreating the swapchain on mere starvation was a leak: each
            // rebuild allocated a fresh image set that the compositor keeps
            // holding, so VRAM accumulated to ~9 GiB over a long session.
            // Only a genuine surface change (OUT_OF_DATE) rebuilds now.
            let acquired = device.swapchain_loader.acquire_next_image(
                self.swapchain,
                0,
                self.image_available,
                vk::Fence::null(),
            );
            let (image_index, suboptimal) = match acquired {
                Ok(image) => image,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.needs_recreate = true;
                    return Ok(false);
                }
                Err(vk::Result::NOT_READY) | Err(vk::Result::TIMEOUT) => {
                    // Compositor is holding all images; skip this frame and
                    // report it unpresented so the caller keeps the frame
                    // dirty and the next timer tick acquires again.
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            };
            self.needs_recreate |= suboptimal;
            device.device.reset_fences(&[self.in_flight])?;
            let command_buffer = self.command_buffers[image_index as usize];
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
                    TIMESTAMP_QUERIES_PER_OUTPUT,
                );
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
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
            hdr.record_begin(&device.device, command_buffer);
            // The opaque star pass overwrites every pixel of the scene target,
            // so the prior contents are never read; DONT_CARE skips a
            // full-resolution clear on every output every frame. (If the star
            // pass ever gains discarded pixels, restore CLEAR or add depth.)
            let color_attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(hdr.attachment_view)
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE)];
            let rendering_info = vk::RenderingInfo::default()
                .render_area(vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: self.extent,
                })
                .layer_count(1)
                .color_attachments(&color_attachment);
            device
                .device
                .cmd_begin_rendering(command_buffer, &rendering_info);
            let viewport = [vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: self.extent.width as f32,
                height: self.extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }];
            let scissor = [vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: self.extent,
            }];
            let mut shader_frame = ShaderFrame::from_uniforms(uniforms, self.viewport, body_selector);
            // The otherwise unused .w lane carries the camera pre-exposure.
            shader_frame.camera_position_distance[3] = camera.preexposure;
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
            let star_pipeline = if let Some(texture) = device.star_texture.as_ref() {
                device.device.cmd_bind_descriptor_sets(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline.layout,
                    0,
                    &[texture.descriptor_set],
                    &[],
                );
                pipeline.stars_textured
            } else {
                pipeline.stars_procedural
            };
            device.device.cmd_bind_pipeline(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                star_pipeline,
            );
            device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
            // Catalogue stars: one additive quad each, on top of the sky and
            // under the planet (whose opaque disc covers them).
            if let Some(texture) = device.star_texture.as_ref().filter(|texture| texture.star_count > 0) {
                let star_frame = StarFrame::from_uniforms(uniforms, self.viewport, self.extent.width, body_selector);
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
                device.device.cmd_draw(command_buffer, texture.star_count * 6, 1, 0, 0);
                // Different push-constant ranges make the layouts
                // incompatible: restore set 0 and the push constants the
                // body pass expects under the shared layout.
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
            if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    device.timestamp_pool,
                    query_base + 1,
                );
            }
            if let Some(earth_scissor) = self.earth_scissor(uniforms, body_selector) {
                device
                    .device
                    .cmd_set_scissor(command_buffer, 0, &[earth_scissor]);
                let earth_pipeline = if body_selector >= 1.0 {
                    // Jupiter has no virtual-texture bundle; always render the
                    // procedural gas-giant material.
                    pipeline.earth_procedural
                } else if let (Some(textures), Some(virtual_texture)) = (
                    device.day_color_textures.as_ref(),
                    device.virtual_texture.as_ref(),
                ) {
                    device.device.cmd_bind_descriptor_sets(
                        command_buffer,
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline.layout,
                        0,
                        &[textures.descriptor_set, virtual_texture.descriptor_set],
                        &[],
                    );
                    pipeline.earth_textured
                } else {
                    pipeline.earth_procedural
                };
                device.device.cmd_bind_pipeline(
                    command_buffer,
                    vk::PipelineBindPoint::GRAPHICS,
                    earth_pipeline,
                );
                device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
            }
            device.device.cmd_end_rendering(command_buffer);
            if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    device.timestamp_pool,
                    query_base + 2,
                );
            }
            hdr.record_resolve(&device.device, command_buffer);
            hdr.record_bloom(&device.device, command_buffer, &pipeline.post);
            let to_color = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .image(self.images[image_index as usize])
                .subresource_range(range);
            device.device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_color],
            );
            let present_attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(self.views[image_index as usize])
                .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE)];
            let present_info = vk::RenderingInfo::default()
                .render_area(vk::Rect2D {
                    offset: vk::Offset2D { x: 0, y: 0 },
                    extent: self.extent,
                })
                .layer_count(1)
                .color_attachments(&present_attachment);
            device.device.cmd_begin_rendering(command_buffer, &present_info);
            device.device.cmd_set_viewport(command_buffer, 0, &viewport);
            device.device.cmd_set_scissor(command_buffer, 0, &scissor);
            let mut post_frame = camera.post;
            post_frame.projection = [uniforms.tan_half_fov_x, uniforms.tan_half_fov_y, uniforms.focus_x, uniforms.focus_y];
            post_frame.canvas = [uniforms.canvas.x, uniforms.canvas.y, uniforms.canvas.width, uniforms.canvas.height];
            post_frame.viewport = [self.viewport.x, self.viewport.y, self.viewport.width, self.viewport.height];
            device.device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.post.pipeline);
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
            device.device.cmd_draw(command_buffer, 3, 1, 0, 0);
            device.device.cmd_end_rendering(command_buffer);
            if sample_gpu {
                device.device.cmd_write_timestamp(
                    command_buffer,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    device.timestamp_pool,
                    query_base + 3,
                );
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
            if let Some(hdr) = self.hdr.as_mut() {
                hdr.pending_preexposure = Some(camera.preexposure);
            }
            self.query_clock = self.query_clock.wrapping_add(1);
            self.query_pending |= sample_gpu;
            let swapchains = [self.swapchain];
            let image_indices = [image_index];
            let present_info = vk::PresentInfoKHR::default()
                .wait_semaphores(&signal_semaphores)
                .swapchains(&swapchains)
                .image_indices(&image_indices);
            // ash reports SUBOPTIMAL_KHR as `Ok(true)`, never as an error.
            let presented = match device
                .swapchain_loader
                .queue_present(device.queue, &present_info)
            {
                Ok(suboptimal) => {
                    self.needs_recreate |= suboptimal;
                    true
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.needs_recreate = true;
                    false
                }
                Err(error) => return Err(error.into()),
            };
            if capture_buffer.is_some() {
                match device
                    .device
                    .wait_for_fences(&[self.in_flight], true, 3_000_000_000)
                {
                    Ok(()) => {
                        if let Some(capture) = self.debug_capture.as_mut() {
                            capture.write_jpeg(&device.device, self.extent, uniforms, body_selector, self.viewport)?;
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

    fn earth_scissor(&self, uniforms: FrameUniforms, body_selector: f32) -> Option<vk::Rect2D> {
        // Saturn's ring extends beyond two equatorial radii.
        // the scissor is normally sized for. Use a ring-sized radius so the
        // ring isn't cut off at a square box around the planet.
        let scissor_radius = if (body_selector - 4.0).abs() < 0.01 {
            REFERENCE_RING_RADIUS
        } else if body_selector < 0.5 {
            // The Earth's night glows reach 400 km: the aurora and, with or
            // without aurora data, the 630 nm airglow layer.
            SCENE_EARTH_RADIUS * (1.0 + 400.0 / 6378.137)
        } else {
            REFERENCE_GLOW_RADIUS
        };
        let Some((half_ndc_x, half_ndc_y)) = projected_sphere_half_ndc(
            uniforms.camera_distance,
            scissor_radius,
            uniforms.tan_half_fov_x,
            uniforms.tan_half_fov_y,
        ) else {
            return Some(vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: self.extent,
            });
        };
        let center_x = uniforms.focus_x;
        let center_y = uniforms.focus_y;
        let half_width = uniforms.canvas.width * half_ndc_x * 0.5;
        let half_height = uniforms.canvas.height * half_ndc_y * 0.5;
        let left = center_x - half_width;
        let right = center_x + half_width;
        let top = center_y - half_height;
        let bottom = center_y + half_height;
        let local_left = ((left - self.viewport.x) / self.viewport.width * self.extent.width as f32)
            .floor()
            .clamp(0.0, self.extent.width as f32) as u32;
        let local_right = ((right - self.viewport.x) / self.viewport.width
            * self.extent.width as f32)
            .ceil()
            .clamp(0.0, self.extent.width as f32) as u32;
        let local_top = ((top - self.viewport.y) / self.viewport.height * self.extent.height as f32)
            .floor()
            .clamp(0.0, self.extent.height as f32) as u32;
        let local_bottom = ((bottom - self.viewport.y) / self.viewport.height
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
