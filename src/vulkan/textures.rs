//! Pinned (fully resident) textures: generic BGRA images, planet and star
//! textures, and the sky lookup tables.

use std::time::Instant;

use ash::{vk, Device};

use crate::{
    day_color::{
        BlockFormat, MoonPreview, PlanetPreview, PlanetPreviews, PreviewTexture, RingPreview,
    },
    star_panorama::{StarPanorama, StarPanoramaFormat, StarPanoramaMip},
};

use super::{
    Renderer, RendererResult, LINEAR_PREVIEW_FORMAT, PREVIEW_BC3_LINEAR_FORMAT,
    PREVIEW_BC3_SRGB_FORMAT, PREVIEW_BC4_FORMAT, PREVIEW_BC5_FORMAT, SKY_LUT_FORMAT,
    STAR_PANORAMA_BC1_FORMAT, STAR_PANORAMA_FORMAT,
};
use super::memory::{upload_staging_mip_image, ImageAllocation, StagingBuffer};

pub(super) fn is_block_compressed(format: vk::Format) -> bool {
    matches!(
        format,
        STAR_PANORAMA_BC1_FORMAT | PREVIEW_BC3_SRGB_FORMAT | PREVIEW_BC3_LINEAR_FORMAT | PREVIEW_BC4_FORMAT
    )
}

/// A native-resolution equirectangular panorama kept resident for the entire
/// renderer lifetime. The source uses explicit BGRA8 sRGB sidecar metadata.
pub(super) struct PinnedStarTexture {
    pub(super) texture: PinnedBgraTexture,
    /// Hipparcos catalogue (binding 16), drawn as `star_count` quads.
    pub(super) catalog: PinnedBgraTexture,
    pub(super) star_count: u32,
    pub(super) moon: PinnedBgraTexture,
    /// False while a non-Earth body is selected: binding 10 carries a 1x1
    /// fallback because the Moon disc only renders for Earth.
    pub(super) moon_resident: bool,
    pub(super) planets: PinnedPlanetTextures,
    pub(super) descriptor_set: vk::DescriptorSet,
}

/// The authored albedo texture for the currently selected planet plus
/// Saturn's ring alpha, resident in VRAM only while that body is selected.
/// Every other body's binding carries a 1x1 fallback so the shared descriptor
/// set always holds a valid sampler; switching bodies swaps the resident
/// texture for the new one and frees the old. Each real equirectangular map
/// is tens to hundreds of MB, so pinning all five at once needlessly exhausts
/// VRAM on a wallpaper.
pub(super) struct PinnedPlanetTextures {
    /// The body whose albedo is currently resident.
    pub(super) resident: crate::body::Body,
    /// Resident albedo for `resident` (1x1 fallback when the body has no
    /// preview or is Earth).
    pub(super) albedo: PinnedBgraTexture,
    /// Resident Saturn ring alpha (1x1 fallback unless Saturn is selected).
    pub(super) ring: PinnedBgraTexture,
    /// 1x1 fallback bound to every non-resident planet binding.
    pub(super) fallback: PinnedBgraTexture,
    pub(super) resources: StarTextureResources,
}

pub(super) struct PinnedBgraTexture {
    pub(super) image: vk::Image,
    pub(super) memory: vk::DeviceMemory,
    pub(super) view: vk::ImageView,
    pub(super) sampler: vk::Sampler,
}

#[derive(Clone, Copy)]
pub(super) struct StarTextureResources {
    pub(super) memory_properties: vk::PhysicalDeviceMemoryProperties,
    pub(super) max_image_dimension: u32,
    pub(super) srgb_format_features: vk::FormatFeatureFlags,
    pub(super) bc1_format_features: vk::FormatFeatureFlags,
    pub(super) bc3_format_features: vk::FormatFeatureFlags,
    pub(super) bc4_format_features: vk::FormatFeatureFlags,
    pub(super) linear_format_features: vk::FormatFeatureFlags,
    /// 0 when sampler anisotropy is unavailable.
    pub(super) max_anisotropy: f32,
    pub(super) queue: vk::Queue,
    pub(super) command_pool: vk::CommandPool,
    pub(super) descriptor_pool: vk::DescriptorPool,
    pub(super) descriptor_set_layout: vk::DescriptorSetLayout,
}

