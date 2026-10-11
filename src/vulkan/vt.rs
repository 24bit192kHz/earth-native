//! Virtual texturing: slot allocation, the GPU-side `VirtualTexture`, its
//! staging ring and the upload pump.

use std::{mem::size_of, ptr, time::Instant};

use ash::{vk, Device, Instance};

use crate::{
    earthvt::{
        LayerDescriptor, PixelFormat, TextureChannel, TileKey, TileRequest, LAYER_FLAG_CLAMP_Y,
        LAYER_FLAG_SRGB, LAYER_FLAG_WRAP_X, PADDED_TILE_SIZE,
    },
    vt_feedback::OutputDescriptor,
    vt_streamer::{StreamError, UploadJob, VirtualTextureStreamer},
};

use super::{is_device_lost, Renderer, RendererResult};
use super::frame::FrameUniforms;
use super::memory::{create_image_view, find_memory_type, ImageAllocation};

pub(super) const VT_ATLAS_FORMAT: vk::Format = vk::Format::BC7_SRGB_BLOCK;
pub(super) const VT_PAGE_TABLE_FORMAT: vk::Format = vk::Format::R32_UINT;
pub(super) const VT_ENV: &str = "EARTH_NATIVE_EARTHVT";
pub(super) const VT_BUDGET_ENV: &str = "EARTH_NATIVE_EARTHVT_BUDGET_MB";
/// Atlas budgets. A view needs ~70-100 day tiles and ~20-60 static tiles
/// (about one texel per pixel over 3440x1440 + 2560x1080); the budgets hold
/// several times that as cache, and batched streaming refills the rest in a
/// few frames. Native A/B captures and live ISS motion validate the smaller
/// budgets; environment overrides still support larger desktops.
pub(super) const VT_DEFAULT_BUDGET_MB: u32 = 24;
pub(super) const STATIC_VT_DEFAULT_BUDGET_MB: u64 = 24;
pub(super) const STATIC_VT_ENV: &str = "EARTH_NATIVE_STATIC_VT";
pub(super) const STATIC_VT_BUDGET_ENV: &str = "EARTH_NATIVE_STATIC_VT_BUDGET_MB";
pub(super) const VT_ATLAS_SIZE: u32 = PADDED_TILE_SIZE;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(super) struct VtParams {
    pub(super) base_dimensions_mip_count_enabled: [u32; 4],
    pub(super) page_table_dimensions_slots_tile_size: [u32; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VtSlotState {
    Free,
    Pending(TileKey),
    Resident(TileKey),
    Evicting(TileKey),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtSlotAllocation {
    pub slot: u32,
    pub evicted: Option<TileKey>,
}

#[derive(Debug)]
pub struct VtSlotAllocator {
    pub(super) slots: Vec<VtSlotState>,
    pub(super) last_used: Vec<u64>,
    pub(super) clock: u64,
}

impl VtSlotAllocator {
    pub fn new(slot_budget: u32) -> RendererResult<Self> {
        if slot_budget == 0 {
            return Err("virtual-texture slot budget must be non-zero".into());
        }
        Ok(Self {
            slots: vec![VtSlotState::Free; slot_budget as usize],
            last_used: vec![0; slot_budget as usize],
            clock: 0,
        })
    }

    /// Whether `key` already owns a slot (uploaded, or upload in flight).
    pub fn holds(&self, key: TileKey) -> bool {
        self.slots.iter().any(|state| matches!(state, VtSlotState::Resident(k) | VtSlotState::Pending(k) if *k == key))
    }

    /// Refresh recency for resident tiles the current view still samples, so
    /// eviction takes tiles that left the view rather than the oldest upload
    /// (which evicted the always-visible coarse mips and thrashed).
    pub fn touch_visible(&mut self, visible: &std::collections::HashSet<TileKey>) {
        if visible.is_empty() {
            return;
        }
        self.clock = self.clock.saturating_add(1);
        for (slot, state) in self.slots.iter().enumerate() {
            if let VtSlotState::Resident(key) = state {
                if visible.contains(key) {
                    self.last_used[slot] = self.clock;
                }
            }
        }
    }

    pub fn request(&mut self, key: TileKey) -> Option<VtSlotAllocation> {
        if let Some(slot) = self
            .slots
            .iter()
            .position(|state| *state == VtSlotState::Resident(key))
        {
            self.clock = self.clock.saturating_add(1);
            self.last_used[slot] = self.clock;
            return None;
        }
        if self.slots.contains(&VtSlotState::Pending(key)) {
            return None;
        }
        let slot = self.slots.iter().position(|state| *state == VtSlotState::Free)
            .or_else(|| self.slots.iter().enumerate()
                .filter(|(_, state)| matches!(state, VtSlotState::Resident(_)))
                .min_by_key(|(index, _)| (self.last_used[*index], *index))
                .map(|(index, _)| index))?;
        let evicted = match self.slots[slot] {
            VtSlotState::Resident(old) => {
                self.slots[slot] = VtSlotState::Evicting(old);
                Some(old)
            }
            _ => None,
        };
        self.slots[slot] = VtSlotState::Pending(key);
        self.clock = self.clock.saturating_add(1);
        self.last_used[slot] = self.clock;
        Some(VtSlotAllocation { slot: slot as u32, evicted })
    }

    pub fn mark_resident(&mut self, slot: u32, key: TileKey) -> bool {
        let Some(state) = self.slots.get_mut(slot as usize) else { return false };
        if *state != VtSlotState::Pending(key) && *state != VtSlotState::Evicting(key) { return false; }
        *state = VtSlotState::Resident(key);
        true
    }

    pub(super) fn cancel_pending(&mut self, slot: u32, key: TileKey, evicted: Option<TileKey>) {
        if let Some(state) = self.slots.get_mut(slot as usize) {
            *state = evicted.map(VtSlotState::Resident).unwrap_or(VtSlotState::Free);
            if matches!(*state, VtSlotState::Resident(_)) {
                self.last_used[slot as usize] = self.clock;
            }
        }
        let _ = key;
    }
}

/// Which virtual texture an instance is: the monthly 500 m day colour, or
/// the static layers (night lights, NASA cloud map, relief normals) whose
/// three finest levels stream and whose tails stay resident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VtKind {
    Day,
    Static,
}

/// Levels of the static layers that stream (32K, 16K, 8K); coarser ones are
/// the resident tails.
pub(super) const STATIC_VT_MIPS: u16 = 3;

impl VtKind {
    /// Atlas formats in payload order (one per layer).
    pub(super) fn atlas_formats(self) -> &'static [vk::Format] {
        match self {
            Self::Day => &[VT_ATLAS_FORMAT],
            Self::Static => &[vk::Format::BC4_UNORM_BLOCK, vk::Format::BC4_UNORM_BLOCK, vk::Format::BC5_UNORM_BLOCK],
        }
    }

    pub(super) fn pixel_formats(self) -> &'static [PixelFormat] {
        match self {
            Self::Day => &[PixelFormat::Bc7],
            Self::Static => &[PixelFormat::Bc4, PixelFormat::Bc4, PixelFormat::Bc5],
        }
    }

    /// Bytes of one tile across all layers.
    pub(super) fn tile_bytes(self) -> u64 {
        self.pixel_formats().iter().map(|format| format.encoded_tile_bytes()).sum()
    }

    /// Set-1 bindings: page table, parameters, atlases.
    pub(super) fn bindings(self) -> (u32, u32, &'static [u32]) {
        match self {
            Self::Day => (1, 2, &[0]),
            Self::Static => (3, 4, &[5, 6, 7]),
        }
    }

    pub(super) fn accepts(self, layer: LayerDescriptor) -> bool {
        match self {
            Self::Day => layer.channel == TextureChannel::DayColor && layer.format == PixelFormat::Bc7
                && layer.flags & (LAYER_FLAG_SRGB | LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y)
                    == (LAYER_FLAG_SRGB | LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y),
            Self::Static => layer.channel == TextureChannel::NightEmission && layer.format == PixelFormat::Bc4
                && layer.flags & (LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y) == (LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y),
        }
    }

    /// Levels the page table addresses.
    pub(super) fn streamed_mips(self, layer: LayerDescriptor) -> u16 {
        match self {
            Self::Day => layer.mip_count,
            Self::Static => layer.mip_count.min(STATIC_VT_MIPS),
        }
    }
}

