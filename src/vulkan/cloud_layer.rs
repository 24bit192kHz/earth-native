//! The cloud pre-pass targets (shaders/cloud_layer.frag). Before the scene
//! pass, a full-screen draw of the observed-cloud model works out per scene
//! pixel the cloud the Earth pass would have looked up itself (opacity,
//! albedo, relief light) and the cloud shadows: on the ground and in the
//! air under the cloud tops. The Earth pass reads both at its own pixel
//! through set 2 of the shared pipeline layout. Per output, at the scene
//! raster. Binding 2 is the zoomed cloud volume's bake (cloud_bake.frag),
//! which the pre-pass reads: allocated the first time a view is close
//! enough for the volume, 1 x 1 until then. Bindings 3 and 4 are the max
//! look's aurora (aurora_layer.frag) at half the scene's width and height:
//! allocated the first time an oval stands over the horizon at night.

use ash::{vk, Device};

use super::{find_memory_type, RendererResult};

/// Binding 0, the cloud: opacity, albedo, the key light's relief factor /2
/// (the Sun's with the cloud's own shadow, or the Moon's once the Sun is
/// down at the cloud), the sky's. Binding 1, the shadows: ground, air.
pub(super) const CLOUD_LAYER_FORMATS: [vk::Format; 2] = [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8_UNORM];
/// The bake: the cut's excess (field sd) and the observed top height (km).
pub(super) const CLOUD_BAKE_FORMAT: vk::Format = vk::Format::R16G16_SFLOAT;
/// The aurora in front of the rays' lowest points, and behind them.
pub(super) const AURORA_FORMATS: [vk::Format; 2] = [vk::Format::B10G11R11_UFLOAT_PACK32; 2];
pub(super) fn aurora_extent(scene: vk::Extent2D) -> vk::Extent2D {
    vk::Extent2D { width: scene.width.div_ceil(2).max(1), height: scene.height.div_ceil(2).max(1) }
}
/// The bake spans 1.5 views (a 25 % margin each side) at half the pixels'
/// density along each axis (cloud_volume.glsl BAKE_MARGIN).
pub(super) fn bake_extent(scene: vk::Extent2D) -> vk::Extent2D {
    vk::Extent2D { width: (scene.width * 3).div_ceil(4).max(1), height: (scene.height * 3).div_ceil(4).max(1) }
}
const MAX_TARGETS: u32 = 32;

/// Set layout (set 2 of the shared Earth layout), its pool and sampler.
pub(super) struct CloudLayerShared {
    pub set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    sampler: vk::Sampler,
    /// The bake and the aurora are read between texels (bilinear).
    bake_sampler: vk::Sampler,
}

impl CloudLayerShared {
    pub fn create(device: &Device) -> RendererResult<Self> {
        let bindings = [0, 1, 2, 3, 4].map(|binding| vk::DescriptorSetLayoutBinding::default()
            .binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT));
        unsafe {
            let set_layout = device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)?;
            let sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_TARGETS * 5)];
            let pool = match device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .max_sets(MAX_TARGETS)
                    .pool_sizes(&sizes),
                None,
            ) {
                Ok(pool) => pool,
                Err(error) => {
                    device.destroy_descriptor_set_layout(set_layout, None);
                    return Err(error.into());
                }
            };
            // Read with texelFetch only; nearest keeps a stray sample exact.
            let sampler = match device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST)
                    .min_filter(vk::Filter::NEAREST)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0),
                None,
            ) {
                Ok(sampler) => sampler,
                Err(error) => {
                    device.destroy_descriptor_pool(pool, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                    return Err(error.into());
                }
            };
            let bake_sampler = match device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0),
                None,
            ) {
                Ok(sampler) => sampler,
                Err(error) => {
                    device.destroy_sampler(sampler, None);
                    device.destroy_descriptor_pool(pool, None);
                    device.destroy_descriptor_set_layout(set_layout, None);
                    return Err(error.into());
                }
            };
            Ok(Self { set_layout, pool, sampler, bake_sampler })
        }
    }

    pub unsafe fn destroy(&self, device: &Device) {
        device.destroy_sampler(self.bake_sampler, None);
        device.destroy_sampler(self.sampler, None);
        device.destroy_descriptor_pool(self.pool, None);
        device.destroy_descriptor_set_layout(self.set_layout, None);
    }
}

