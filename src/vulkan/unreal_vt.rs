//! GPU 2D BC4 physical tile atlas + page table for `unreal-clouds.bc4` (Set 1,
//! bindings 8 and 9). Allocated lazily only when `CloudLook::Unreal` is active;
//! holds 4x4 / 1x1 dummies (< 8 KiB) while in `CloudLook::Live`.

use std::collections::HashSet;
use std::ptr;

use ash::{vk, Device};

use crate::earthvt::TileKey;
use crate::unreal_cloud_vt::{
    mip_tile_grid, UNREAL_ATLAS_COLS, UNREAL_ATLAS_HEIGHT, UNREAL_ATLAS_SLOTS,
    UNREAL_ATLAS_WIDTH, UNREAL_STREAMED_MIPS, UNREAL_TILE_BYTES, UNREAL_TILE_PADDED,
    UNREAL_UPLOAD_BATCH,
};

use super::{
    create_image_view, create_vt_staging, initialize_vt_images, ImageAllocation, RendererResult,
    VtPendingUpload, VtSlotAllocator, VtUploadStaging, PREVIEW_BC4_FORMAT, VT_PAGE_TABLE_FORMAT,
};

const DUMMY_BC4_SIZE: u32 = 4;

pub(super) struct UnrealCloudVt {
    atlas: ImageAllocation,
    atlas_view: vk::ImageView,
    atlas_sampler: vk::Sampler,
    page_table: ImageAllocation,
    page_table_view: vk::ImageView,
    page_table_sampler: vk::Sampler,
    allocator: VtSlotAllocator,
    staging: Option<VtUploadStaging>,
    tile_stride: u64,
    active: bool,
}

impl UnrealCloudVt {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn holds(&self, key: TileKey) -> bool {
        self.active && self.allocator.holds(key)
    }

    pub fn touch_visible(&mut self, visible: &HashSet<TileKey>) {
        if self.active {
            self.allocator.touch_visible(visible);
        }
    }

