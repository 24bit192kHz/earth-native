//! The bodies the camera sees but the body pass does not draw: the other
//! planets, the Earth and its Moon seen from elsewhere, written each frame
//! into a small uniform block (set 3 of the shared layout) that the star
//! pass reads (stars_textured.frag `bodies`) to draw each as a point of
//! light or, once it spans a pixel, a small sunlit disc. The nearest ones
//! are globes with their maps instead (`Globe`).

use std::ptr;

use ash::{vk, Device};

use crate::frame::*;
use super::{find_memory_type, RendererResult};

/// Blocks: one for the drawn body and one a globe, for each output.
const MAX_TARGETS: u32 = 32 * (1 + MAX_GLOBES as u32);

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

/// One globe's block of one output: host-coherent, mapped for its lifetime. Written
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
    /// body's parameters. `units`: a length in its scene units over the same
    /// length in those the points' distances are in.
    pub fn write(&self, points: &[BodyPoint], drawn: DrawnBody, units: f32) {
        let mut block = BodyPointsBlock { count: [0; 4], points: [BodyPoint::default(); MAX_BODY_POINTS], drawn };
        let count = points.len().min(MAX_BODY_POINTS);
        for (slot, point) in block.points.iter_mut().zip(points) {
            *slot = *point;
            slot.sun_direction[3] *= units;
        }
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
