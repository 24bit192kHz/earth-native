//! Camera stage. Every scene pass writes scene-linear, pre-exposed radiance
//! into a half-float target; this stage builds that target's mip pyramid (the
//! lens-glare and metering source) and draws the final image through a
//! lens/sensor model into the swapchain.

use std::{io::Cursor, mem::size_of};

use ash::{util::read_spv, vk, Device};

use crate::frame::*;
use super::{find_memory_type, find_readback_memory_type, RendererResult};

pub(super) const HDR_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
/// Bloom writes RGB only (alpha is never read): 32-bit packed float halves
/// bloom VRAM and memory bandwidth across both monitors with zero visual loss.
pub(super) const BLOOM_FORMAT: vk::Format = vk::Format::B10G11R11_UFLOAT_PACK32;
/// Exposure metering reads the first pyramid level at most this wide.
const METER_MAX_WIDTH: u32 = 64;
/// The meter's draws render this many pixels per meter texel along each
/// axis; box-filtered mip levels average them down to the meter grid.
const METER_SUPERSAMPLE_LEVELS: u32 = 2;
const MAX_TARGETS: u32 = 32;

pub(super) struct PostPipeline {
    set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    pub layout: vk::PipelineLayout,
    pub pipeline: vk::Pipeline,
    /// Specialized camera-stage pipeline for standalone Unreal mode (CLOUD_LOOK=1).
    pub pipeline_unreal: vk::Pipeline,
    /// The same two into a still (between.rs).
    pub still: [vk::Pipeline; 2],
    /// Half-resolution near-field glare (bloom.frag) into `BLOOM_FORMAT`.
    pub bloom_pipeline: vk::Pipeline,
    sampler: vk::Sampler,
}