    pub fn create_dummy(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        queue: vk::Queue,
        command_pool: vk::CommandPool,
        descriptor_set: vk::DescriptorSet,
    ) -> RendererResult<Self> {
        let tile_stride = ((UNREAL_TILE_BYTES as u64) + 8).div_ceil(16) * 16;
        unsafe {
            let atlas_sampler = device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .max_lod(0.0),
                None,
            )?;
            let page_table_sampler = match device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::NEAREST)
                    .min_filter(vk::Filter::NEAREST)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            ) {
                Ok(s) => s,
                Err(err) => {
                    device.destroy_sampler(atlas_sampler, None);
                    return Err(err.into());
                }
            };
            let (atlas, atlas_view, page_table, page_table_view) = match allocate_images(
                device,
                memory_properties,
                queue,
                command_pool,
                vk::Extent2D { width: DUMMY_BC4_SIZE, height: DUMMY_BC4_SIZE },
                vk::Extent2D { width: 1, height: 1 },
            ) {
                Ok(v) => v,
                Err(err) => {
                    device.destroy_sampler(page_table_sampler, None);
                    device.destroy_sampler(atlas_sampler, None);
                    return Err(err);
                }
            };
            let vt = Self {
                atlas,
                atlas_view,
                atlas_sampler,
                page_table,
                page_table_view,
                page_table_sampler,
                allocator: VtSlotAllocator::new(1)?,
                staging: None,
                tile_stride,
                active: false,
            };
            vt.write_descriptors(device, descriptor_set);
            Ok(vt)
        }
    }

    /// Allocates the 20.6 MiB packed 2D BC4 atlas + 64 KiB page table.
    /// Caller must ensure no output command buffer is reading set 1.
    pub fn enable(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        queue: vk::Queue,
        command_pool: vk::CommandPool,
        descriptor_set: vk::DescriptorSet,
    ) -> RendererResult<()> {
        if self.active {
            return Ok(());
        }
        unsafe {
            let (atlas, atlas_view, page_table, page_table_view) = allocate_images(
                device,
                memory_properties,
                queue,
                command_pool,
                vk::Extent2D { width: UNREAL_ATLAS_WIDTH, height: UNREAL_ATLAS_HEIGHT },
                vk::Extent2D { width: 128, height: 64 },
            )?;
            let staging = match create_vt_staging(
                device,
                memory_properties,
                command_pool,
                self.tile_stride * UNREAL_UPLOAD_BATCH as u64,
            ) {
                Ok(s) => s,
                Err(err) => {
                    destroy_images(device, atlas, atlas_view, page_table, page_table_view);
                    return Err(err);
                }
            };
            let allocator = VtSlotAllocator::new(UNREAL_ATLAS_SLOTS)?;
            self.replace_images(device, command_pool, atlas, atlas_view, page_table, page_table_view);
            self.staging = Some(staging);
            self.allocator = allocator;
            self.active = true;
            self.write_descriptors(device, descriptor_set);
        }
        Ok(())
    }

    /// Releases the 20.6 MiB atlas and staging back to 4x4 dummies.
    pub fn disable(
        &mut self,
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        queue: vk::Queue,
        command_pool: vk::CommandPool,
        descriptor_set: vk::DescriptorSet,
    ) -> RendererResult<()> {
        if !self.active {
            return Ok(());
        }
        unsafe {
            if let Some(staging) = self.staging.as_ref() {
                let _ = device.wait_for_fences(&[staging.fence], true, u64::MAX);
            }
            let (atlas, atlas_view, page_table, page_table_view) = allocate_images(
                device,
                memory_properties,
                queue,
                command_pool,
                vk::Extent2D { width: DUMMY_BC4_SIZE, height: DUMMY_BC4_SIZE },
                vk::Extent2D { width: 1, height: 1 },
            )?;
            self.replace_images(device, command_pool, atlas, atlas_view, page_table, page_table_view);
            self.allocator = VtSlotAllocator::new(1)?;
            self.active = false;
            self.write_descriptors(device, descriptor_set);
        }
        Ok(())
    }

    /// A batch is on its way; a later frame shows it.
    pub fn uploading(&self) -> bool {
        self.staging.as_ref().is_some_and(|staging| !staging.pending.is_empty())
    }

    pub unsafe fn poll_upload(&mut self, device: &Device) -> RendererResult<bool> {
        let Some(staging) = self.staging.as_mut() else { return Ok(true); };
        if staging.pending.is_empty() {
            return Ok(true);
        }
        match device.get_fence_status(staging.fence) {
            Ok(true) => {
                for upload in std::mem::take(&mut staging.pending) {
                    self.allocator.mark_resident(upload.slot, upload.key);
                }
                Ok(true)
            }
            Ok(false) | Err(vk::Result::NOT_READY) => Ok(false),
            Err(err) => {
                for upload in std::mem::take(&mut staging.pending) {
                    self.allocator.cancel_pending(upload.slot, upload.key, upload.evicted);
                }
                Err(err.into())
            }
        }
    }

    pub unsafe fn submit_tiles(
        &mut self,
        device: &Device,
        queue: vk::Queue,
        tiles: &[(TileKey, Vec<u8>)],
    ) -> RendererResult<()> {
        if !self.active || tiles.is_empty() {
            return Ok(());
        }
        let Some(mut staging) = self.staging.take() else { return Ok(()); };
        if !staging.pending.is_empty() {
            self.staging = Some(staging);
            return Ok(());
        }
        let tile_bytes = UNREAL_TILE_BYTES as u64;
        let mut uploads = Vec::new();
        for (key, payload) in tiles.iter().take(UNREAL_UPLOAD_BATCH) {
            if key.mip >= UNREAL_STREAMED_MIPS || payload.len() != UNREAL_TILE_BYTES {
                continue;
            }
            let Some(alloc) = self.allocator.request(*key) else { continue };
            let off = self.tile_stride * uploads.len() as u64;
            ptr::copy_nonoverlapping(payload.as_ptr(), staging.mapped.add(off as usize), UNREAL_TILE_BYTES);
            ptr::copy_nonoverlapping(u32::MAX.to_ne_bytes().as_ptr(), staging.mapped.add((off + tile_bytes) as usize), 4);
            ptr::copy_nonoverlapping(alloc.slot.to_ne_bytes().as_ptr(), staging.mapped.add((off + tile_bytes + 4) as usize), 4);
            uploads.push((VtPendingUpload { key: *key, slot: alloc.slot, evicted: alloc.evicted }, off));
        }
        if uploads.is_empty() {
            self.staging = Some(staging);
            return Ok(());
        }
        let res = (|| -> RendererResult<()> {
            device.reset_fences(&[staging.fence])?;
            device.reset_command_buffer(staging.command_buffer, vk::CommandBufferResetFlags::empty())?;
            device.begin_command_buffer(
                staging.command_buffer,
                &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let range = |layers| vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(layers);
            let make_barriers = |to_dst: bool| {
                let (old, new, src, dst) = if to_dst {
                    (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                     vk::AccessFlags::SHADER_READ, vk::AccessFlags::TRANSFER_WRITE)
                } else {
                    (vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                     vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::SHADER_READ)
                };
                [
                    vk::ImageMemoryBarrier::default().old_layout(old).new_layout(new)
                        .src_access_mask(src).dst_access_mask(dst)
                        .image(self.atlas.image).subresource_range(range(1)),
                    vk::ImageMemoryBarrier::default().old_layout(old).new_layout(new)
                        .src_access_mask(src).dst_access_mask(dst)
                        .image(self.page_table.image).subresource_range(range(u32::from(UNREAL_STREAMED_MIPS))),
                ]
            };
            device.cmd_pipeline_barrier(
                staging.command_buffer, vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[], &[], &make_barriers(true),
            );
            let page_copy = |off: u64, key: TileKey| {
                let (gx, gy) = mip_tile_grid(key.mip);
                vk::BufferImageCopy::default()
                    .buffer_offset(off)
                    .image_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_array_layer(u32::from(key.mip)).layer_count(1))
                    .image_offset(vk::Offset3D { x: key.x.min(gx - 1) as i32, y: key.y.min(gy - 1) as i32, z: 0 })
                    .image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 })
            };
            for (u, off) in &uploads {
                if let Some(evicted) = u.evicted {
                    device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.page_table.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[page_copy(off + tile_bytes, evicted)]);
                }
                let col = u.slot % UNREAL_ATLAS_COLS;
                let row = u.slot / UNREAL_ATLAS_COLS;
                let tile_copy = vk::BufferImageCopy::default()
                    .buffer_offset(*off)
                    .image_subresource(vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
                    .image_offset(vk::Offset3D {
                        x: (col * UNREAL_TILE_PADDED) as i32,
                        y: (row * UNREAL_TILE_PADDED) as i32,
                        z: 0,
                    })
                    .image_extent(vk::Extent3D { width: UNREAL_TILE_PADDED, height: UNREAL_TILE_PADDED, depth: 1 });
                device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.atlas.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[tile_copy]);
                device.cmd_copy_buffer_to_image(staging.command_buffer, staging.buffer, self.page_table.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[page_copy(off + tile_bytes + 4, u.key)]);
            }
            device.cmd_pipeline_barrier(
                staging.command_buffer, vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &make_barriers(false),
            );
            device.end_command_buffer(staging.command_buffer)?;
            device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&[staging.command_buffer])], staging.fence)?;
            Ok(())
        })();
        if let Err(err) = res {
            for (u, _) in &uploads {
                self.allocator.cancel_pending(u.slot, u.key, u.evicted);
            }
            self.staging = Some(staging);
            return Err(err);
        }
        staging.pending = uploads.into_iter().map(|(u, _)| u).collect();
        self.staging = Some(staging);
        Ok(())
    }

    unsafe fn replace_images(
        &mut self,
        device: &Device,
        command_pool: vk::CommandPool,
        atlas: ImageAllocation,
        atlas_view: vk::ImageView,
        page_table: ImageAllocation,
        page_table_view: vk::ImageView,
    ) {
        if let Some(s) = self.staging.take() {
            device.unmap_memory(s.memory);
            device.destroy_fence(s.fence, None);
            device.free_command_buffers(command_pool, &[s.command_buffer]);
            device.destroy_buffer(s.buffer, None);
            device.free_memory(s.memory, None);
        }
        let old_atlas = std::mem::replace(&mut self.atlas, atlas);
        let old_atlas_view = std::mem::replace(&mut self.atlas_view, atlas_view);
        let old_pt = std::mem::replace(&mut self.page_table, page_table);
        let old_pt_view = std::mem::replace(&mut self.page_table_view, page_table_view);
        destroy_images(device, old_atlas, old_atlas_view, old_pt, old_pt_view);
    }

    unsafe fn write_descriptors(&self, device: &Device, descriptor_set: vk::DescriptorSet) {
        let atlas_info = [vk::DescriptorImageInfo::default()
            .sampler(self.atlas_sampler)
            .image_view(self.atlas_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let pt_info = [vk::DescriptorImageInfo::default()
            .sampler(self.page_table_sampler)
            .image_view(self.page_table_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        device.update_descriptor_sets(&[
            vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&atlas_info),
            vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(9)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&pt_info),
        ], &[]);
    }

    pub unsafe fn destroy(&mut self, device: &Device, command_pool: vk::CommandPool) {
        if let Some(s) = self.staging.take() {
            let _ = device.wait_for_fences(&[s.fence], true, u64::MAX);
            device.unmap_memory(s.memory);
            device.destroy_fence(s.fence, None);
            device.free_command_buffers(command_pool, &[s.command_buffer]);
            device.destroy_buffer(s.buffer, None);
            device.free_memory(s.memory, None);
        }
        device.destroy_sampler(self.atlas_sampler, None);
        device.destroy_sampler(self.page_table_sampler, None);
        device.destroy_image_view(self.atlas_view, None);
        device.destroy_image(self.atlas.image, None);
        device.free_memory(self.atlas.memory, None);
        device.destroy_image_view(self.page_table_view, None);
        device.destroy_image(self.page_table.image, None);
        device.free_memory(self.page_table.memory, None);
    }
}

unsafe fn allocate_images(
    device: &Device,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    queue: vk::Queue,
    command_pool: vk::CommandPool,
    atlas_extent: vk::Extent2D,
    pt_extent: vk::Extent2D,
) -> RendererResult<(ImageAllocation, vk::ImageView, ImageAllocation, vk::ImageView)> {
    let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED;
    let atlas = ImageAllocation::create_array(
        device, memory_properties, PREVIEW_BC4_FORMAT, atlas_extent.width, atlas_extent.height, 1, usage,
    )?;
    let atlas_view = match create_image_view(device, atlas.image, PREVIEW_BC4_FORMAT, vk::ImageViewType::TYPE_2D, 1) {
        Ok(v) => v,
        Err(err) => { atlas.destroy(device); return Err(err); }
    };
    let page_table = match ImageAllocation::create_array(
        device, memory_properties, VT_PAGE_TABLE_FORMAT, pt_extent.width, pt_extent.height, u32::from(UNREAL_STREAMED_MIPS), usage,
    ) {
        Ok(pt) => pt,
        Err(err) => { device.destroy_image_view(atlas_view, None); atlas.destroy(device); return Err(err); }
    };
    let page_table_view = match create_image_view(
        device, page_table.image, VT_PAGE_TABLE_FORMAT, vk::ImageViewType::TYPE_2D_ARRAY, u32::from(UNREAL_STREAMED_MIPS),
    ) {
        Ok(v) => v,
        Err(err) => {
            page_table.destroy(device);
            device.destroy_image_view(atlas_view, None);
            atlas.destroy(device);
            return Err(err);
        }
    };
    if let Err(err) = initialize_vt_images(
        device, queue, command_pool, &[atlas.image], 1, page_table.image, u32::from(UNREAL_STREAMED_MIPS),
    ) {
        destroy_images(device, atlas, atlas_view, page_table, page_table_view);
        return Err(err);
    }
    Ok((atlas, atlas_view, page_table, page_table_view))
}

unsafe fn destroy_images(
    device: &Device,
    atlas: ImageAllocation,
    atlas_view: vk::ImageView,
    page_table: ImageAllocation,
    page_table_view: vk::ImageView,
) {
    device.destroy_image_view(atlas_view, None);
    atlas.destroy(device);
    device.destroy_image_view(page_table_view, None);
    page_table.destroy(device);
}
