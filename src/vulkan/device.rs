//! Logical device bring-up: `DeviceState` and `Renderer::ensure_device`.

use ash::{vk, Device};

use super::{Renderer, RendererResult};
use super::day_color_textures::PinnedDayColorTextures;
use super::pipeline::Pipeline;
use super::textures::{PinnedBgraTexture, PinnedStarTexture};
use super::vt::VirtualTexture;

// GPU frame timing: three timestamp queries per output (frame top, after the
// star draw, after the Earth draw), addressed by output id in a shared pool.
pub(super) const TIMESTAMP_QUERIES_PER_OUTPUT: u32 = 4;
pub(super) const TIMESTAMP_OUTPUT_SLOTS: u32 = 32;
// GPU timing is a diagnostics side channel for the status line, sampled once
// every N presented frames per output instead of every frame.
pub(super) const TIMESTAMP_SAMPLE_EVERY: u32 = 30;

/// Free list of the timestamp pool's per-output slots. Output ids are
/// Wayland global names, which keep growing across hotplugs, so
/// `id % TIMESTAMP_OUTPUT_SLOTS` let two live outputs share (and corrupt)
/// one slot; a slot now belongs to one output until it is destroyed.
#[derive(Debug)]
pub(super) struct TimestampSlots {
    pub(super) free: Vec<u32>,
}

impl TimestampSlots {
    pub(super) fn new() -> Self {
        Self { free: (0..TIMESTAMP_OUTPUT_SLOTS).rev().collect() }
    }

    /// The first query index of a free slot.
    pub(super) fn acquire(&mut self) -> Option<u32> {
        self.free.pop().map(|slot| slot * TIMESTAMP_QUERIES_PER_OUTPUT)
    }

    pub(super) fn release(&mut self, query_base: u32) {
        let slot = query_base / TIMESTAMP_QUERIES_PER_OUTPUT;
        if slot < TIMESTAMP_OUTPUT_SLOTS && !self.free.contains(&slot) {
            self.free.push(slot);
        }
    }
}

pub(super) struct DeviceState {
    pub(super) physical_device: vk::PhysicalDevice,
    pub(super) memory_properties: vk::PhysicalDeviceMemoryProperties,
    pub(super) queue_family: u32,
    pub(super) device: Device,
    pub(super) queue: vk::Queue,
    pub(super) command_pool: vk::CommandPool,
    // Shared GPU timing pool; each OutputTarget owns TIMESTAMP_QUERIES_PER_OUTPUT
    // queries from a slot handed out by `timestamp_slots`.
    pub(super) timestamp_pool: vk::QueryPool,
    pub(super) timestamp_slots: TimestampSlots,
    pub(super) timestamp_period_ns: f32,
    pub(super) swapchain_loader: ash::khr::swapchain::Device,
    pub(super) pipeline: Option<Pipeline>,
    pub(super) star_texture: Option<PinnedStarTexture>,
    // This set-0 material stays resident even when previews are absent. The
    // VT day-colour path is set 1 and can therefore be enabled independently.
    pub(super) day_color_textures: Option<PinnedDayColorTextures>,
    pub(super) virtual_texture: Option<VirtualTexture>,
    pub(super) static_texture: Option<VirtualTexture>,
    /// Atmosphere tables bound at 17..=19 of the Earth set.
    pub(super) sky_luts: Vec<PinnedBgraTexture>,
}

impl Renderer {
    pub(super) fn ensure_device(&mut self, surface: vk::SurfaceKHR) -> RendererResult<()> {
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
}