impl PostPipeline {
    pub fn create(device: &Device, swapchain_format: vk::Format) -> RendererResult<Self> {
        let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/earth.vert.spv"))))?;
        let fragment_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/post.frag.spv"))))?;
        let bloom_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/bloom.frag.spv"))))?;
        // 0: the HDR pyramid, 1: the half-resolution bloom.
        let bindings = [0, 1].map(|binding| vk::DescriptorSetLayoutBinding::default()
            .binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT));
        unsafe {
            let set_layout = device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)?;
            // Three sets per target (camera, fine and coarse bloom passes),
            // two images each.
            let sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_TARGETS * 6)];
            let pool = match device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .max_sets(MAX_TARGETS * 3)
                    .pool_sizes(&sizes),
                None,
            ) {
                Ok(pool) => pool,
                Err(error) => {
                    device.destroy_descriptor_set_layout(set_layout, None);
                    return Err(error.into());
                }
            };
            let set_layouts = [set_layout];
            let push = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                .size(size_of::<PostFrame>() as u32)];
            let layout = match device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts).push_constant_ranges(&push),
                None,
            ) {
                Ok(layout) => layout,
                Err(error) => {
                    device.destroy_descriptor_pool(pool, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                    return Err(error.into());
                }
            };
            let sampler = match device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .min_lod(0.0)
                    .max_lod(vk::LOD_CLAMP_NONE),
                None,
            ) {
                Ok(sampler) => sampler,
                Err(error) => {
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(pool, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                    return Err(error.into());
                }
            };
            let destroy_all = |device: &Device| {
                device.destroy_sampler(sampler, None);
                device.destroy_pipeline_layout(layout, None);
                device.destroy_descriptor_pool(pool, None);
                device.destroy_descriptor_set_layout(set_layout, None);
            };
            let vertex = match device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vertex_code), None) {
                Ok(module) => module,
                Err(error) => {
                    destroy_all(device);
                    return Err(error.into());
                }
            };
            let fragment = match device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&fragment_code), None) {
                Ok(module) => module,
                Err(error) => {
                    device.destroy_shader_module(vertex, None);
                    destroy_all(device);
                    return Err(error.into());
                }
            };
            let bloom_fragment = match device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&bloom_code), None) {
                Ok(module) => module,
                Err(error) => {
                    device.destroy_shader_module(fragment, None);
                    device.destroy_shader_module(vertex, None);
                    destroy_all(device);
                    return Err(error.into());
                }
            };
            let pipeline = super::create_graphics_pipeline(
                device, vertex, fragment, layout, swapchain_format, super::Blend::Opaque);
            let pipeline_unreal = super::create_graphics_pipeline_with_flags(
                device, vertex, fragment, layout, swapchain_format, super::Blend::Opaque,
                vk::PipelineCreateFlags::empty(), 0, false, 1);
            let still = [0, 1].map(|look| super::create_graphics_pipeline_with_flags(
                device, vertex, fragment, layout, super::between::STILL_FORMAT, super::Blend::Opaque,
                vk::PipelineCreateFlags::empty(), 0, false, look));
            let bloom_pipeline = super::create_graphics_pipeline(
                device, vertex, bloom_fragment, layout, BLOOM_FORMAT, super::Blend::Opaque);
            device.destroy_shader_module(vertex, None);
            device.destroy_shader_module(fragment, None);
            device.destroy_shader_module(bloom_fragment, None);
            match (pipeline, pipeline_unreal, still, bloom_pipeline) {
                (Ok(pipeline), Ok(pipeline_unreal), [Ok(live), Ok(unreal)], Ok(bloom_pipeline)) => {
                    Ok(Self { set_layout, pool, layout, pipeline, pipeline_unreal, still: [live, unreal], bloom_pipeline, sampler })
                }
                (pipeline, pipeline_unreal, [live, unreal], bloom_pipeline) => {
                    for made in [pipeline, pipeline_unreal, live, unreal, bloom_pipeline].into_iter().flatten() {
                        device.destroy_pipeline(made, None);
                    }
                    destroy_all(device);
                    Err("could not create the camera-stage pipelines".into())
                }
            }
        }
    }

    pub unsafe fn destroy(&self, device: &Device) {
        device.destroy_pipeline(self.pipeline, None);
        device.destroy_pipeline(self.pipeline_unreal, None);
        self.still.iter().for_each(|&pipeline| device.destroy_pipeline(pipeline, None));
        device.destroy_pipeline(self.bloom_pipeline, None);
        device.destroy_sampler(self.sampler, None);
        device.destroy_pipeline_layout(self.layout, None);
        device.destroy_descriptor_pool(self.pool, None);
        device.destroy_descriptor_set_layout(self.set_layout, None);
    }
}

pub(super) struct HdrTarget {
    pool: vk::DescriptorPool,
    image: vk::Image,
    memory: vk::DeviceMemory,
    pub attachment_view: vk::ImageView,
    sampled_view: vk::ImageView,
    pub descriptor_set: vk::DescriptorSet,
    pub extent: vk::Extent2D,
    mip_levels: u32,
    /// Bloom (bloom.frag): levels 1-2 at half resolution plus levels 3+
    /// from a one-eighth-resolution pass; each with the set its pass reads.
    bloom: BloomImage,
    coarse: BloomImage,
    meter_extent: vk::Extent2D,
    /// The meter's own scene-luminance image (earth_textured.frag
    /// METER_MODE): level 0 is drawn, the last level is the meter grid.
    meter_image: vk::Image,
    meter_image_memory: vk::DeviceMemory,
    meter_view: vk::ImageView,
    meter_buffer: vk::Buffer,
    meter_memory: vk::DeviceMemory,
    meter_ptr: *const u16,
    /// Pre-exposure of the frame whose pyramid the meter buffer holds.
    pub meter_preexposure: Option<f32>,
    /// Pre-exposure of the frame being recorded (becomes the meter's on
    /// completion).
    pub pending_preexposure: Option<f32>,
    /// The Moon of the frame the meter buffer holds, and of the frame being
    /// recorded (`MoonMeter`).
    pub meter_moon: Option<MoonMeter>,
    pub pending_moon: Option<MoonMeter>,
    /// Least share of the frame the subject must weigh for a reading: 2 %
    /// near the Earth (under that the exposure holds, with no flash when it
    /// comes back), a tenth of a percent far out, where the Earth seen from
    /// the Moon is 2 degrees across and is the subject.
    pub meter_min_share: f32,
    pub pending_min_share: f32,
}

