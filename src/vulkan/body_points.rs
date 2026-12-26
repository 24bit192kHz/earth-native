//! The bodies the camera sees but the body pass does not draw: the other
//! planets, the Earth and its Moon seen from elsewhere, written each frame
//! into a small uniform block (set 3 of the shared layout) that the star
//! pass reads (stars_textured.frag `bodies`) to draw each as a point of
//! light or, once it spans a pixel, a small sunlit disc.

use std::ptr;

use ash::{vk, Device};

use super::{find_memory_type, RendererResult};

/// At most this many bodies a frame (the planets, the brightest moons,
/// dwarf planets and asteroids in view, brightest first).
pub const MAX_BODY_POINTS: usize = 64;
const MAX_TARGETS: u32 = 32;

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

/// A second textured globe the star pass traces: the planet seen from its
/// moon (or Charon from Pluto), filling much of the sky.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct Companion {
    /// xyz: centre relative to the camera in the drawn body's scene units;
    /// w: equatorial radius in those units (0: none).
    pub centre_radius: [f32; 4],
    /// Rows: its +X, +Y, +Z axes in the scene frame (world to body).
    /// x.w: polar over equatorial radius; y.w: true albedo; z.w: Minnaert k.
    pub axis_x: [f32; 4],
    pub axis_y: [f32; 4],
    pub axis_z: [f32; 4],
    /// xyz: unit direction from it to the Sun (scene); w: sunlight there
    /// (1 / au^2).
    pub sun: [f32; 4],
    /// rgb: its colour; w: flags, 1 = Saturn's rings, 2 = balance the map's
    /// colour to it (the planets), 4 = a map is resident.
    pub colour: [f32; 4],
    /// rgb: Minnaert's k for red, green, blue; w: unused.
    pub limb: [f32; 4],
}

/// The uniform block's layout (std140: arrays of vec4 only).
#[repr(C)]
#[derive(Clone, Copy)]
struct BodyPointsBlock {
    count: [u32; 4],
    points: [BodyPoint; MAX_BODY_POINTS],
    drawn: DrawnBody,
    companion: Companion,
}

/// Set layout (set 3 of the shared layout) and its pool.
pub(super) struct BodyPointsShared {
    pub set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
}

impl BodyPointsShared {
    pub fn create(device: &Device) -> RendererResult<Self> {
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        unsafe {
            let set_layout = device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)?;
            let sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(MAX_TARGETS)];
            match device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .max_sets(MAX_TARGETS)
                    .pool_sizes(&sizes),
                None,
            ) {
                Ok(pool) => Ok(Self { set_layout, pool }),
                Err(error) => {
                    device.destroy_descriptor_set_layout(set_layout, None);
                    Err(error.into())
                }
            }
        }
    }

    pub unsafe fn destroy(&self, device: &Device) {
        device.destroy_descriptor_pool(self.pool, None);
        device.destroy_descriptor_set_layout(self.set_layout, None);
    }
}

/// One output's block: host-coherent, mapped for its lifetime. Written
/// after the output's fence, so the GPU never reads it mid-write.
pub(super) struct BodyPointsBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    pool: vk::DescriptorPool,
    pub descriptor_set: vk::DescriptorSet,
}

impl BodyPointsBuffer {
    pub fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        shared: &BodyPointsShared,
    ) -> RendererResult<Self> {
        let size = size_of::<BodyPointsBlock>() as u64;
        unsafe {
            let buffer = device.create_buffer(&vk::BufferCreateInfo::default()
                .size(size).usage(vk::BufferUsageFlags::UNIFORM_BUFFER).sharing_mode(vk::SharingMode::EXCLUSIVE), None)?;
            let requirements = device.get_buffer_memory_requirements(buffer);
            let memory_type = match find_memory_type(memory_properties, requirements.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT) {
                Ok(index) => index,
                Err(error) => {
                    device.destroy_buffer(buffer, None);
                    return Err(error);
                }
            };
            let memory = match device.allocate_memory(&vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size).memory_type_index(memory_type), None) {
                Ok(memory) => memory,
                Err(error) => {
                    device.destroy_buffer(buffer, None);
                    return Err(error.into());
                }
            };
            let cleanup = |device: &Device| {
                device.destroy_buffer(buffer, None);
                device.free_memory(memory, None);
            };
            if let Err(error) = device.bind_buffer_memory(buffer, memory, 0) {
                cleanup(device);
                return Err(error.into());
            }
            let mapped = match device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) {
                Ok(mapped) => mapped.cast::<u8>(),
                Err(error) => {
                    cleanup(device);
                    return Err(error.into());
                }
            };
            ptr::write_bytes(mapped, 0, size as usize);
            let layouts = [shared.set_layout];
            let descriptor_set = match device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default().descriptor_pool(shared.pool).set_layouts(&layouts)) {
                Ok(mut sets) => sets.remove(0),
                Err(error) => {
                    device.unmap_memory(memory);
                    cleanup(device);
                    return Err(error.into());
                }
            };
            let info = [vk::DescriptorBufferInfo::default().buffer(buffer).offset(0).range(size)];
            let write = [vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&info)];
            device.update_descriptor_sets(&write, &[]);
            Ok(Self { buffer, memory, mapped, pool: shared.pool, descriptor_set })
        }
    }

    /// Writes this frame's bodies (at most `MAX_BODY_POINTS`), the drawn
    /// body's parameters and the companion globe.
    pub fn write(&self, points: &[BodyPoint], drawn: DrawnBody, companion: Companion) {
        let mut block = BodyPointsBlock { count: [0; 4], points: [BodyPoint::default(); MAX_BODY_POINTS], drawn, companion };
        let count = points.len().min(MAX_BODY_POINTS);
        block.points[..count].copy_from_slice(&points[..count]);
        block.count[0] = count as u32;
        unsafe {
            ptr::copy_nonoverlapping((&block as *const BodyPointsBlock).cast::<u8>(), self.mapped, size_of::<BodyPointsBlock>());
        }
    }

    pub unsafe fn destroy(&self, device: &Device) {
        let _ = device.free_descriptor_sets(self.pool, &[self.descriptor_set]);
        device.unmap_memory(self.memory);
        device.destroy_buffer(self.buffer, None);
        device.free_memory(self.memory, None);
    }
}
