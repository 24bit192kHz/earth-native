//! Debug frame capture (`DebugCapture`).

use std::time::{Duration, Instant};

use ash::{vk, Device};

use crate::{camera::SCENE_EARTH_RADIUS, debug_capture::{self, PixelOrder}};

use super::{LogicalRect, RendererResult};
use super::frame::FrameUniforms;
use super::memory::find_readback_memory_type;

pub(super) const DEBUG_CAPTURE_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct DebugCapture {
    pub(super) buffer: vk::Buffer,
    pub(super) memory: vk::DeviceMemory,
    pub(super) capacity: vk::DeviceSize,
    pub(super) monitor_name: String,
    pub(super) output_name: String,
    pub(super) pixel_order: PixelOrder,
    pub(super) pending: bool,
    pub(super) last_written: Option<Instant>,
    pub(super) periodic: bool,
    pub(super) resume_scene: Option<String>,
}

impl DebugCapture {
    pub(super) fn create(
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

    pub(super) fn is_due(&self) -> bool {
        self.pending || (self.periodic && self.last_written
            .map(|last_written| last_written.elapsed() >= DEBUG_CAPTURE_INTERVAL)
            .unwrap_or(true))
    }

    pub(super) fn set_scene(&mut self, scene_name: &str) {
        self.output_name = format!("scene-{scene_name}-{}", self.monitor_name);
        self.pending = true;
        self.last_written = None;
    }

    pub(super) unsafe fn write_jpeg(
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

    pub(super) unsafe fn destroy(&self, device: &Device) {
        device.destroy_buffer(self.buffer, None);
        device.free_memory(self.memory, None);
    }
}