fn full_mip_count(extent: vk::Extent2D) -> u32 {
    u32::BITS - extent.width.max(extent.height).max(1).leading_zeros()
}

impl HdrTarget {
    pub fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        post: &PostPipeline,
        extent: vk::Extent2D,
    ) -> RendererResult<Self> {
        // bloom.frag caps pyramid reads at mip 9 (10 levels total: 0..=9), so
        // building mips 10-11 wasted two sequential blits and barriers per output.
        let mip_levels = full_mip_count(extent).min(10);
        let mut meter_level = 0;
        while (extent.width >> meter_level) > METER_MAX_WIDTH && meter_level + 1 < mip_levels {
            meter_level += 1;
        }
        let meter_extent = vk::Extent2D {
            width: (extent.width >> meter_level).max(1),
            height: (extent.height >> meter_level).max(1),
        };
        unsafe {
            let image = device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(HDR_FORMAT)
                    .extent(vk::Extent3D { width: extent.width, height: extent.height, depth: 1 })
                    .mip_levels(mip_levels)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED
                        | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )?;
            let requirements = device.get_image_memory_requirements(image);
            let memory = match find_memory_type(memory_properties, requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .and_then(|index| Ok(device.allocate_memory(
                    &vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index), None)?))
            {
                Ok(memory) => memory,
                Err(error) => {
                    device.destroy_image(image, None);
                    return Err(error);
                }
            };
            let cleanup_image = |device: &Device| {
                device.destroy_image(image, None);
                device.free_memory(memory, None);
            };
            if let Err(error) = device.bind_image_memory(image, memory, 0) {
                cleanup_image(device);
                return Err(error.into());
            }
            let view = |levels: u32| {
                device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(HDR_FORMAT)
                        .subresource_range(vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(levels)
                            .layer_count(1)),
                    None,
                )
            };
            let attachment_view = match view(1) {
                Ok(view) => view,
                Err(error) => {
                    cleanup_image(device);
                    return Err(error.into());
                }
            };
            let sampled_view = match view(mip_levels) {
                Ok(view) => view,
                Err(error) => {
                    device.destroy_image_view(attachment_view, None);
                    cleanup_image(device);
                    return Err(error.into());
                }
            };
            let cleanup_views = |device: &Device| {
                device.destroy_image_view(sampled_view, None);
                device.destroy_image_view(attachment_view, None);
                cleanup_image(device);
            };
            let set_layouts = [post.set_layout];
            let descriptor_set = match device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default().descriptor_pool(post.pool).set_layouts(&set_layouts))
            {
                Ok(sets) => sets[0],
                Err(error) => {
                    cleanup_views(device);
                    return Err(error.into());
                }
            };
            let info = [vk::DescriptorImageInfo::default()
                .sampler(post.sampler)
                .image_view(sampled_view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            device.update_descriptor_sets(&[vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&info)], &[]);
            let meter_bytes = u64::from(meter_extent.width) * u64::from(meter_extent.height) * 8;
            let cleanup_set = |device: &Device| {
                let _ = device.free_descriptor_sets(post.pool, &[descriptor_set]);
                cleanup_views(device);
            };
            let meter_buffer = match device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(meter_bytes)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            ) {
                Ok(buffer) => buffer,
                Err(error) => {
                    cleanup_set(device);
                    return Err(error.into());
                }
            };
            let buffer_requirements = device.get_buffer_memory_requirements(meter_buffer);
            let meter_memory = match find_readback_memory_type(
                memory_properties,
                buffer_requirements.memory_type_bits,
            )
            .and_then(|index| Ok(device.allocate_memory(
                &vk::MemoryAllocateInfo::default().allocation_size(buffer_requirements.size).memory_type_index(index), None)?))
            {
                Ok(memory) => memory,
                Err(error) => {
                    device.destroy_buffer(meter_buffer, None);
                    cleanup_set(device);
                    return Err(error);
                }
            };
            let mapped = device.bind_buffer_memory(meter_buffer, meter_memory, 0).and_then(|()| {
                device.map_memory(meter_memory, 0, meter_bytes, vk::MemoryMapFlags::empty())
            });
            let meter_ptr = match mapped {
                Ok(pointer) => pointer as *const u16,
                Err(error) => {
                    device.destroy_buffer(meter_buffer, None);
                    device.free_memory(meter_memory, None);
                    cleanup_set(device);
                    return Err(error.into());
                }
            };
            let mut target = Self {
                pool: post.pool,
                image,
                memory,
                attachment_view,
                sampled_view,
                descriptor_set,
                extent,
                mip_levels,
                meter_extent,
                meter_image: vk::Image::null(),
                meter_image_memory: vk::DeviceMemory::null(),
                meter_view: vk::ImageView::null(),
                meter_buffer,
                meter_memory,
                meter_ptr,
                meter_preexposure: None,
                pending_preexposure: None,
                meter_moon: None,
                pending_moon: None,
                meter_min_share: 0.02,
                pending_min_share: 0.02,
                bloom: BloomImage::empty(extent, 2),
                coarse: BloomImage::empty(extent, 8),
            };
            if let Err(error) = target.create_bloom(device, memory_properties, post) {
                target.destroy(device);
                return Err(error);
            }
            Ok(target)
        }
    }

    unsafe fn create_bloom(&mut self, device: &Device, memory_properties: vk::PhysicalDeviceMemoryProperties, post: &PostPipeline) -> RendererResult<()> {
        self.bloom.create(device, memory_properties, post)?;
        self.coarse.create(device, memory_properties, post)?;
        let info = |view| [vk::DescriptorImageInfo::default().sampler(post.sampler).image_view(view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let (scene, bloom, coarse) = (info(self.sampled_view), info(self.bloom.view), info(self.coarse.view));
        fn write<'a>(set: vk::DescriptorSet, binding: u32, info: &'a [vk::DescriptorImageInfo; 1]) -> vk::WriteDescriptorSet<'a> {
            vk::WriteDescriptorSet::default()
                .dst_set(set).dst_binding(binding).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(info)
        }
        // Camera pass: pyramid + bloom. Fine pass: pyramid + coarse. The
        // coarse pass reads only the pyramid (its binding 1 repeats it).
        device.update_descriptor_sets(&[
            write(self.descriptor_set, 1, &bloom),
            write(self.bloom.set, 0, &scene),
            write(self.bloom.set, 1, &coarse),
            write(self.coarse.set, 0, &scene),
            write(self.coarse.set, 1, &scene),
        ], &[]);
        Ok(())
    }

    /// The bloom passes (coarse, then fine): after `record_resolve`, before
    /// the camera pass samples the result.
    pub unsafe fn record_bloom(&self, device: &Device, command_buffer: vk::CommandBuffer, post: &PostPipeline) {
        self.coarse.record(device, command_buffer, post, 1.0);
        self.bloom.record(device, command_buffer, post, 0.0);
    }

    /// Lazily allocates `meter_image` only when Live exposure metering runs.
    pub unsafe fn ensure_meter_image(&mut self, device: &Device, memory_properties: vk::PhysicalDeviceMemoryProperties) -> RendererResult<()> {
        if self.meter_image != vk::Image::null() {
            return Ok(());
        }
        self.create_meter_image(device, memory_properties)
    }

    unsafe fn create_meter_image(&mut self, device: &Device, memory_properties: vk::PhysicalDeviceMemoryProperties) -> RendererResult<()> {
        let extent = self.meter_render_extent();
        self.meter_image = device.create_image(
            &vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(HDR_FORMAT)
                .extent(vk::Extent3D { width: extent.width, height: extent.height, depth: 1 })
                .mip_levels(METER_SUPERSAMPLE_LEVELS + 1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED),
            None,
        )?;
        let requirements = device.get_image_memory_requirements(self.meter_image);
        let index = find_memory_type(memory_properties, requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        self.meter_image_memory = device.allocate_memory(
            &vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index), None)?;
        device.bind_image_memory(self.meter_image, self.meter_image_memory, 0)?;
        self.meter_view = device.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(self.meter_image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(HDR_FORMAT)
                .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)),
            None,
        )?;
        Ok(())
    }

    /// The meter's draws cover this raster (the meter grid, supersampled).
    pub fn meter_render_extent(&self) -> vk::Extent2D {
        vk::Extent2D {
            width: self.meter_extent.width << METER_SUPERSAMPLE_LEVELS,
            height: self.meter_extent.height << METER_SUPERSAMPLE_LEVELS,
        }
    }

    /// Clears the meter image and begins rendering into it; the caller
    /// draws the Earth's meter pipelines, then `record_meter_end`.
    pub unsafe fn record_meter_begin(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.meter_image)
            .subresource_range(self.levels(0, 1));
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(self.meter_view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.0; 4] } })];
        device.cmd_begin_rendering(command_buffer, &vk::RenderingInfo::default()
            .render_area(vk::Rect2D { offset: vk::Offset2D::default(), extent: self.meter_render_extent() })
            .layer_count(1)
            .color_attachments(&attachment));
    }

    /// Ends the meter's draws, box-filters them down to the meter grid and
    /// copies that to the host-visible buffer `read_meter` reads.
    pub unsafe fn record_meter_end(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        device.cmd_end_rendering(command_buffer);
        let to_source = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .image(self.meter_image)
            .subresource_range(self.levels(0, 1));
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[to_source]);
        let render = self.meter_render_extent();
        for level in 1..=METER_SUPERSAMPLE_LEVELS {
            let to_destination = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(self.meter_image)
                .subresource_range(self.levels(level, 1));
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[to_destination]);
            let corner = |mip: u32| vk::Offset3D { x: (render.width >> mip) as i32, y: (render.height >> mip) as i32, z: 1 };
            let layers = |mip| vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(mip).layer_count(1);
            let blit = [vk::ImageBlit::default()
                .src_subresource(layers(level - 1))
                .src_offsets([vk::Offset3D::default(), corner(level - 1)])
                .dst_subresource(layers(level))
                .dst_offsets([vk::Offset3D::default(), corner(level)])];
            device.cmd_blit_image(command_buffer, self.meter_image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.meter_image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &blit, vk::Filter::LINEAR);
            let to_next_source = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(self.meter_image)
                .subresource_range(self.levels(level, 1));
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[to_next_source]);
        }
        let copy = [vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(METER_SUPERSAMPLE_LEVELS)
                .layer_count(1))
            .image_extent(vk::Extent3D { width: self.meter_extent.width, height: self.meter_extent.height, depth: 1 })];
        device.cmd_copy_image_to_buffer(command_buffer, self.meter_image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            self.meter_buffer, &copy);
        let host_read = [vk::BufferMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ)
            .buffer(self.meter_buffer)
            .size(vk::WHOLE_SIZE)];
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST,
            vk::DependencyFlags::empty(), &[], &host_read, &[]);
    }

    pub unsafe fn destroy(&self, device: &Device) {
        self.bloom.destroy(device, self.pool);
        self.coarse.destroy(device, self.pool);
        device.destroy_image_view(self.meter_view, None);
        device.destroy_image(self.meter_image, None);
        device.free_memory(self.meter_image_memory, None);
        device.unmap_memory(self.meter_memory);
        device.destroy_buffer(self.meter_buffer, None);
        device.free_memory(self.meter_memory, None);
        let _ = device.free_descriptor_sets(self.pool, &[self.descriptor_set]);
        device.destroy_image_view(self.sampled_view, None);
        device.destroy_image_view(self.attachment_view, None);
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }

    fn levels(&self, base: u32, count: u32) -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(base)
            .level_count(count)
            .layer_count(1)
    }

    /// Level 0 becomes the scene passes' colour attachment. The previous
    /// frame's reads are complete: this output's fence was waited on.
    ///
    /// `keep` preserves the last frame's level 0 for a partial redraw (the
    /// camera pass left every level readable).
    pub unsafe fn record_begin(&self, device: &Device, command_buffer: vk::CommandBuffer, keep: bool) {
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(if keep { vk::AccessFlags::SHADER_READ } else { vk::AccessFlags::empty() })
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ)
            .old_layout(if keep { vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL } else { vk::ImageLayout::UNDEFINED })
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.image)
            .subresource_range(self.levels(0, 1));
        device.cmd_pipeline_barrier(
            command_buffer,
            if keep { vk::PipelineStageFlags::FRAGMENT_SHADER } else { vk::PipelineStageFlags::TOP_OF_PIPE },
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }

    /// Another strip of a scene drawn in several submissions: after the
    /// strip before it.
    pub unsafe fn record_continue(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        let access = vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ;
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(access)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.image)
            .subresource_range(self.levels(0, 1));
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
    }

    /// Box-filtered pyramid, then every level readable by the camera pass.
    pub unsafe fn record_resolve(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        let mut initial_barriers = Vec::with_capacity(2);
        initial_barriers.push(vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .image(self.image)
            .subresource_range(self.levels(0, 1)));
        if self.mip_levels > 1 {
            // Batch all mip 1..N UNDEFINED -> TRANSFER_DST transitions into one barrier.
            initial_barriers.push(vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(self.image)
                .subresource_range(self.levels(1, self.mip_levels - 1)));
        }
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &initial_barriers);
        for level in 1..self.mip_levels {
            let source = [
                vk::Offset3D::default(),
                vk::Offset3D {
                    x: (self.extent.width >> (level - 1)).max(1) as i32,
                    y: (self.extent.height >> (level - 1)).max(1) as i32,
                    z: 1,
                },
            ];
            let destination = [
                vk::Offset3D::default(),
                vk::Offset3D {
                    x: (self.extent.width >> level).max(1) as i32,
                    y: (self.extent.height >> level).max(1) as i32,
                    z: 1,
                },
            ];
            let layers = |mip| vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(mip)
                .layer_count(1);
            let blit = [vk::ImageBlit::default()
                .src_subresource(layers(level - 1))
                .src_offsets(source)
                .dst_subresource(layers(level))
                .dst_offsets(destination)];
            device.cmd_blit_image(command_buffer, self.image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &blit, vk::Filter::LINEAR);
            let to_next_source = vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .image(self.image)
                .subresource_range(self.levels(level, 1));
            device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &[to_next_source]);
        }
        let to_shader = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE | vk::AccessFlags::TRANSFER_READ)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(self.image)
            .subresource_range(self.levels(0, self.mip_levels));
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &[to_shader]);
    }

    /// Reads the metering level of the last completed frame (frame.rs
    /// `read_meter`). Call only after this output's fence has signalled.
    pub fn read_meter(&self) -> Option<MeterReading> {
        let preexposure = self.meter_preexposure?;
        let (width, height) = (self.meter_extent.width as usize, self.meter_extent.height as usize);
        let texels = unsafe { std::slice::from_raw_parts(self.meter_ptr, width * height * 4) };
        let texels = texels.chunks_exact(4).map(|texel| [0, 1, 2, 3].map(|c| crate::sky::f16_to_f32(texel[c])));
        read_meter(texels, width, height, preexposure, self.meter_moon.as_ref(), self.meter_min_share)
    }
}