pub(super) struct VirtualTexture {
    pub(super) kind: VtKind,
    /// One atlas per layer; a slot index addresses the same tile in each.
    pub(super) atlases: Vec<(ImageAllocation, vk::ImageView)>,
    pub(super) atlas_sampler: vk::Sampler,
    pub(super) page_table: ImageAllocation,
    pub(super) page_table_view: vk::ImageView,
    pub(super) page_table_sampler: vk::Sampler,
    pub(super) params_buffer: vk::Buffer,
    pub(super) params_memory: vk::DeviceMemory,
    pub(super) descriptor_set: vk::DescriptorSet,
    pub(super) params: VtParams,
    pub(super) layer: Option<LayerDescriptor>,
    pub(super) allocator: VtSlotAllocator,
    pub(super) staging: Option<VtUploadStaging>,
    /// Staging bytes per tile: all layers' payloads, then the page-table
    /// words (eviction marker, new slot), 16-byte aligned.
    pub(super) tile_stride: u64,
}

pub(super) struct VtUploadStaging {
    pub(super) buffer: vk::Buffer,
    pub(super) memory: vk::DeviceMemory,
    pub(super) mapped: *mut u8,
    pub(super) command_buffer: vk::CommandBuffer,
    pub(super) fence: vk::Fence,
    /// Tiles of the batch in flight (empty when the staging is free).
    pub(super) pending: Vec<VtPendingUpload>,
}