struct LayerImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl LayerImage {
    unsafe fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        extent: vk::Extent2D,
    ) -> RendererResult<Self> {
        let image = device.create_image(
            &vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D { width: extent.width, height: extent.height, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED)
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
        if let Err(error) = device.bind_image_memory(image, memory, 0) {
            device.destroy_image(image, None);
            device.free_memory(memory, None);
            return Err(error.into());
        }
        let view = match device.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(range()),
            None,
        ) {
            Ok(view) => view,
            Err(error) => {
                device.destroy_image(image, None);
                device.free_memory(memory, None);
                return Err(error.into());
            }
        };
        Ok(Self { image, memory, view })
    }

    unsafe fn destroy(&self, device: &Device) {
        device.destroy_image_view(self.view, None);
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }
}

/// One image of each format, or none.
unsafe fn create_images(
    device: &Device,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    formats: &[vk::Format],
    extent: vk::Extent2D,
) -> RendererResult<Vec<LayerImage>> {
    let mut images: Vec<LayerImage> = Vec::with_capacity(formats.len());
    for format in formats {
        match LayerImage::create(device, memory_properties, *format, extent) {
            Ok(image) => images.push(image),
            Err(error) => {
                for image in &images {
                    image.destroy(device);
                }
                return Err(error);
            }
        }
    }
    Ok(images)
}

/// Images to draw into whole: what they held is dropped.
unsafe fn record_to_attachments(device: &Device, command_buffer: vk::CommandBuffer, images: &[LayerImage]) {
    let barriers: Vec<vk::ImageMemoryBarrier> = images.iter().map(|image| vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::empty())
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .image(image.image)
        .subresource_range(range())).collect();
    device.cmd_pipeline_barrier(
        command_buffer,
        vk::PipelineStageFlags::FRAGMENT_SHADER,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &barriers,
    );
}

/// Images for the Earth pass to read: just drawn (`drawn`), or never.
unsafe fn record_to_sampled(device: &Device, command_buffer: vk::CommandBuffer, images: &[LayerImage], drawn: bool) {
    let (access, layout, stage) = if drawn {
        (vk::AccessFlags::COLOR_ATTACHMENT_WRITE, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
    } else {
        (vk::AccessFlags::empty(), vk::ImageLayout::UNDEFINED, vk::PipelineStageFlags::TOP_OF_PIPE)
    };
    let barriers: Vec<vk::ImageMemoryBarrier> = images.iter().map(|image| vk::ImageMemoryBarrier::default()
        .src_access_mask(access)
        .dst_access_mask(vk::AccessFlags::SHADER_READ)
        .old_layout(layout)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .image(image.image)
        .subresource_range(range())).collect();
    device.cmd_pipeline_barrier(
        command_buffer,
        stage,
        vk::PipelineStageFlags::FRAGMENT_SHADER,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &barriers,
    );
}

fn range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}

pub(super) struct CloudLayer {
    pub extent: vk::Extent2D,
    layers_extent: vk::Extent2D,
    pool: vk::DescriptorPool,
    layers: Vec<LayerImage>,
    pub descriptor_set: vk::DescriptorSet,
    bake: LayerImage,
    pub bake_extent: vk::Extent2D,
    /// The bake is in SHADER_READ_ONLY_OPTIMAL (written, or cleared once).
    bake_ready: bool,
    /// The cloud layer attachments are in SHADER_READ_ONLY_OPTIMAL.
    layers_ready: bool,
    aurora: Vec<LayerImage>,
    pub aurora_extent: vk::Extent2D,
    aurora_ready: bool,
    layer_sampler: vk::Sampler,
    bake_sampler: vk::Sampler,
}