/// One bloom render target (a fraction of the output's size) and the
/// descriptor set its pass samples through.
struct BloomImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    extent: vk::Extent2D,
    set: vk::DescriptorSet,
}

impl BloomImage {
    fn empty(extent: vk::Extent2D, divisor: u32) -> Self {
        Self {
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            extent: vk::Extent2D { width: extent.width.div_ceil(divisor).max(1), height: extent.height.div_ceil(divisor).max(1) },
            set: vk::DescriptorSet::null(),
        }
    }

    unsafe fn create(&mut self, device: &Device, memory_properties: vk::PhysicalDeviceMemoryProperties, post: &PostPipeline) -> RendererResult<()> {
        self.image = device.create_image(
            &vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(BLOOM_FORMAT)
                .extent(vk::Extent3D { width: self.extent.width, height: self.extent.height, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED),
            None,
        )?;
        let requirements = device.get_image_memory_requirements(self.image);
        let index = find_memory_type(memory_properties, requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        self.memory = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index), None)?;
        device.bind_image_memory(self.image, self.memory, 0)?;
        self.view = device.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(self.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(BLOOM_FORMAT)
                .subresource_range(vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)),
            None,
        )?;
        let set_layouts = [post.set_layout];
        self.set = device.allocate_descriptor_sets(
            &vk::DescriptorSetAllocateInfo::default().descriptor_pool(post.pool).set_layouts(&set_layouts))?[0];
        Ok(())
    }

    unsafe fn record(&self, device: &Device, command_buffer: vk::CommandBuffer, post: &PostPipeline, pass: f32) {
        let range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
        let to_attachment = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::DependencyFlags::empty(), &[], &[], &[to_attachment]);
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(self.view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let area = vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.extent };
        device.cmd_begin_rendering(command_buffer, &vk::RenderingInfo::default()
            .render_area(area).layer_count(1).color_attachments(&attachment));
        device.cmd_set_viewport(command_buffer, 0, &[vk::Viewport {
            x: 0.0, y: 0.0, width: self.extent.width as f32, height: self.extent.height as f32,
            min_depth: 0.0, max_depth: 1.0,
        }]);
        device.cmd_set_scissor(command_buffer, 0, &[area]);
        device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, post.bloom_pipeline);
        device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, post.layout, 0, &[self.set], &[]);
        let constants = PostFrame { tone: [pass, 0.0, 0.0, 0.0], ..PostFrame::default() };
        device.cmd_push_constants(command_buffer, post.layout, vk::ShaderStageFlags::FRAGMENT, 0,
            std::slice::from_raw_parts((&constants as *const PostFrame).cast::<u8>(), size_of::<PostFrame>()));
        device.cmd_draw(command_buffer, 3, 1, 0, 0);
        device.cmd_end_rendering(command_buffer);
        let to_sampled = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(self.image)
            .subresource_range(range);
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &[to_sampled]);
    }

    unsafe fn destroy(&self, device: &Device, pool: vk::DescriptorPool) {
        if self.set != vk::DescriptorSet::null() {
            let _ = device.free_descriptor_sets(pool, &[self.set]);
        }
        device.destroy_image_view(self.view, None);
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }
}