/// Tiles uploaded per batch (one command buffer, one fence). One tile per
/// frame capped streaming at 30 tiles/s (15 on the globe), so a new view
/// visibly sharpened chunk by chunk for seconds; 48 x 70 KB is 3.3 MB.
pub(super) const VT_UPLOAD_BATCH: usize = 48;

/// Frames between CPU feedback passes when the view moves smoothly.
pub(super) const VT_FEEDBACK_INTERVAL: u64 = 6;

#[derive(Clone, Copy, Debug)]
pub(super) struct VtPendingUpload {
    pub(super) key: TileKey,
    pub(super) slot: u32,
    pub(super) evicted: Option<TileKey>,
}

impl VirtualTexture {
    /// Create the atlases, page table and parameters of `kind` (1x1 and
    /// disabled without `config`) and bind them in set 1: in `descriptor_set`
    /// when given (the static VT shares the day VT's set), else a new one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_disabled(
        device: &Device,
        instance: &Instance,
        physical_device: vk::PhysicalDevice,
        queue: vk::Queue,
        command_pool: vk::CommandPool,
        descriptor_pool: vk::DescriptorPool,
        descriptor_set_layout: vk::DescriptorSetLayout,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        config: Option<(LayerDescriptor, u32)>,
        kind: VtKind,
        descriptor_set: Option<vk::DescriptorSet>,
    ) -> RendererResult<Self> {
        let required_transfer = vk::FormatFeatureFlags::TRANSFER_DST | vk::FormatFeatureFlags::SAMPLED_IMAGE;
        let supports = |format| unsafe { instance.get_physical_device_format_properties(physical_device, format) }
            .optimal_tiling_features.contains(required_transfer);
        if !kind.atlas_formats().iter().all(|&format| supports(format)) || !supports(VT_PAGE_TABLE_FORMAT) {
            return Err("GPU does not support the required virtual-texture atlas/page-table formats".into());
        }
        let (base_width, base_height, mip_count, requested_slots, layer) = match config {
            Some((layer, budget)) if kind.accepts(layer)
                && layer.base_width > 0 && layer.base_height > 0 && layer.mip_count > 0
                && budget > 0 => (layer.base_width, layer.base_height, kind.streamed_mips(layer), budget, Some(layer)),
            _ => (1, 1, 1, 1, None),
        };
        let max_array_layers = unsafe { instance.get_physical_device_properties(physical_device).limits.max_image_array_layers };
        let slot_budget = requested_slots.min(max_array_layers).max(1);
        let page_width = layer.map(|layer| layer.tile_grid(0).map(|grid| grid.0).unwrap_or(1)).unwrap_or(1);
        let page_height = layer.map(|layer| layer.tile_grid(0).map(|grid| grid.1).unwrap_or(1)).unwrap_or(1);
        let tile_stride = (kind.tile_bytes() + 8).div_ceil(16) * 16;
        // Handles start null (destroying a null handle is a no-op), so any
        // failure below can release whatever was created so far.
        let mut vt = Self {
            kind,
            atlases: Vec::new(),
            atlas_sampler: vk::Sampler::null(),
            page_table: ImageAllocation { image: vk::Image::null(), memory: vk::DeviceMemory::null() },
            page_table_view: vk::ImageView::null(),
            page_table_sampler: vk::Sampler::null(),
            params_buffer: vk::Buffer::null(),
            params_memory: vk::DeviceMemory::null(),
            descriptor_set: descriptor_set.unwrap_or_default(),
            params: VtParams {
                base_dimensions_mip_count_enabled: [base_width, base_height, u32::from(mip_count), u32::from(layer.is_some())],
                page_table_dimensions_slots_tile_size: [page_width, page_height, slot_budget, VT_ATLAS_SIZE],
            },
            layer,
            allocator: VtSlotAllocator::new(slot_budget)?,
            staging: None,
            tile_stride,
        };
        let built = (|| -> RendererResult<()> {
            unsafe {
                for &format in kind.atlas_formats() {
                    let atlas = ImageAllocation::create_array(device, memory_properties, format, VT_ATLAS_SIZE, VT_ATLAS_SIZE, slot_budget, vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)?;
                    let view = create_image_view(device, atlas.image, format, vk::ImageViewType::TYPE_2D_ARRAY, slot_budget);
                    let view = match view {
                        Ok(view) => view,
                        Err(error) => { atlas.destroy(device); return Err(error); }
                    };
                    vt.atlases.push((atlas, view));
                }
                vt.page_table = ImageAllocation::create_array(device, memory_properties, VT_PAGE_TABLE_FORMAT, page_width, page_height, u32::from(mip_count), vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)?;
                vt.page_table_view = create_image_view(device, vt.page_table.image, VT_PAGE_TABLE_FORMAT, vk::ImageViewType::TYPE_2D_ARRAY, u32::from(mip_count))?;
                vt.atlas_sampler = device.create_sampler(&vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR).min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::REPEAT)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(f32::from(mip_count)), None)?;
                vt.page_table_sampler = device.create_sampler(&vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST).min_filter(vk::Filter::NEAREST)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE), None)?;
                let params_size = size_of::<VtParams>() as u64;
                vt.params_buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(params_size).usage(vk::BufferUsageFlags::UNIFORM_BUFFER).sharing_mode(vk::SharingMode::EXCLUSIVE), None)?;
                let requirements = device.get_buffer_memory_requirements(vt.params_buffer);
                let memory_type = find_memory_type(memory_properties, requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)?;
                vt.params_memory = device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(memory_type), None)?;
                device.bind_buffer_memory(vt.params_buffer, vt.params_memory, 0)?;
                let mapped = device.map_memory(vt.params_memory, 0, params_size, vk::MemoryMapFlags::empty())?;
                ptr::copy_nonoverlapping((&vt.params as *const VtParams).cast::<u8>(), mapped.cast::<u8>(), size_of::<VtParams>());
                device.unmap_memory(vt.params_memory);
                if descriptor_set.is_none() {
                    let layouts = [descriptor_set_layout];
                    vt.descriptor_set = device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(descriptor_pool).set_layouts(&layouts))?.remove(0);
                }
                let (page_binding, params_binding, atlas_bindings) = kind.bindings();
                let atlas_infos: Vec<_> = vt.atlases.iter().map(|(_, view)| [vk::DescriptorImageInfo::default().sampler(vt.atlas_sampler).image_view(*view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]).collect();
                let page_info = [vk::DescriptorImageInfo::default().sampler(vt.page_table_sampler).image_view(vt.page_table_view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let buffer_info = [vk::DescriptorBufferInfo::default().buffer(vt.params_buffer).offset(0).range(params_size)];
                let mut writes = vec![
                    vk::WriteDescriptorSet::default().dst_set(vt.descriptor_set).dst_binding(page_binding).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&page_info),
                    vk::WriteDescriptorSet::default().dst_set(vt.descriptor_set).dst_binding(params_binding).descriptor_type(vk::DescriptorType::UNIFORM_BUFFER).buffer_info(&buffer_info),
                ];
                for (binding, info) in atlas_bindings.iter().zip(&atlas_infos) {
                    writes.push(vk::WriteDescriptorSet::default().dst_set(vt.descriptor_set).dst_binding(*binding).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(info));
                }
                device.update_descriptor_sets(&writes, &[]);
                let atlas_images: Vec<_> = vt.atlases.iter().map(|(atlas, _)| atlas.image).collect();
                initialize_vt_images(device, queue, command_pool, &atlas_images, slot_budget, vt.page_table.image, u32::from(mip_count))?;
                vt.staging = Some(create_vt_staging(device, memory_properties, command_pool, tile_stride * VT_UPLOAD_BATCH as u64)?);
            }
            Ok(())
        })();
        if let Err(error) = built {
            unsafe { vt.destroy(device, command_pool) };
            return Err(error);
        }
        Ok(vt)
    }

    /// Submit up to `VT_UPLOAD_BATCH` already-encoded tiles (each payload is
    /// every layer's 264x264 tile, concatenated) in one command buffer.
    /// Returns the indices of `tiles` that were admitted (a key that already
    /// owns a slot is skipped). Another batch is rejected until `poll_upload`
    /// observes the fence, bounding staging and residency.
    pub(super) unsafe fn submit_tiles(&mut self, device: &Device, queue: vk::Queue, tiles: &[(TileKey, &[u8])]) -> RendererResult<Vec<usize>> {
        let Some(layer) = self.layer else { return Err("virtual texture is disabled".into()); };
        let tile_bytes = self.kind.tile_bytes();
        if tiles.len() > VT_UPLOAD_BATCH {
            return Err("VT upload batch is larger than its staging".into());
        }
        if tiles.iter().any(|(key, payload)| !layer.contains_key(*key) || key.mip >= self.kind.streamed_mips(layer) || payload.len() as u64 != tile_bytes) {
            return Err("VT tile key or payload size is invalid".into());
        }
        let Some(mut staging) = self.staging.take() else {
            return Err("VT staging must be initialized by the renderer integration hook".into());
        };
        if !staging.pending.is_empty() {
            self.staging = Some(staging);
            return Err("VT upload staging is busy".into());
        }
        let mut admitted = Vec::new();
        let mut uploads = Vec::new();
        for (index, (key, payload)) in tiles.iter().enumerate() {
            let Some(allocation) = self.allocator.request(*key) else { continue };
            let offset = self.tile_stride * uploads.len() as u64;
            ptr::copy_nonoverlapping(payload.as_ptr(), staging.mapped.add(offset as usize), payload.len());
            ptr::copy_nonoverlapping(u32::MAX.to_ne_bytes().as_ptr(), staging.mapped.add((offset + tile_bytes) as usize), 4);
            ptr::copy_nonoverlapping(allocation.slot.to_ne_bytes().as_ptr(), staging.mapped.add((offset + tile_bytes + 4) as usize), 4);
            uploads.push((VtPendingUpload { key: *key, slot: allocation.slot, evicted: allocation.evicted }, offset));
            admitted.push(index);
        }
        if uploads.is_empty() {
            self.staging = Some(staging);
            return Ok(admitted);
        }
        let layer_bytes: Vec<u64> = self.kind.pixel_formats().iter().map(|format| format.encoded_tile_bytes()).collect();
        let result = (|| -> RendererResult<()> {
            device.reset_fences(&[staging.fence])?;
            device.reset_command_buffer(staging.command_buffer, vk::CommandBufferResetFlags::empty())?;
            device.begin_command_buffer(staging.command_buffer, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            let color = |base_layer: u32, layer_count: u32| vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).base_array_layer(base_layer).layer_count(layer_count);
            let page_layers = u32::from(self.kind.streamed_mips(layer));
            let barrier = |image: vk::Image, range: vk::ImageSubresourceRange, to_transfer: bool| {
                let (old, new, src, dst) = if to_transfer {
                    (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::SHADER_READ, vk::AccessFlags::TRANSFER_WRITE)
                } else {
                    (vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ)
                };
                vk::ImageMemoryBarrier::default().old_layout(old).new_layout(new).src_access_mask(src).dst_access_mask(dst).image(image).subresource_range(range)
            };
            let barriers = |to_transfer: bool| -> Vec<vk::ImageMemoryBarrier> {
                let mut list: Vec<_> = uploads.iter().flat_map(|(upload, _)| self.atlases.iter()
                    .map(move |(atlas, _)| barrier(atlas.image, color(upload.slot, 1), to_transfer))).collect();
                list.push(barrier(self.page_table.image, color(0, page_layers), to_transfer));
                list
            };
            device.cmd_pipeline_barrier(staging.command_buffer, vk::PipelineStageFlags::FRAGMENT_SHADER, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &barriers(true));
            let page_copy = |offset: u64, mip: u16, x: u32, y: u32| vk::BufferImageCopy::default()
                .buffer_offset(offset)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).base_array_layer(u32::from(mip)).layer_count(1))
                .image_offset(vk::Offset3D { x: x as i32, y: y as i32, z: 0 })
                .image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 });
            for (upload, offset) in &uploads {
                // Invalidate the evicted tile's page before this tile claims
                // its slot; a later tile in the batch never takes a pending slot.
                if let Some(evicted) = upload.evicted {
                    let (old_x, old_y) = key_page(layer, evicted);
                    device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.page_table.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[page_copy(offset + tile_bytes, evicted.mip, old_x, old_y)]);
                }
                let mut layer_offset = *offset;
                for ((atlas, _), bytes) in self.atlases.iter().zip(&layer_bytes) {
                    let copy = vk::BufferImageCopy::default().buffer_offset(layer_offset)
                        .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).base_array_layer(upload.slot).layer_count(1))
                        .image_extent(vk::Extent3D { width: VT_ATLAS_SIZE, height: VT_ATLAS_SIZE, depth: 1 });
                    device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, atlas.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[copy]);
                    layer_offset += bytes;
                }
                let (page_x, page_y) = key_page(layer, upload.key);
                device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.page_table.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[page_copy(offset + tile_bytes + 4, upload.key.mip, page_x, page_y)]);
            }
            device.cmd_pipeline_barrier(staging.command_buffer, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &barriers(false));
            device.end_command_buffer(staging.command_buffer)?;
            let command_buffers = [staging.command_buffer];
            device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&command_buffers)], staging.fence)?;
            Ok(())
        })();
        if let Err(error) = result {
            for (upload, _) in &uploads {
                self.allocator.cancel_pending(upload.slot, upload.key, upload.evicted);
            }
            self.staging = Some(staging);
            return Err(error);
        }
        staging.pending = uploads.into_iter().map(|(upload, _)| upload).collect();
        self.staging = Some(staging);
        Ok(admitted)
    }

    /// Poll the batch fence. Returns the committed uploads when ready.
    pub(super) unsafe fn poll_upload(&mut self, device: &Device) -> RendererResult<Option<Vec<VtPendingUpload>>> {
        let Some(staging) = self.staging.as_mut() else { return Ok(None); };
        if staging.pending.is_empty() {
            return Ok(None);
        }
        match device.get_fence_status(staging.fence) {
            Ok(true) => {
                let pending = std::mem::take(&mut staging.pending);
                for upload in &pending {
                    if !self.allocator.mark_resident(upload.slot, upload.key) {
                        return Err("VT upload fence completed for an unexpected allocator state".into());
                    }
                }
                Ok(Some(pending))
            }
            Ok(false) | Err(vk::Result::NOT_READY) => Ok(None),
            Err(error) => {
                for upload in std::mem::take(&mut staging.pending) {
                    self.allocator.cancel_pending(upload.slot, upload.key, upload.evicted);
                }
                Err(error.into())
            }
        }
    }

    pub(super) unsafe fn destroy(&mut self, device: &Device, command_pool: vk::CommandPool) {
        if let Some(staging) = self.staging.take() { device.unmap_memory(staging.memory); device.destroy_fence(staging.fence, None); device.free_command_buffers(command_pool, &[staging.command_buffer]); device.destroy_buffer(staging.buffer, None); device.free_memory(staging.memory, None); }
        device.destroy_sampler(self.atlas_sampler, None);
        for (atlas, view) in self.atlases.drain(..) {
            device.destroy_image_view(view, None);
            atlas.destroy(device);
        }
        device.destroy_sampler(self.page_table_sampler, None); device.destroy_image_view(self.page_table_view, None); device.destroy_image(self.page_table.image, None); device.free_memory(self.page_table.memory, None);
        device.destroy_buffer(self.params_buffer, None); device.free_memory(self.params_memory, None);
    }
}