/// Bakes the atmosphere tables (sky.rs) and uploads them as half floats.
pub(super) fn upload_sky_luts(device: &Device, resources: &StarTextureResources) -> RendererResult<Vec<PinnedBgraTexture>> {
    let started = Instant::now();
    let tables = crate::sky::bake();
    let specs = [
        (&tables.transmittance, crate::sky::TRANSMITTANCE_WIDTH, crate::sky::TRANSMITTANCE_HEIGHT, "sky transmittance LUT"),
        (&tables.multiscatter, crate::sky::MULTISCATTER_SIZE, crate::sky::MULTISCATTER_SIZE, "sky multiple-scattering LUT"),
        (&tables.irradiance, crate::sky::IRRADIANCE_WIDTH, crate::sky::IRRADIANCE_HEIGHT, "sky irradiance LUT"),
    ];
    let mut textures = Vec::with_capacity(specs.len());
    for (table, width, height, label) in specs {
        let bytes = crate::sky::rgba16f_bytes(table);
        match PinnedBgraTexture::create(device, resources, SKY_LUT_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE,
            width as u32, height as u32, &bytes, label)
        {
            Ok(texture) => textures.push(texture),
            Err(error) => {
                unsafe { for texture in &textures { texture.destroy(device); } }
                return Err(error);
            }
        }
    }
    eprintln!("earth-native: atmosphere tables baked in {:?}", started.elapsed());
    // Relief normals (binding 20): GEBCO slopes as BC5, or flat.
    let relief = match std::env::var_os("EARTH_NATIVE_RELIEF") {
        Some(path) => crate::day_color::load_preview_texture("EARTH_NATIVE_RELIEF", path, crate::day_color::PreviewColorSpace::Linear)
            .map_err(|error| -> Box<dyn std::error::Error> { error.into() })
            .and_then(|texture| {
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT,
                    vk::SamplerAddressMode::CLAMP_TO_EDGE, &texture, mapped.bytes(), "relief normals")
            }),
        None => Err("unset".into()),
    };
    let relief = match relief {
        Ok(texture) => {
            eprintln!("earth-native: relief normals {}", std::env::var("EARTH_NATIVE_RELIEF").unwrap_or_default());
            texture
        }
        Err(error) => {
            if std::env::var_os("EARTH_NATIVE_RELIEF").is_some() {
                eprintln!("earth-native: relief normals unavailable ({error}); using a flat surface");
            }
            match PinnedBgraTexture::create(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, 1, 1, &[128, 128, 128, 255], "flat relief") {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe { for texture in &textures { texture.destroy(device); } }
                    return Err(error);
                }
            }
        }
    };
    textures.push(relief);
    Ok(textures)
}

impl PinnedBgraTexture {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create(
        device: &Device,
        resources: &StarTextureResources,
        format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        width: u32,
        height: u32,
        bytes: &[u8],
        label: &str,
    ) -> RendererResult<Self> {
        let mips = [StarPanoramaMip {
            byte_offset: 0,
            width,
            height,
        }];
        Self::create_mipped(
            device,
            resources,
            format,
            address_mode_v,
            width,
            height,
            &mips,
            bytes,
            label,
        )
    }