#[cfg(test)]
mod meter_tests {
    use super::*;

    fn frame(lit_share: f32) -> Vec<MeterSample> {
        // 1000 equal texels: twilit ones over night ones, ~3 stops apart.
        let lit = (lit_share * 1000.0).round() as usize;
        let mut samples: Vec<MeterSample> = (0..1000)
            .map(|i| if i < lit {
                MeterSample { luminance: 3.0e-6, weight: 1.0, lit: 1.0, city: 0.0 }
            } else {
                MeterSample { luminance: 4.0e-7, weight: 1.0, lit: 0.0, city: 0.0 }
            })
            .collect();
        samples.sort_by(|a, b| a.luminance.total_cmp(&b.luminance));
        samples
    }

    #[test]
    fn key_slides_across_the_twilight_to_night_gap() {
        let mut previous: Option<(f32, f32)> = None;
        for step in 0..=40 {
            let samples = frame(0.40 - step as f32 * 0.01);
            let (key, lit, _) = windowed_key(&samples, 1000.0);
            if let Some((previous_key, previous_lit)) = previous {
                assert!((key.log2() - previous_key.log2()).abs() < 0.35, "key jumped at step {step}");
                assert!((lit - previous_lit).abs() <= 0.101, "sunlit weight jumped at step {step}");
            }
            previous = Some((key, lit));
        }
        // Clear of the window the key is the plain percentile again.
        let (key, lit, _) = windowed_key(&frame(0.40), 1000.0);
        assert!((key / 3.0e-6 - 1.0).abs() < 1.0e-3 && lit == 1.0);
        let (key, lit, _) = windowed_key(&frame(0.0), 1000.0);
        assert!((key / 4.0e-7 - 1.0).abs() < 1.0e-3 && lit == 0.0);
    }
}