/// Commit a finished upload batch, then submit the next one (up to
/// `VT_UPLOAD_BATCH` tiles the I/O worker has read).
pub(super) fn pump_vt_uploads(
    streamer: &mut VirtualTextureStreamer,
    texture: &mut VirtualTexture,
    pending: &mut Vec<UploadJob>,
    device: &Device,
    queue: vk::Queue,
    frame: u64,
) -> RendererResult<()> {
    if let Some(completed) = unsafe { texture.poll_upload(device)? } {
        let jobs = std::mem::take(pending);
        if jobs.len() != completed.len() || jobs.iter().zip(&completed).any(|(job, upload)| job.key != upload.key) {
            return Err("VT upload batch completed for the wrong tiles".into());
        }
        let now = Instant::now();
        // Commit the whole batch even if one record fails: it is on the GPU.
        let mut first_error = None;
        for (job, upload) in jobs.iter().zip(&completed) {
            if let Some(evicted) = upload.evicted {
                streamer.residency_mut().remove(evicted);
            }
            if let Err(error) = streamer.mark_uploaded(job, frame, now) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            return Err(error.into());
        }
    }
    let mut closed = None;
    if pending.is_empty() {
        // A tile can be requested again while its first upload is still
        // on the GPU; drop such duplicates instead of failing the frame.
        // A closed worker still lets the tiles already read upload.
        let mut batch: Vec<UploadJob> = Vec::new();
        while batch.len() < VT_UPLOAD_BATCH {
            let job = match streamer.poll_one() {
                Ok(Some(job)) => job,
                Ok(None) => break,
                Err(error) => {
                    closed = Some(error);
                    break;
                }
            };
            if !texture.allocator.holds(job.key) && !batch.iter().any(|queued| queued.key == job.key) {
                batch.push(job);
            }
        }
        if !batch.is_empty() {
            let tiles: Vec<(TileKey, &[u8])> = batch.iter().map(|job| (job.key, job.payload.as_slice())).collect();
            let admitted = unsafe { texture.submit_tiles(device, queue, &tiles)? };
            drop(tiles);
            let mut admitted = admitted.into_iter().peekable();
            *pending = batch.into_iter().enumerate()
                .filter_map(|(index, job)| admitted.next_if_eq(&index).is_some().then_some(job))
                .collect();
        }
    }
    match closed {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}

pub(super) fn key_page(layer: LayerDescriptor, key: TileKey) -> (u32, u32) {
    let (tiles_x, tiles_y) = layer.tile_grid(key.mip).unwrap_or((1, 1));
    (key.x.min(tiles_x.saturating_sub(1)), key.y.min(tiles_y.saturating_sub(1)))
}

pub(super) unsafe fn create_vt_staging(
    device: &Device,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    command_pool: vk::CommandPool,
    capacity: vk::DeviceSize,
) -> RendererResult<VtUploadStaging> {
    let buffer = device.create_buffer(&vk::BufferCreateInfo::default().size(capacity).usage(vk::BufferUsageFlags::TRANSFER_SRC).sharing_mode(vk::SharingMode::EXCLUSIVE), None)?;
    let requirements = device.get_buffer_memory_requirements(buffer);
    let memory_type = match find_memory_type(
            memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) {
        Ok(index) => index,
        Err(error) => { device.destroy_buffer(buffer, None); return Err(error); }
    };
    let memory = match device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(memory_type), None) {
        Ok(memory) => memory,
        Err(error) => { device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    if let Err(error) = device.bind_buffer_memory(buffer, memory, 0) {
        device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into());
    }
    let mapped = match device.map_memory(memory, 0, capacity, vk::MemoryMapFlags::empty()) {
        Ok(mapped) => mapped.cast::<u8>(),
        Err(error) => { device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    let command_buffer = match device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1)) {
        Ok(mut buffers) => buffers.remove(0),
        Err(error) => { device.unmap_memory(memory); device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    let fence = match device.create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None) {
        Ok(fence) => fence,
        Err(error) => { device.unmap_memory(memory); device.free_command_buffers(command_pool, &[command_buffer]); device.free_memory(memory, None); device.destroy_buffer(buffer, None); return Err(error.into()); }
    };
    Ok(VtUploadStaging { buffer, memory, mapped, command_buffer, fence, pending: Vec::new() })
}

pub(super) unsafe fn initialize_vt_images(
    device: &Device,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    atlases: &[vk::Image],
    atlas_layers: u32,
    page_table: vk::Image,
    page_layers: u32,
) -> RendererResult<()> {
    let command = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
        .command_pool(command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))?[0];
    let fence = device.create_fence(&vk::FenceCreateInfo::default(), None)?;
    let result = (|| -> RendererResult<()> {
        device.begin_command_buffer(command, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
        let atlas_range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(atlas_layers);
        let page_range = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(page_layers);
        let transition = |image: vk::Image, range: vk::ImageSubresourceRange, old, new, src, dst| vk::ImageMemoryBarrier::default()
            .old_layout(old).new_layout(new).src_access_mask(src).dst_access_mask(dst).image(image).subresource_range(range);
        let mut to_transfer: Vec<_> = atlases.iter().map(|&atlas| transition(atlas, atlas_range, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE)).collect();
        to_transfer.push(transition(page_table, page_range, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE));
        device.cmd_pipeline_barrier(command, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &to_transfer);
        let page_clear = vk::ClearColorValue { uint32: [u32::MAX, 0, 0, 0] };
        device.cmd_clear_color_image(command, page_table, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &page_clear, &[page_range]);
        let mut to_sampled: Vec<_> = atlases.iter().map(|&atlas| transition(atlas, atlas_range, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ)).collect();
        to_sampled.push(transition(page_table, page_range, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ));
        device.cmd_pipeline_barrier(command, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &to_sampled);
        device.end_command_buffer(command)?;
        let commands = [command];
        device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&commands)], fence)?;
        device.wait_for_fences(&[fence], true, u64::MAX)?;
        Ok(())
    })();
    device.destroy_fence(fence, None);
    device.free_command_buffers(command_pool, &[command]);
    result
}