    /// Uploads a preview texture: raw BGRA8 as `bgra_format`, or its offline
    /// block-compressed mips, whose colour space follows `bgra_format`.
    pub(super) fn create_from_preview(
        device: &Device,
        resources: &StarTextureResources,
        bgra_format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        texture: &PreviewTexture,
        bytes: &[u8],
        label: &str,
    ) -> RendererResult<Self> {
        let (width, height) = texture.extent();
        let srgb = bgra_format == STAR_PANORAMA_FORMAT;
        let format = match texture.block_format() {
            None => {
                return Self::create(device, resources, bgra_format, address_mode_v, width, height, bytes, label)
            }
            Some(BlockFormat::Bc1) if srgb => STAR_PANORAMA_BC1_FORMAT,
            Some(BlockFormat::Bc1) => return Err(format!("{label}: BC1 previews must be sRGB colour").into()),
            Some(BlockFormat::Bc3) if srgb => PREVIEW_BC3_SRGB_FORMAT,
            Some(BlockFormat::Bc3) => PREVIEW_BC3_LINEAR_FORMAT,
            // Single-channel data; sRGB-encoded sources decode in the shader.
            Some(BlockFormat::Bc4) => PREVIEW_BC4_FORMAT,
            Some(BlockFormat::Bc5) => PREVIEW_BC5_FORMAT,
        };
        Self::create_mipped(device, resources, format, address_mode_v, width, height, texture.mips(), bytes, label)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn create_mipped(
        device: &Device,
        resources: &StarTextureResources,
        format: vk::Format,
        address_mode_v: vk::SamplerAddressMode,
        width: u32,
        height: u32,
        mips: &[StarPanoramaMip],
        bytes: &[u8],
        label: &str,
    ) -> RendererResult<Self> {
        if mips.is_empty() {
            return Err(format!("{label} has no mip levels").into());
        }
        let format_features = match format {
            STAR_PANORAMA_FORMAT => resources.srgb_format_features,
            STAR_PANORAMA_BC1_FORMAT => resources.bc1_format_features,
            PREVIEW_BC3_SRGB_FORMAT | PREVIEW_BC3_LINEAR_FORMAT => resources.bc3_format_features,
            PREVIEW_BC4_FORMAT | PREVIEW_BC5_FORMAT => resources.bc4_format_features,
            LINEAR_PREVIEW_FORMAT => resources.linear_format_features,
            SKY_LUT_FORMAT => vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
                | vk::FormatFeatureFlags::TRANSFER_DST,
            _ => return Err("unsupported pinned texture format".into()),
        };
        validate_pinned_bgra_image_support(
            label,
            width,
            height,
            resources.max_image_dimension,
            format_features,
        )?;
        // Canonical colour/mask previews get a one-time GPU mip bake. Raw
        // 5x5 normal pages cannot be filtered across their unrelated neighbours.
        let generate_mips = mips.len() == 1 && width > 1 && height > 1
            && !is_block_compressed(format)
            && !label.contains("surface-normal")
            && format != SKY_LUT_FORMAT
            && format_features.contains(vk::FormatFeatureFlags::BLIT_SRC | vk::FormatFeatureFlags::BLIT_DST);
        let mip_levels = if generate_mips { u32::BITS - width.max(height).leading_zeros() } else { mips.len() as u32 };
        let staging = unsafe { StagingBuffer::create(device, resources.memory_properties, bytes)? };
        let allocation = match unsafe {
            ImageAllocation::create_mipped(
                device,
                resources.memory_properties,
                format,
                width,
                height,
                mip_levels,
                generate_mips,
            )
        } {
            Ok(allocation) => allocation,
            Err(error) => {
                unsafe { staging.destroy(device) };
                return Err(error);
            }
        };
        let upload = unsafe {
            upload_staging_mip_image(
                device,
                resources.queue,
                resources.command_pool,
                staging.buffer,
                allocation.image,
                mips,
                mip_levels,
            )
        };
        unsafe { staging.destroy(device) };
        if let Err(error) = upload {
            unsafe { allocation.destroy(device) };
            return Err(error);
        }
        let subresource_range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .base_mip_level(0)
            .level_count(mip_levels)
            .base_array_layer(0)
            .layer_count(1);
        let view_info = vk::ImageViewCreateInfo::default()
            .image(allocation.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(subresource_range);
        let view = match unsafe { device.create_image_view(&view_info, None) } {
            Ok(view) => view,
            Err(error) => {
                unsafe { allocation.destroy(device) };
                return Err(error.into());
            }
        };
        // With a single resident level and max_lod=0 the sampled level is
        // always 0, so inter-level blend mode is a no-op: NEAREST skips the
        // trilinear setup. A 1x1 has one texel, so NEAREST mag/min is exact.
        let single_mip = mip_levels == 1;
        let single_texel = single_mip && width == 1 && height == 1;
        // Equirect maps wrap in U. A 1-texel-high strip (Saturn ring, atmosphere
        // LUT) is radial/tabular, not periodic: inherit V so LINEAR cannot blend
        // the inner edge with the outer edge.
        let address_mode_u = if height == 1 || format == SKY_LUT_FORMAT {
            address_mode_v
        } else {
            vk::SamplerAddressMode::REPEAT
        };
        let sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(if single_texel { vk::Filter::NEAREST } else { vk::Filter::LINEAR })
            .min_filter(if single_texel { vk::Filter::NEAREST } else { vk::Filter::LINEAR })
            .mipmap_mode(if single_mip { vk::SamplerMipmapMode::NEAREST } else { vk::SamplerMipmapMode::LINEAR })
            .address_mode_u(address_mode_u)
            .address_mode_v(address_mode_v)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            // Grazing views (the limb, the poles of equirect maps) need
            // anisotropic footprints; isotropic mips smeared them radially.
            .anisotropy_enable(!single_mip && resources.max_anisotropy >= 1.0)
            .max_anisotropy(resources.max_anisotropy.max(1.0))
            .min_lod(0.0)
            .max_lod(mip_levels.saturating_sub(1) as f32);
        let sampler = match unsafe { device.create_sampler(&sampler_info, None) } {
            Ok(sampler) => sampler,
            Err(error) => {
                unsafe {
                    device.destroy_image_view(view, None);
                    allocation.destroy(device);
                }
                return Err(error.into());
            }
        };
        Ok(Self {
            image: allocation.image,
            memory: allocation.memory,
            view,
            sampler,
        })
    }

    pub(super) unsafe fn destroy(&self, device: &Device) {
        device.destroy_sampler(self.sampler, None);
        device.destroy_image_view(self.view, None);
        device.destroy_image(self.image, None);
        device.free_memory(self.memory, None);
    }
}

pub(super) fn allocate_texture_descriptor_set(
    device: &Device,
    resources: &StarTextureResources,
) -> RendererResult<vk::DescriptorSet> {
    let descriptor_set_layouts = [resources.descriptor_set_layout];
    let descriptor_allocate_info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(resources.descriptor_pool)
        .set_layouts(&descriptor_set_layouts);
    match unsafe { device.allocate_descriptor_sets(&descriptor_allocate_info) } {
        Ok(mut sets) if sets.len() == 1 => Ok(sets.remove(0)),
        Ok(_) => Err("Vulkan allocated an unexpected texture descriptor-set count".into()),
        Err(error) => Err(error.into()),
    }
}

impl PinnedPlanetTextures {
    pub(super) fn create_fallback(device: &Device, resources: &StarTextureResources) -> RendererResult<PinnedBgraTexture> {
        PinnedBgraTexture::create(
            device,
            resources,
            STAR_PANORAMA_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            1,
            1,
            &[0, 0, 0, 255],
            "planet fallback",
        )
    }

    pub(super) fn create_for_body(
        device: &Device,
        resources: &StarTextureResources,
        body: crate::body::Body,
        planet_previews: &PlanetPreviews,
        saturn_ring_preview: Option<&RingPreview>,
    ) -> RendererResult<Self> {
        let fallback = Self::create_fallback(device, resources)?;
        let albedo = match PinnedStarTexture::create_preview_or_fallback(
            device,
            resources,
            planet_previews.get(body),
            [0, 0, 0, 255],
            "planet albedo",
        ) {
            Ok(texture) => texture,
            Err(error) => {
                unsafe { fallback.destroy(device) };
                return Err(error);
            }
        };
        let ring = if body == crate::body::Body::Saturn {
            match saturn_ring_preview {
                Some(preview) => {
                    let source = preview.texture();
                    let mapped = source.map_payload()?;
                    PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, source, mapped.bytes(), "saturn ring")
                }
                None => Self::create_fallback(device, resources),
            }
        } else {
            Self::create_fallback(device, resources)
        };
        let ring = match ring {
            Ok(texture) => texture,
            Err(error) => {
                unsafe {
                    albedo.destroy(device);
                    fallback.destroy(device);
                }
                return Err(error);
            }
        };
        Ok(Self {
            resident: body,
            albedo,
            ring,
            fallback,
            resources: *resources,
        })
    }

    /// Descriptor infos for bindings 11..=15: binding 11 carries whichever
    /// body's albedo is resident (the shader reads it for every non-Earth
    /// body), 15 Saturn's ring; 12..=14 are legacy slots kept as fallbacks so
    /// the descriptor layout is unchanged.
    pub(super) fn descriptor_infos(&self) -> [vk::DescriptorImageInfo; 5] {
        let info = |texture: &PinnedBgraTexture| {
            vk::DescriptorImageInfo::default()
                .sampler(texture.sampler)
                .image_view(texture.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        };
        let resident_id = self.resident.id() as usize;
        [
            info(if resident_id != 0 { &self.albedo } else { &self.fallback }),
            info(&self.fallback),
            info(&self.fallback),
            info(&self.fallback),
            info(if resident_id == 4 { &self.ring } else { &self.fallback }),
        ]
    }

    /// Make `body`'s albedo (and Saturn's ring) resident, freeing the previous
    /// one. The descriptor set is shared by every output, so the GPU must be
    /// idle before the old texture is destroyed; the one-off stall only
    /// happens on a body switch.
    pub(super) fn swap(
        &mut self,
        device: &Device,
        descriptor_set: vk::DescriptorSet,
        body: crate::body::Body,
        planet_previews: &PlanetPreviews,
        saturn_ring_preview: Option<&RingPreview>,
    ) -> RendererResult<()> {
        if body == self.resident {
            return Ok(());
        }
        let albedo = PinnedStarTexture::create_preview_or_fallback(
            device,
            &self.resources,
            planet_previews.get(body),
            [0, 0, 0, 255],
            "planet albedo",
        )?;
        let ring = (|| -> RendererResult<PinnedBgraTexture> {
            match saturn_ring_preview.filter(|_| body == crate::body::Body::Saturn) {
                Some(preview) => {
                    let source = preview.texture();
                    let mapped = source.map_payload()?;
                    PinnedBgraTexture::create_from_preview(device, &self.resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, source, mapped.bytes(), "saturn ring")
                }
                None => Self::create_fallback(device, &self.resources),
            }
        })();
        let ring = match ring {
            Ok(ring) => ring,
            Err(error) => {
                unsafe { albedo.destroy(device) };
                return Err(error);
            }
        };
        if let Err(error) = unsafe { device.queue_wait_idle(self.resources.queue) } {
            unsafe {
                albedo.destroy(device);
                ring.destroy(device);
            }
            return Err(error.into());
        }
        let infos = {
            let old_albedo = std::mem::replace(&mut self.albedo, albedo);
            let old_ring = std::mem::replace(&mut self.ring, ring);
            self.resident = body;
            unsafe {
                old_albedo.destroy(device);
                old_ring.destroy(device);
            }
            self.descriptor_infos()
        };
        let mut writes = Vec::with_capacity(infos.len());
        for (binding, info) in infos.iter().enumerate() {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(descriptor_set)
                    .dst_binding(11 + binding as u32)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(std::slice::from_ref(info)),
            );
        }
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        Ok(())
    }

    pub(super) unsafe fn destroy(&self, device: &Device) {
        self.albedo.destroy(device);
        self.ring.destroy(device);
        self.fallback.destroy(device);
    }
}

impl PinnedStarTexture {
    /// Upload a planet albedo or ring texture, falling back to a 1x1 texture
    /// when the preview is absent so the shared descriptor set always carries
    /// a valid sampler for every switchable body.
    pub(super) fn create_preview_or_fallback(
        device: &Device,
        resources: &StarTextureResources,
        preview: Option<&PlanetPreview>,
        fallback: [u8; 4],
        label: &str,
    ) -> RendererResult<PinnedBgraTexture> {
        match preview {
            Some(preview) => {
                let source = preview.texture();
                let mapped = source.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, source, mapped.bytes(), label)
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &fallback,
                &format!("{label} fallback"),
            ),
        }
    }
    /// Keep the Moon albedo resident only while Earth is selected. The Moon
    /// disc branch is gated on `body == 0` in the star shader, so every other
    /// body carries the same 1x1 fallback a missing preview would. Mirrors
    /// `PinnedPlanetTextures::swap`: the replacement uploads first, the queue
    /// drains, and only then is the old image destroyed and binding 10
    /// rewritten, so the shared descriptor set never dangles.
    pub(super) fn sync_moon(
        &mut self,
        device: &Device,
        body: crate::body::Body,
        moon_preview: Option<&MoonPreview>,
    ) -> RendererResult<()> {
        let want_moon = body == crate::body::Body::Earth;
        if want_moon == self.moon_resident {
            return Ok(());
        }
        let started = std::time::Instant::now();
        // `create_preview_or_fallback` only handles planet albedos; the Moon
        // match below mirrors the `create` arms exactly.
        let replacement = match moon_preview.filter(|_| want_moon) {
            Some(preview) => {
                let moon_source = preview.texture();
                let mapped = moon_source.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, &self.planets.resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, moon_source, mapped.bytes(), "moon albedo")?
            }
            None => PinnedBgraTexture::create(
                device,
                &self.planets.resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[0, 0, 0, 255],
                "moon albedo fallback",
            )?,
        };
        unsafe { device.queue_wait_idle(self.planets.resources.queue)? };
        let old = std::mem::replace(&mut self.moon, replacement);
        unsafe { old.destroy(device) };
        self.moon_resident = want_moon;
        let info = [vk::DescriptorImageInfo::default()
            .sampler(self.moon.sampler)
            .image_view(self.moon.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set)
            .dst_binding(10)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&info)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
        eprintln!(
            "earth-native: moon albedo {} in {:?}",
            if want_moon { "restored" } else { "evicted" },
            started.elapsed()
        );
        Ok(())
    }

    pub(super) fn create(
        device: &Device,
        resources: &StarTextureResources,
        panorama: Option<&StarPanorama>,
        moon_preview: Option<&MoonPreview>,
        initial_body: crate::body::Body,
        planet_previews: &PlanetPreviews,
        saturn_ring_preview: Option<&RingPreview>,
    ) -> RendererResult<Self> {
        let panorama_texture = match panorama {
            Some(panorama) => {
                let (width, height) = panorama.extent();
                let mapped = panorama.map_payload()?;
                match panorama.format() {
                    StarPanoramaFormat::Bgra8Srgb => PinnedBgraTexture::create(
                        device,
                        resources,
                        STAR_PANORAMA_FORMAT,
                        vk::SamplerAddressMode::CLAMP_TO_EDGE,
                        width,
                        height,
                        mapped.bytes(),
                        "star panorama",
                    )?,
                    StarPanoramaFormat::Bc1Srgb => PinnedBgraTexture::create_mipped(
                        device,
                        resources,
                        STAR_PANORAMA_BC1_FORMAT,
                        vk::SamplerAddressMode::CLAMP_TO_EDGE,
                        width,
                        height,
                        panorama.mips(),
                        mapped.bytes(),
                        "BC1 star panorama",
                    )?,
                }
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[0, 0, 0, 255],
                "star panorama fallback",
            )?,
        };
        // The Moon disc only renders for Earth, so any other startup body
        // keeps a 1x1 fallback here exactly like a missing Moon preview.
        let moon_preview = if Renderer::body_residency_enabled() {
            moon_preview.filter(|_| initial_body == crate::body::Body::Earth)
        } else {
            moon_preview
        };
        let moon = match moon_preview {
            Some(preview) => {
                let moon_source = preview.texture();
                let mapped = moon_source.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, moon_source, mapped.bytes(), "moon albedo")?
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[0, 0, 0, 255],
                "moon albedo fallback",
            )?,
        };
        let planets = PinnedPlanetTextures::create_for_body(
            device,
            resources,
            initial_body,
            planet_previews,
            saturn_ring_preview,
        )?;
        let (catalog_bytes, catalog_width, catalog_height, star_count) = crate::star_catalog::bake();
        let catalog = match PinnedBgraTexture::create(
            device,
            resources,
            LINEAR_PREVIEW_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE,
            catalog_width,
            catalog_height,
            &catalog_bytes,
            "bright star catalogue",
        ) {
            Ok(texture) => texture,
            Err(error) => {
                unsafe {
                    panorama_texture.destroy(device);
                    moon.destroy(device);
                    planets.destroy(device);
                }
                return Err(error);
            }
        };
        let descriptor_set = match allocate_texture_descriptor_set(device, resources) {
            Ok(descriptor_set) => descriptor_set,
            Err(error) => {
                unsafe {
                    panorama_texture.destroy(device);
                    moon.destroy(device);
                    planets.destroy(device);
                    catalog.destroy(device);
                }
                return Err(error);
            }
        };
        let image_info = [vk::DescriptorImageInfo::default()
            .sampler(panorama_texture.sampler)
            .image_view(panorama_texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let moon_info = [vk::DescriptorImageInfo::default()
            .sampler(moon.sampler)
            .image_view(moon.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let catalog_info = [vk::DescriptorImageInfo::default()
            .sampler(catalog.sampler)
            .image_view(catalog.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];

        let planet_infos = planets.descriptor_infos();
        let mut writes = vec![
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(16)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&catalog_info),

            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&image_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(10)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&moon_info),
        ];
        for (binding, info) in planet_infos.iter().enumerate() {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(descriptor_set)
                    .dst_binding(11 + binding as u32)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(std::slice::from_ref(info)),
            );
        }
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        Ok(Self {
            texture: panorama_texture,
            catalog,
            star_count,
            moon,
            planets,
            descriptor_set,
            moon_resident: !Renderer::body_residency_enabled() || initial_body == crate::body::Body::Earth,
        })
    }

    pub(super) unsafe fn destroy(&self, device: &Device) {
        self.texture.destroy(device);
        self.moon.destroy(device);
        self.planets.destroy(device);
        self.catalog.destroy(device);
    }
}

pub(super) fn validate_pinned_bgra_image_support(
    label: &str,
    width: u32,
    height: u32,
    max_image_dimension: u32,
    format_features: vk::FormatFeatureFlags,
) -> RendererResult<()> {
    if width > max_image_dimension || height > max_image_dimension {
        return Err(format!(
            "{label} {width}x{height} exceeds this GPU's max 2D image dimension {max_image_dimension}"
        )
        .into());
    }
    let required = vk::FormatFeatureFlags::TRANSFER_DST
        | vk::FormatFeatureFlags::SAMPLED_IMAGE
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    if !format_features.contains(required) {
        return Err(
            "GPU cannot linearly sample and upload B8G8R8A8_SRGB raw textures".into(),
        );
    }
    Ok(())
}
