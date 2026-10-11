//! Buffer/image allocation helpers: staging buffers, image allocations, mip
//! uploads and memory-type selection.

use std::ptr;

use ash::{vk, Device};

use crate::star_panorama::StarPanoramaMip;

use super::RendererResult;

pub(super) fn create_image_view(device: &Device, image: vk::Image, format: vk::Format, view_type: vk::ImageViewType, layers: u32) -> RendererResult<vk::ImageView> {
    let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(layers);
    Ok(unsafe { device.create_image_view(&vk::ImageViewCreateInfo::default().image(image).view_type(view_type).format(format).subresource_range(range), None)? })
}

pub(super) struct StagingBuffer {
    pub(super) buffer: vk::Buffer,
    pub(super) memory: vk::DeviceMemory,
}

pub(super) struct ImageAllocation {
    pub(super) image: vk::Image,
    pub(super) memory: vk::DeviceMemory,
}

impl StagingBuffer {
    pub(super) unsafe fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        bytes: &[u8],
    ) -> RendererResult<Self> {
        let size = u64::try_from(bytes.len()).map_err(|_| "star panorama exceeds Vulkan size")?;
        let create_info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = device.create_buffer(&create_info, None)?;
        let requirements = device.get_buffer_memory_requirements(buffer);
        // Prefer coherent host memory so the per-texture flush path below is
        // skipped; fall back to any host-visible type. Same bytes either way.
        let memory_type_index = match find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        )
        .or_else(|_| {
            find_memory_type(
                memory_properties,
                requirements.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
            )
        }) {
            Ok(index) => index,
            Err(error) => {
                device.destroy_buffer(buffer, None);
                return Err(error);
            }
        };
        let host_coherent = memory_properties.memory_types[memory_type_index as usize]
            .property_flags
            .contains(vk::MemoryPropertyFlags::HOST_COHERENT);
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index);
        let memory = match device.allocate_memory(&allocate_info, None) {
            Ok(memory) => memory,
            Err(error) => {
                device.destroy_buffer(buffer, None);
                return Err(error.into());
            }
        };
        if let Err(error) = device.bind_buffer_memory(buffer, memory, 0) {
            device.free_memory(memory, None);
            device.destroy_buffer(buffer, None);
            return Err(error.into());
        }
        let mapped = match device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) {
            Ok(mapped) => mapped,
            Err(error) => {
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
                return Err(error.into());
            }
        };
        ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
        if !host_coherent {
            let ranges = [vk::MappedMemoryRange::default()
                .memory(memory)
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            if let Err(error) = device.flush_mapped_memory_ranges(&ranges) {
                device.unmap_memory(memory);
                device.free_memory(memory, None);
                device.destroy_buffer(buffer, None);
                return Err(error.into());
            }
        }
        device.unmap_memory(memory);
        Ok(Self { buffer, memory })
    }

    pub(super) unsafe fn destroy(self, device: &Device) {
        device.destroy_buffer(self.buffer, None);
        device.free_memory(self.memory, None);
    }
}

impl ImageAllocation {
    pub(super) unsafe fn create_array(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        width: u32,
        height: u32,
        array_layers: u32,
        usage: vk::ImageUsageFlags,
    ) -> RendererResult<Self> {
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(array_layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = device.create_image(&image_info, None)?;
        let requirements = device.get_image_memory_requirements(image);
        let memory_type_index = match find_memory_type(memory_properties, requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL) {
            Ok(index) => index,
            Err(error) => { device.destroy_image(image, None); return Err(error); }
        };
        let memory = match device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(memory_type_index), None) {
            Ok(memory) => memory,
            Err(error) => { device.destroy_image(image, None); return Err(error.into()); }
        };
        if let Err(error) = device.bind_image_memory(image, memory, 0) {
            device.free_memory(memory, None); device.destroy_image(image, None); return Err(error.into());
        }
        Ok(Self { image, memory })
    }

    pub(super) unsafe fn create_mipped(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        width: u32,
        height: u32,
        mip_levels: u32,
        needs_blit: bool,
    ) -> RendererResult<Self> {
        // TRANSFER_SRC opts the image out of lossless compression on several
        // drivers; request it only when the mip-bake blit loop will use it.
        let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED
            | if needs_blit { vk::ImageUsageFlags::TRANSFER_SRC } else { vk::ImageUsageFlags::empty() };
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(mip_levels)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = device.create_image(&image_info, None)?;
        let requirements = device.get_image_memory_requirements(image);
        let memory_type_index = match find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        ) {
            Ok(index) => index,
            Err(error) => {
                device.destroy_image(image, None);
                return Err(error);
            }
        };
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index);
        let memory = match device.allocate_memory(&allocate_info, None) {
            Ok(memory) => memory,
            Err(error) => {
                device.destroy_image(image, None);
                return Err(error.into());
            }
        };
        if let Err(error) = device.bind_image_memory(image, memory, 0) {
            device.free_memory(memory, None);
            device.destroy_image(image, None);
            return Err(error.into());
        }
        Ok(Self { image, memory })
    }

    pub(super) unsafe fn destroy(self, device: &Device) {
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }
}