impl Renderer {
    pub(super) fn process_virtual_texture(&mut self, uniforms: FrameUniforms) -> RendererResult<()> {
        let Self { device, vt_streamer, vt_pending_jobs, static_streamer, static_pending_jobs, vt_frame, vt_errors, .. } = self;
        let Some(device) = device.as_mut() else {
            return Ok(());
        };
        let frame = *vt_frame;
        let mut day_layer = None;
        let mut static_layer = None;
        // A streaming error costs that VT's uploads this frame, never the
        // frame itself; only a lost device propagates.
        let [day_error, static_error] = vt_errors;
        for (streamer, texture, pending, last_error) in [
            (vt_streamer, device.virtual_texture.as_mut(), vt_pending_jobs, day_error),
            (static_streamer, device.static_texture.as_mut(), static_pending_jobs, static_error),
        ] {
            let (Some(stream), Some(texture)) = (streamer.as_mut(), texture) else { continue };
            if texture.layer.is_none() {
                continue;
            }
            let streamed = stream.dispatch_feedback(frame).map_err(Into::into)
                .and_then(|_| pump_vt_uploads(stream, texture, pending, &device.device, device.queue, frame));
            match streamed {
                Ok(()) => *last_error = None,
                Err(error) if is_device_lost(error.as_ref()) => return Err(error),
                Err(error) if matches!(error.downcast_ref::<StreamError>(), Some(StreamError::Closed)) => {
                    // The I/O worker is gone: stop streaming. Resident tiles
                    // stay valid; every other page samples the resident
                    // fallback textures.
                    eprintln!("earth-native: {:?} virtual texture disabled: {error}; rendering with the fallback textures", texture.kind);
                    *streamer = None;
                    pending.clear();
                    continue;
                }
                Err(error) => {
                    let message = error.to_string();
                    if last_error.as_deref() != Some(message.as_str()) {
                        eprintln!("earth-native: {:?} virtual-texture streaming error: {message}", texture.kind);
                        *last_error = Some(message);
                    }
                }
            }
            match texture.kind {
                VtKind::Day => day_layer = texture.layer,
                VtKind::Static => static_layer = texture.layer,
            }
        }
        if day_layer.is_none() && static_layer.is_none() {
            return Ok(());
        }

        // The visible tile set changes slowly (from the ISS the camera moves
        // ~0.06 % of its altitude per frame), so the CPU feedback, ~100k ray
        // casts and the largest share of the renderer's CPU, runs every
        // `VT_FEEDBACK_INTERVAL` frames, and at once when the view jumps.
        let view = [uniforms.camera_position[0], uniforms.camera_position[1], uniforms.camera_position[2],
            uniforms.forward[0], uniforms.forward[1], uniforms.forward[2], uniforms.tan_half_fov_x];
        let jumped = self.vt_feedback_view.map_or(true, |last| {
            let distance = |v: &[f32]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            let moved = distance(&[view[0] - last[0], view[1] - last[1], view[2] - last[2]]);
            let altitude = (distance(&view[..3]) - crate::camera::SCENE_EARTH_RADIUS).max(1.0e-3);
            let turned = view[3] * last[3] + view[4] * last[4] + view[5] * last[5];
            moved > 0.01 * altitude || turned < 0.99996 || (view[6] / last[6] - 1.0).abs() > 0.01
        });
        if !jumped && self.vt_frame.wrapping_sub(self.vt_feedback_frame) < VT_FEEDBACK_INTERVAL {
            self.vt_frame = self.vt_frame.wrapping_add(1);
            return Ok(());
        }
        self.vt_feedback_frame = self.vt_frame;
        self.vt_feedback_view = Some(view);
        let outputs = self
            .outputs
            .iter()
            .filter(|(id, _)| !self.suspended_outputs.contains(id))
            .map(|(_, target)| OutputDescriptor {
                viewport: target.viewport,
                physical_extent: [target.extent.width, target.extent.height],
            })
            .collect::<Vec<_>>();
        // One pass over the rays serves both textures. The static layer gets
        // a distinct feedback id (its file's night layer shares id 1 with
        // the day layer) and is mapped back below.
        const STATIC_FEEDBACK_ID: u16 = 0x8001;
        let mut layers = Vec::with_capacity(2);
        layers.extend(day_layer);
        layers.extend(static_layer.map(|layer| LayerDescriptor { id: STATIC_FEEDBACK_ID, ..layer }));
        let requests = self
            .vt_feedback
            .collect_requests(uniforms, &outputs, &layers, self.vt_frame);
        let (static_requests, day_requests): (Vec<_>, Vec<_>) =
            requests.into_iter().partition(|request| request.key.layer == STATIC_FEEDBACK_ID);
        let Some(device) = self.device.as_mut() else { return Ok(()) };
        if let (Some(streamer), Some(texture)) = (self.vt_streamer.as_mut(), device.virtual_texture.as_mut()) {
            if std::env::var_os("EARTH_NATIVE_VT_DEBUG").is_some() && (self.vt_frame % 60 == 0 || self.vt_frame < 5) {
                let mut mips = std::collections::BTreeMap::<u16, usize>::new();
                for request in &day_requests { *mips.entry(request.key.mip).or_default() += 1; }
                eprintln!("vt-debug frame={} requests={} by_mip={:?} resident_bytes={} pending_jobs={}",
                    self.vt_frame, day_requests.len(), mips, streamer.residency().resident_bytes(), self.vt_pending_jobs.len());
            }
            if day_layer.is_some() {
                self.vt_wanted_tiles.0 = day_requests.len();
                let visible: std::collections::HashSet<TileKey> = day_requests.iter().map(|request| request.key).collect();
                texture.allocator.touch_visible(&visible);
                streamer.submit_feedback(self.vt_frame, day_requests, false);
            }
        }
        if let (Some(streamer), Some(texture), Some(layer)) = (self.static_streamer.as_mut(), device.static_texture.as_mut(), static_layer) {
            // Only the streamed levels, each with the next coarser one for the
            // shader's blend between the two nearest levels.
            let mut wanted = std::collections::BTreeMap::<TileKey, TileRequest>::new();
            for request in static_requests.into_iter().filter(|request| request.key.mip < STATIC_VT_MIPS) {
                let key = TileKey::new(layer.id, request.key.mip, request.key.x, request.key.y);
                let parent = (key.mip + 1 < STATIC_VT_MIPS).then(|| TileKey::new(layer.id, key.mip + 1, key.x / 2, key.y / 2));
                for key in std::iter::once(key).chain(parent) {
                    let entry = wanted.entry(key).or_insert(TileRequest::visible(key, 0, request.requested_frame));
                    entry.priority = entry.priority.saturating_add(request.priority);
                }
            }
            let mut static_requests: Vec<_> = wanted.into_values().collect();
            static_requests.sort_by(|left, right| right.priority.cmp(&left.priority).then_with(|| left.key.cmp(&right.key)));
            self.vt_wanted_tiles.1 = static_requests.len();
            let visible: std::collections::HashSet<TileKey> = static_requests.iter().map(|request| request.key).collect();
            texture.allocator.touch_visible(&visible);
            streamer.submit_feedback(self.vt_frame, static_requests, false);
        }
        self.vt_frame = self.vt_frame.wrapping_add(1);
        Ok(())
    }
}
