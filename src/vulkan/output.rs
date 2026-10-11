//! Per-output swapchain targets (`OutputTarget`) and their recovery.

use std::{mem::size_of, time::{Duration, Instant}};

use ash::{vk, Device};

use crate::camera::SCENE_EARTH_RADIUS;

use super::{
    is_device_lost, post, vk_result, LogicalRect, Renderer, RendererResult, REFERENCE_GLOW_RADIUS,
    REFERENCE_RING_RADIUS,
};
use super::capture::DebugCapture;
use super::device::{DeviceState, TIMESTAMP_QUERIES_PER_OUTPUT, TIMESTAMP_SAMPLE_EVERY};
use super::exposure::CameraSettings;
use super::frame::{projected_sphere_half_ndc, FrameUniforms, ShaderFrame, StarFrame};
use super::pipeline::Pipeline;
use super::post::{HdrTarget, PostFrame};

// A fence or acquire wait that takes longer than this is anomalous: a healthy
// idle frame finishes in ~0.2 ms of CPU time and its fence clears long before
// the next frame's wait begins. Everything between this threshold and the 3 s
// bounded cap used to be a silent zone - the compositor or driver could starve
// the sync object for multi-second bursts (observed on NVIDIA + Hyprland
// explicit sync: no pending GPU work, fence signals late, restart fixes it)
// and leave no trace. Slow waits are now logged, and a run of them forces a
// swapchain rebuild so the session self-heals the way a restart would.
pub(super) const SLOW_WAIT_THRESHOLD_MS: f32 = 250.0;

pub(super) const SELF_HEAL_CONSECUTIVE_SLOW_WAITS: u32 = 3;

#[derive(Debug, Default)]
pub(super) struct SlowWaitTracker {
    pub(super) consecutive_slow: u32,
    // Set when the tracker trips; render() recreates the swapchain once and
    // clears it.
    pub(super) self_heal_requested: bool,
}

impl SlowWaitTracker {
    /// Returns true when this individual wait exceeded the slow threshold.
    pub(super) fn record(&mut self, wait_ms: f32) -> bool {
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

    pub(super) fn take_self_heal(&mut self) -> bool {
        std::mem::take(&mut self.self_heal_requested)
    }
}

pub(super) struct OutputTarget {
    pub(super) surface: vk::SurfaceKHR,
    pub(super) swapchain: vk::SwapchainKHR,
    pub(super) format: vk::Format,
    pub(super) extent: vk::Extent2D,
    pub(super) images: Vec<vk::Image>,
    pub(super) views: Vec<vk::ImageView>,
    pub(super) command_buffers: Vec<vk::CommandBuffer>,
    pub(super) image_available: vk::Semaphore,
    // Presentation may still be waiting on a binary semaphore after the
    // graphics fence signals. Associate each signal semaphore with one image
    // and only reuse it after that image has been acquired again.
    pub(super) render_finished: Vec<vk::Semaphore>,
    pub(super) in_flight: vk::Fence,
    pub(super) needs_recreate: bool,
    pub(super) viewport: LogicalRect,
    pub(super) debug_capture: Option<DebugCapture>,
    pub(super) output_name: String,
    pub(super) capture_supported: bool,
    // First query of this output's slot in DeviceState::timestamp_pool
    // (None once every slot is taken: the output is then not timed).
    pub(super) query_base: Option<u32>,
    // Raw ticks from the last completed frame: [frame top, after star draw,
    // after Earth draw]. Multiply by DeviceState::timestamp_period_ns.
    /// Frame top, after stars, after the Earth, after the camera stage.
    pub(super) last_gpu_ticks: [u64; 4],
    // Sample every N submissions, read after that submission's fence signals.
    pub(super) query_clock: u32,
    pub(super) query_pending: bool,
    pub(super) slow_waits: SlowWaitTracker,
    /// Scene-referred radiance target of the camera stage (created on first
    /// render, once the pipeline exists; rebuilt with the extent).
    pub(super) hdr: Option<HdrTarget>,
    /// Exposure metering of the last completed frame.
    pub(super) last_meter: Option<post::MeterReading>,
    /// The failure last logged for this output, so a persistent error is
    /// reported once per change instead of every frame.
    pub(super) failure: Option<String>,
    /// The last failure was VK_ERROR_SURFACE_LOST_KHR.
    pub(super) surface_lost: bool,
    /// Earliest next swapchain rebuild after a failed one.
    pub(super) retry_at: Option<Instant>,
}

/// Back-off between swapchain rebuild attempts of a failing output.
pub(super) const OUTPUT_RETRY_INTERVAL: Duration = Duration::from_secs(1);

impl Renderer {
    pub(super) fn recreate_output(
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

impl OutputTarget {
    pub(super) fn create(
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
    pub(super) fn create_with_old(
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
    pub(super) fn is_live(&self) -> bool {
        self.swapchain != vk::SwapchainKHR::null()
    }

    /// Contain one output's failure: log it once per distinct error and
    /// schedule a rebuild. Only a lost device is handed back to the caller,
    /// since no other output can render either.
    pub(super) fn record_failure(&mut self, output_id: u32, stage: &str, error: Box<dyn std::error::Error>) -> RendererResult<()> {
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

    pub(super) fn record_recovery(&mut self, output_id: u32) {
        self.surface_lost = false;
        self.retry_at = None;
        if let Some(failure) = self.failure.take() {
            eprintln!("earth-native: output {output_id} ({}) recovered after: {failure}", self.output_name);
        }
    }

    /// Destroy the swapchain and everything tied to it, keeping the surface
    /// and the debug-capture request; the output then waits, not live, for
    /// a rebuild from a null old swapchain. The device must be idle.
    pub(super) unsafe fn release_swapchain(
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

    pub(super) fn render(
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

    pub(super) fn earth_scissor(&self, uniforms: FrameUniforms, body_selector: f32) -> Option<vk::Rect2D> {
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

    pub(super) unsafe fn destroy_swapchain_resources(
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

    pub(super) unsafe fn destroy(
        self,
        device: &Device,
        command_pool: vk::CommandPool,
        swapchain_loader: &ash::khr::swapchain::Device,
    ) {
        self.destroy_swapchain_resources(device, command_pool, swapchain_loader);
    }
}