pub(super) unsafe fn upload_staging_mip_image(
    device: &Device,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    staging_buffer: vk::Buffer,
    image: vk::Image,
    mips: &[StarPanoramaMip],
    mip_levels: u32,
) -> RendererResult<()> {
    let allocate_info = vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool)
        .level(vk::CommandBufferLevel::PRIMARY)
        .command_buffer_count(1);
    let command_buffer = device.allocate_command_buffers(&allocate_info)?[0];
    let upload = (|| -> RendererResult<()> {
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        device.begin_command_buffer(command_buffer, &begin_info)?;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(0)
            .level_count(mip_levels)
            .base_array_layer(0)
            .layer_count(1);
        let to_transfer = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .image(image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_transfer],
        );
        let copy = mips
            .iter()
            .enumerate()
            .map(|(mip_level, mip)| {
                vk::BufferImageCopy::default()
                    .buffer_offset(mip.byte_offset)
                    .buffer_row_length(0)
                    .buffer_image_height(0)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .mip_level(mip_level as u32)
                            .base_array_layer(0)
                            .layer_count(1),
                    )
                    .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                    .image_extent(vk::Extent3D {
                        width: mip.width,
                        height: mip.height,
                        depth: 1,
                    })
            })
            .collect::<Vec<_>>();
        device.cmd_copy_buffer_to_image(
            command_buffer,
            staging_buffer,
            image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &copy,
        );
        for level in mips.len() as u32..mip_levels {
            let previous = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).base_mip_level(level - 1)
                .level_count(1).base_array_layer(0).layer_count(1);
            let to_source = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL).new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(image).subresource_range(previous);
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[to_source]);
            let layers = |mip| vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(mip).layer_count(1);
            let end = |mip: u32| vk::Offset3D { x: (mips[0].width >> mip).max(1) as i32,
                y: (mips[0].height >> mip).max(1) as i32, z: 1 };
            let blit = vk::ImageBlit::default().src_subresource(layers(level - 1))
                .src_offsets([vk::Offset3D::default(), end(level - 1)])
                .dst_subresource(layers(level)).dst_offsets([vk::Offset3D::default(), end(level)]);
            device.cmd_blit_image(command_buffer, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[blit], vk::Filter::LINEAR);
            // Return the source to the common layout before the final whole-image barrier.
            let restore = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_READ).dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL).new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(image).subresource_range(previous);
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[restore]);
        }
        let to_sampled = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_sampled],
        );
        device.end_command_buffer(command_buffer)?;
        let command_buffers = [command_buffer];
        let submit_info = [vk::SubmitInfo::default().command_buffers(&command_buffers)];
        device.queue_submit(queue, &submit_info, vk::Fence::null())?;
        device.queue_wait_idle(queue)?;
        Ok(())
    })();
    if upload.is_err() {
        let _ = device.queue_wait_idle(queue);
    }
    device.free_command_buffers(command_pool, &[command_buffer]);
    upload
}

/// Memory for buffers the CPU reads back (the exposure meter, frame
/// captures). HOST_VISIBLE | HOST_COHERENT alone picked the first such type,
/// which with resizable BAR is device-local VRAM mapped over PCIe: every CPU
/// read was an uncached bus round trip, and the per-frame meter conversion
/// alone took ~20 % of the renderer's CPU. Prefer cached system memory.
pub(super) fn find_readback_memory_type(
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    compatible_types: u32,
) -> RendererResult<u32> {
    let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED;
    let pick = |required: vk::MemoryPropertyFlags, avoid_device_local: bool| (0..memory_properties.memory_type_count).find(|&index| {
        let properties = memory_properties.memory_types[index as usize].property_flags;
        compatible_types & (1 << index) != 0 && properties.contains(required)
            && !(avoid_device_local && properties.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
    });
    pick(wanted, true)
        .or_else(|| pick(wanted, false))
        .or_else(|| pick(vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT, true))
        .map_or_else(|| find_memory_type(memory_properties, compatible_types,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT), Ok)
}

pub(super) fn find_memory_type(
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    compatible_types: u32,
    required: vk::MemoryPropertyFlags,
) -> RendererResult<u32> {
    for index in 0..memory_properties.memory_type_count {
        let supported = compatible_types & (1_u32 << index) != 0;
        let properties = memory_properties.memory_types[index as usize].property_flags;
        if supported && properties.contains(required) {
            return Ok(index);
        }
    }
    Err("no Vulkan memory type supports the required texture allocation properties".into())
}