impl CloudLayer {
    pub fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        shared: &CloudLayerShared,
        extent: vk::Extent2D,
    ) -> RendererResult<Self> {
        unsafe {
            // Allocate 1x1 dummy layer images at creation (matching `bake`) so
            // standalone Unreal mode pays 0 MB for unused full-res cloud RTs.
            let dummy = vk::Extent2D { width: 1, height: 1 };
            let mut layers: Vec<LayerImage> = Vec::with_capacity(CLOUD_LAYER_FORMATS.len());
            for format in CLOUD_LAYER_FORMATS {
                match LayerImage::create(device, memory_properties, format, dummy) {
                    Ok(layer) => layers.push(layer),
                    Err(error) => {
                        for layer in &layers {
                            layer.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            let bake_extent = dummy;
            let bake = match LayerImage::create(device, memory_properties, CLOUD_BAKE_FORMAT, bake_extent) {
                Ok(bake) => bake,
                Err(error) => {
                    for layer in &layers {
                        layer.destroy(device);
                    }
                    return Err(error);
                }
            };
            let aurora = match create_images(device, memory_properties, &AURORA_FORMATS, dummy) {
                Ok(aurora) => aurora,
                Err(error) => {
                    for layer in &layers {
                        layer.destroy(device);
                    }
                    bake.destroy(device);
                    return Err(error);
                }
            };
            let set_layouts = [shared.set_layout];
            let descriptor_set = match device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default().descriptor_pool(shared.pool).set_layouts(&set_layouts))
            {
                Ok(sets) => sets[0],
                Err(error) => {
                    for layer in layers.iter().chain(&aurora) {
                        layer.destroy(device);
                    }
                    bake.destroy(device);
                    return Err(error.into());
                }
            };
            let result = Self {
                extent,
                layers_extent: dummy,
                pool: shared.pool,
                layers,
                descriptor_set,
                bake,
                bake_extent,
                bake_ready: false,
                layers_ready: false,
                aurora,
                aurora_extent: dummy,
                aurora_ready: false,
                layer_sampler: shared.sampler,
                bake_sampler: shared.bake_sampler,
            };
            result.write_layer_bindings(device);
            result.write_bake_binding(device);
            result.write_aurora_bindings(device);
            Ok(result)
        }
    }

    unsafe fn write_layer_bindings(&self, device: &Device) {
        let infos: Vec<[vk::DescriptorImageInfo; 1]> = self.layers.iter().map(|layer| [vk::DescriptorImageInfo::default()
            .sampler(self.layer_sampler)
            .image_view(layer.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]).collect();
        let writes: Vec<vk::WriteDescriptorSet> = infos.iter().enumerate().map(|(binding, info)| vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set)
            .dst_binding(binding as u32)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(info)).collect();
        device.update_descriptor_sets(&writes, &[]);
    }

    /// Grows the cloud layer attachments to full scene extent on the first Live
    /// cloud pre-pass. Caller must ensure the previous frame's fence completed.
    pub unsafe fn ensure_layers(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
    ) -> RendererResult<()> {
        if self.layers_extent == self.extent {
            return Ok(());
        }
        let mut created = Vec::with_capacity(CLOUD_LAYER_FORMATS.len());
        for format in CLOUD_LAYER_FORMATS {
            match LayerImage::create(device, memory_properties, format, self.extent) {
                Ok(layer) => created.push(layer),
                Err(error) => {
                    for layer in &created { layer.destroy(device); }
                    return Err(error);
                }
            }
        }
        for old in std::mem::replace(&mut self.layers, created) {
            old.destroy(device);
        }
        self.layers_extent = self.extent;
        self.layers_ready = false;
        self.write_layer_bindings(device);
        Ok(())
    }

    /// Shrinks both full-res layer RTs and bake RT back to 1x1 dummies when
    /// switching into standalone Unreal mode (frees 28-44 MiB VRAM).
    pub unsafe fn shrink_to_dummy(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
    ) -> RendererResult<()> {
        let dummy = vk::Extent2D { width: 1, height: 1 };
        if self.layers_extent != dummy {
            let mut created = Vec::with_capacity(CLOUD_LAYER_FORMATS.len());
            for format in CLOUD_LAYER_FORMATS {
                match LayerImage::create(device, memory_properties, format, dummy) {
                    Ok(layer) => created.push(layer),
                    Err(error) => {
                        for layer in &created { layer.destroy(device); }
                        return Err(error);
                    }
                }
            }
            for old in std::mem::replace(&mut self.layers, created) {
                old.destroy(device);
            }
            self.layers_extent = dummy;
            self.layers_ready = false;
            self.write_layer_bindings(device);
        }
        if self.bake_extent != dummy {
            let bake = LayerImage::create(device, memory_properties, CLOUD_BAKE_FORMAT, dummy)?;
            self.bake.destroy(device);
            self.bake = bake;
            self.bake_extent = dummy;
            self.bake_ready = false;
            self.write_bake_binding(device);
        }
        Ok(())
    }

    /// Gives the aurora its images, the first time one is drawn. Only between
    /// this output's frames, as `ensure_bake`.
    pub unsafe fn ensure_aurora(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
    ) -> RendererResult<()> {
        self.resize_aurora(device, memory_properties, aurora_extent(self.extent))
    }

    /// Takes them back, for the look that has no use for them.
    pub unsafe fn drop_aurora(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
    ) -> RendererResult<()> {
        self.resize_aurora(device, memory_properties, vk::Extent2D { width: 1, height: 1 })
    }

    unsafe fn resize_aurora(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        extent: vk::Extent2D,
    ) -> RendererResult<()> {
        if self.aurora_extent == extent {
            return Ok(());
        }
        let created = create_images(device, memory_properties, &AURORA_FORMATS, extent)?;
        for old in std::mem::replace(&mut self.aurora, created) {
            old.destroy(device);
        }
        self.aurora_extent = extent;
        self.aurora_ready = false;
        self.write_aurora_bindings(device);
        Ok(())
    }

    unsafe fn write_aurora_bindings(&self, device: &Device) {
        for (binding, image) in (3..).zip(&self.aurora) {
            let info = [vk::DescriptorImageInfo::default()
                .sampler(self.bake_sampler)
                .image_view(image.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            device.update_descriptor_sets(&[vk::WriteDescriptorSet::default()
                .dst_set(self.descriptor_set)
                .dst_binding(binding)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&info)], &[]);
        }
    }

    /// Without an aurora this frame the Earth pass still binds it (once, after
    /// creation).
    pub unsafe fn record_aurora_idle(&mut self, device: &Device, command_buffer: vk::CommandBuffer) {
        if !self.aurora_ready {
            record_to_sampled(device, command_buffer, &self.aurora, false);
            self.aurora_ready = true;
        }
    }

    /// Opens the aurora pass's rendering scope.
    pub unsafe fn record_aurora_begin(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        record_to_attachments(device, command_buffer, &self.aurora);
        let attachments: Vec<vk::RenderingAttachmentInfo> = self.aurora.iter().map(|image| vk::RenderingAttachmentInfo::default()
            .image_view(image.view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)).collect();
        device.cmd_begin_rendering(command_buffer, &vk::RenderingInfo::default()
            .render_area(vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.aurora_extent })
            .layer_count(1)
            .color_attachments(&attachments));
    }

    /// Closes it and hands the layers to the Earth pass.
    pub unsafe fn record_aurora_end(&mut self, device: &Device, command_buffer: vk::CommandBuffer) {
        device.cmd_end_rendering(command_buffer);
        record_to_sampled(device, command_buffer, &self.aurora, true);
        self.aurora_ready = true;
    }

    unsafe fn write_bake_binding(&self, device: &Device) {
        let info = [vk::DescriptorImageInfo::default()
            .sampler(self.bake_sampler)
            .image_view(self.bake.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        device.update_descriptor_sets(&[vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set)
            .dst_binding(2)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&info)], &[]);
    }

    /// Gives the bake its full size, the first time a view wants the
    /// volume. Only between this output's frames (its last command buffer
    /// has completed: the descriptor set is not in use).
    pub unsafe fn ensure_bake(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
    ) -> RendererResult<()> {
        let wanted = bake_extent(self.extent);
        if self.bake_extent == wanted {
            return Ok(());
        }
        let bake = LayerImage::create(device, memory_properties, CLOUD_BAKE_FORMAT, wanted)?;
        self.bake.destroy(device);
        self.bake = bake;
        self.bake_extent = wanted;
        self.bake_ready = false;
        self.write_bake_binding(device);
        Ok(())
    }

    /// Without a bake this frame, the pre-pass still binds it: make sure it
    /// is in the layout its descriptor names (once, after creation).
    pub unsafe fn record_bake_idle(&mut self, device: &Device, command_buffer: vk::CommandBuffer) {
        if self.bake_ready {
            return;
        }
        let to_sampled = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(self.bake.image)
            .subresource_range(range());
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_sampled],
        );
        self.bake_ready = true;
    }

    /// When the cloud pre-pass is skipped (e.g. standalone max-realism mode),
    /// ensure set 2's images sit in `SHADER_READ_ONLY_OPTIMAL` once after creation.
    pub unsafe fn record_idle(&mut self, device: &Device, command_buffer: vk::CommandBuffer) {
        self.record_bake_idle(device, command_buffer);
        if self.layers_ready {
            return;
        }
        let to_sampled: Vec<vk::ImageMemoryBarrier> = self.layers.iter().map(|layer| vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(layer.image)
            .subresource_range(range())).collect();
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &to_sampled,
        );
        self.layers_ready = true;
    }

    /// Opens the bake's rendering scope (last frame's pre-pass read it).
    pub unsafe fn record_bake_begin(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        let to_attachment = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.bake.image)
            .subresource_range(range());
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_attachment],
        );
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(self.bake.view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let rendering_info = vk::RenderingInfo::default()
            .render_area(vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.bake_extent })
            .layer_count(1)
            .color_attachments(&attachment);
        device.cmd_begin_rendering(command_buffer, &rendering_info);
    }

    /// Closes the bake's scope and hands it to the pre-pass.
    pub unsafe fn record_bake_end(&mut self, device: &Device, command_buffer: vk::CommandBuffer) {
        device.cmd_end_rendering(command_buffer);
        let to_sampled = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(self.bake.image)
            .subresource_range(range());
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_sampled],
        );
        self.bake_ready = true;
    }

    pub unsafe fn destroy(&self, device: &Device) {
        let _ = device.free_descriptor_sets(self.pool, &[self.descriptor_set]);
        for layer in self.layers.iter().chain(&self.aurora) {
            layer.destroy(device);
        }
        self.bake.destroy(device);
    }

    /// Opens the pre-pass's rendering scope. Last frame's Earth pass read
    /// the layers; every pixel it reads is rewritten, so the old contents
    /// are discarded.
    pub unsafe fn record_begin(&self, device: &Device, command_buffer: vk::CommandBuffer) {
        let to_attachment: Vec<vk::ImageMemoryBarrier> = self.layers.iter().map(|layer| vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(layer.image)
            .subresource_range(range())).collect();
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &to_attachment,
        );
        let attachments: Vec<vk::RenderingAttachmentInfo> = self.layers.iter().map(|layer| vk::RenderingAttachmentInfo::default()
            .image_view(layer.view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)).collect();
        let rendering_info = vk::RenderingInfo::default()
            .render_area(vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: self.extent })
            .layer_count(1)
            .color_attachments(&attachments);
        device.cmd_begin_rendering(command_buffer, &rendering_info);
    }

    /// Closes the scope and hands the layers to the Earth pass's fragment
    /// shader.
    pub unsafe fn record_end(&mut self, device: &Device, command_buffer: vk::CommandBuffer) {
        device.cmd_end_rendering(command_buffer);
        let to_sampled: Vec<vk::ImageMemoryBarrier> = self.layers.iter().map(|layer| vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(layer.image)
            .subresource_range(range())).collect();
        device.cmd_pipeline_barrier(
            command_buffer,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &to_sampled,
        );
        self.layers_ready = true;
    }
}
