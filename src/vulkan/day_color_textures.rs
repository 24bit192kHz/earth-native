//! Pinned Earth surface textures (`PinnedDayColorTextures`).

use std::env;

use ash::{vk, Device};

use crate::day_color::{
    CloudPreviews, DayColorHemispheres, DesertCloudMaskPreview, HeightPreview, NightEmissionPreview,
    PreviewTexture, SurfaceNormalHemispheres, TilingNoisePreview,
};

use super::{RendererResult, LINEAR_PREVIEW_FORMAT, STAR_PANORAMA_FORMAT};
use super::textures::{allocate_texture_descriptor_set, PinnedBgraTexture, StarTextureResources};

/// Two fixed-resolution source hemispheres, used only until the virtual
/// texture streamer owns the day-colour channel.
pub(super) struct PinnedDayColorTextures {
    pub(super) resources: StarTextureResources,
    pub(super) east: PinnedBgraTexture,
    pub(super) west: PinnedBgraTexture,
    pub(super) normal_east: PinnedBgraTexture,
    pub(super) normal_west: PinnedBgraTexture,
    // A 1x1 black texture occupies this slot when the optional reference map
    // is absent, so the textured material always has a complete descriptor.
    pub(super) night: PinnedBgraTexture,
    pub(super) cloud_a: PinnedBgraTexture,
    pub(super) cloud_ba: PinnedBgraTexture,
    pub(super) tiling_noise: PinnedBgraTexture,
    pub(super) desert_cloud_mask: PinnedBgraTexture,
    pub(super) height: PinnedBgraTexture,
    pub(super) atmosphere: PinnedBgraTexture,
    pub(super) weather_fields: Option<PinnedBgraTexture>,
    pub(super) cloud_height: Option<PinnedBgraTexture>,
    /// False while a non-Earth body is selected: bindings 1-9/11/12 carry
    /// 1x1 fallbacks; the procedural path never binds this set off-Earth.
    pub(super) earth_resident: bool,
    pub(super) descriptor_set: vk::DescriptorSet,
}

impl PinnedDayColorTextures {
    pub(super) fn bind_environment_fields(&self, device: &Device) {
        // Valid fallback descriptors are required even when weather is disabled.
        // Weather uploads own binding 11 and must never replace authored clouds.
        let weather = self.weather_fields.as_ref().unwrap_or(&self.cloud_a);
        let height = self.cloud_height.as_ref().unwrap_or(&self.height);
        let infos = [weather, height].map(|texture| vk::DescriptorImageInfo::default()
            .sampler(texture.sampler).image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL));
        let writes: Vec<_> = infos.iter().enumerate().map(|(index, info)|
            vk::WriteDescriptorSet::default().dst_set(self.descriptor_set)
                .dst_binding(11 + index as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))).collect();
        unsafe { device.update_descriptor_sets(&writes, &[]) };
    }

    pub(super) fn load_cloud_height(&mut self, device: &Device) -> RendererResult<()> {
        let Some(path) = std::env::var_os("EARTH_NATIVE_CLOUD_HEIGHT") else { return Ok(()); };
        let source = crate::day_color::load_preview_texture("EARTH_NATIVE_CLOUD_HEIGHT",
            path, crate::day_color::PreviewColorSpace::Linear)?;
        let mapped = source.map_payload()?;
        self.cloud_height = Some(PinnedBgraTexture::create_from_preview(device, &self.resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, &source, mapped.bytes(), "authored cloud terrain height")?);
        Ok(())
    }

    pub(super) fn atmosphere_lut(device: &Device, resources: &StarTextureResources) -> RendererResult<PinnedBgraTexture> {
        PinnedBgraTexture::create(device, resources, LINEAR_PREVIEW_FORMAT,
            vk::SamplerAddressMode::CLAMP_TO_EDGE, crate::atmosphere::LUT_WIDTH as u32, 1,
            include_bytes!(concat!(env!("OUT_DIR"), "/atmosphere-column.bgra")), "atmosphere column LUT")
    }
    /// Rewrite one core binding (0..=9) after a swap. Binding 10 (atmosphere
    /// LUT) is never evicted; bindings 11/12 go through
    /// `bind_environment_fields`.
    pub(super) fn write_core_binding(&self, device: &Device, binding: u32, texture: &PinnedBgraTexture) {
        let info = [vk::DescriptorImageInfo::default()
            .sampler(texture.sampler)
            .image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.descriptor_set)
            .dst_binding(binding)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .image_info(&info)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
    }

    /// Rewrite bindings 0..=9 from the current fields.
    pub(super) fn write_core_bindings(&self, device: &Device) {
        let fields: [&PinnedBgraTexture; 10] = [
            &self.tiling_noise,
            &self.east,
            &self.west,
            &self.night,
            &self.cloud_a,
            &self.cloud_ba,
            &self.desert_cloud_mask,
            &self.height,
            &self.normal_east,
            &self.normal_west,
        ];
        for (binding, texture) in fields.into_iter().enumerate() {
            self.write_core_binding(device, binding as u32, texture);
        }
    }

    /// Replace the big Earth previews with 1x1 fallbacks once the last GPU
    /// use completes. Only the procedural path runs off-Earth and it never
    /// binds this descriptor set, yet every binding stays valid throughout.
    /// The tiling-noise preview (64 KiB) and atmosphere LUT (2 KiB) stay.
    pub(super) fn evict_earth_stack(&mut self, device: &Device) -> RendererResult<()> {
        if !self.earth_resident {
            return Ok(());
        }
        let started = std::time::Instant::now();
        // Upload every fallback before touching the resident stack, mirroring
        // `create_fallback`, so a failure leaves the current stack intact.
        let specs = [
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "evicted day east"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "evicted day west"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted night"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted clouds A"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted clouds BA"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted desert mask"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "evicted height"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [255, 128, 128, 255], "evicted normal east"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [255, 128, 128, 255], "evicted normal west"),
        ];
        let mut fallbacks = Vec::with_capacity(specs.len());
        for (format, address, bytes, label) in specs {
            match PinnedBgraTexture::create(device, &self.resources, format, address, 1, 1, &bytes, label) {
                Ok(texture) => fallbacks.push(texture),
                Err(error) => {
                    unsafe { for texture in fallbacks { texture.destroy(device); } }
                    return Err(error);
                }
            }
        }
        unsafe { device.queue_wait_idle(self.resources.queue)? };
        let mut fallbacks = fallbacks.into_iter();
        let olds = [
            std::mem::replace(&mut self.east, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.west, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.night, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.cloud_a, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.cloud_ba, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.desert_cloud_mask, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.height, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.normal_east, fallbacks.next().unwrap()),
            std::mem::replace(&mut self.normal_west, fallbacks.next().unwrap()),
        ];
        if let Some(previous) = self.weather_fields.take() {
            unsafe { previous.destroy(device) };
        }
        if let Some(previous) = self.cloud_height.take() {
            unsafe { previous.destroy(device) };
        }
        unsafe { for old in olds { old.destroy(device) } }
        self.earth_resident = false;
        self.write_core_bindings(device);
        self.bind_environment_fields(device);
        eprintln!("earth-native: earth preview stack evicted in {:?}", started.elapsed());
        Ok(())
    }

    pub(super) fn upload_day_east(
        device: &Device,
        resources: &StarTextureResources,
        hemispheres: &DayColorHemispheres,
    ) -> RendererResult<PinnedBgraTexture> {
        let mapped = hemispheres.east().map_canonical_payload(true)?;
        PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.east(), &mapped, "day-colour east hemisphere")
    }

    pub(super) fn upload_day_west(
        device: &Device,
        resources: &StarTextureResources,
        hemispheres: &DayColorHemispheres,
    ) -> RendererResult<PinnedBgraTexture> {
        let mapped = hemispheres.west().map_canonical_payload(false)?;
        PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.west(), &mapped, "day-colour west hemisphere")
    }

    pub(super) fn upload_or_fallback_night(
        device: &Device,
        resources: &StarTextureResources,
        night: Option<&NightEmissionPreview>,
    ) -> RendererResult<PinnedBgraTexture> {
        match night {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "night-emission preview")
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "night-emission fallback",
            ),
        }
    }

    pub(super) fn upload_or_fallback_cloud(
        device: &Device,
        resources: &StarTextureResources,
        cloud: Option<&PreviewTexture>,
        label: &str,
        fallback_label: &str,
    ) -> RendererResult<PinnedBgraTexture> {
        match cloud {
            Some(texture) => {
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), label)
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                fallback_label,
            ),
        }
    }

    pub(super) fn upload_or_fallback_normal(
        device: &Device,
        resources: &StarTextureResources,
        normal: Option<&PreviewTexture>,
        label: &str,
        fallback_label: &str,
    ) -> RendererResult<PinnedBgraTexture> {
        match normal {
            Some(texture) => {
                let mapped = texture.map_payload()?;
                PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, texture, mapped.bytes(), label)
            }
            None => PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[255, 128, 128, 255],
                fallback_label,
            ),
        }
    }

    /// Re-upload the full Earth stack before Earth presents again. Each field
    /// swaps in place and rewrites its own binding immediately, so an upload
    /// failure leaves a valid mixed stack, keeps `earth_resident` false, and
    /// the next frame retries. Labels, formats, and fallback bytes match
    /// `create` exactly.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn restore_earth_stack(
        &mut self,
        device: &Device,
        hemispheres: &DayColorHemispheres,
        surface_normals: Option<&SurfaceNormalHemispheres>,
        night_emission: Option<&NightEmissionPreview>,
        cloud_previews: Option<&CloudPreviews>,
        desert_cloud_mask: Option<&DesertCloudMaskPreview>,
        height_preview: Option<&HeightPreview>,
    ) -> RendererResult<()> {
        if self.earth_resident {
            return Ok(());
        }
        let started = std::time::Instant::now();
        unsafe { device.queue_wait_idle(self.resources.queue)? };
        let replacement = Self::upload_day_east(device, &self.resources, hemispheres)?;
        let old = std::mem::replace(&mut self.east, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 1, &self.east);
        let replacement = Self::upload_day_west(device, &self.resources, hemispheres)?;
        let old = std::mem::replace(&mut self.west, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 2, &self.west);
        let replacement = Self::upload_or_fallback_night(device, &self.resources, night_emission)?;
        let old = std::mem::replace(&mut self.night, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 3, &self.night);
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            cloud_previews.map(|previews| previews.a()),
            "cloud A preview",
            "cloud A fallback",
        )?;
        let old = std::mem::replace(&mut self.cloud_a, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 4, &self.cloud_a);
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            cloud_previews.map(|previews| previews.ba()),
            "cloud BA preview",
            "cloud BA fallback",
        )?;
        let old = std::mem::replace(&mut self.cloud_ba, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 5, &self.cloud_ba);
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            desert_cloud_mask.map(|preview| preview.texture()),
            "desert-cloud permission preview",
            "desert-cloud permission fallback",
        )?;
        let old = std::mem::replace(&mut self.desert_cloud_mask, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 6, &self.desert_cloud_mask);
        let replacement = Self::upload_or_fallback_cloud(
            device,
            &self.resources,
            height_preview.map(|preview| preview.texture()),
            "terrain-height preview",
            "terrain-height fallback",
        )?;
        let old = std::mem::replace(&mut self.height, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 7, &self.height);
        let replacement = Self::upload_or_fallback_normal(
            device,
            &self.resources,
            surface_normals.map(|normals| normals.east()),
            "surface-normal east hemisphere",
            "surface-normal east fallback",
        )?;
        let old = std::mem::replace(&mut self.normal_east, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 8, &self.normal_east);
        let replacement = Self::upload_or_fallback_normal(
            device,
            &self.resources,
            surface_normals.map(|normals| normals.west()),
            "surface-normal west hemisphere",
            "surface-normal west fallback",
        )?;
        let old = std::mem::replace(&mut self.normal_west, replacement);
        unsafe { old.destroy(device) };
        self.write_core_binding(device, 9, &self.normal_west);
        if let Err(error) = self.load_cloud_height(device) {
            self.bind_environment_fields(device);
            return Err(error);
        }
        self.earth_resident = true;
        self.bind_environment_fields(device);
        eprintln!("earth-native: earth preview stack restored in {:?}", started.elapsed());
        Ok(())
    }

    pub(super) fn create_fallback(
        device: &Device,
        resources: &StarTextureResources,
    ) -> RendererResult<Self> {
        let specs = [
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [255, 255, 255, 255], "fallback tiling noise"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "fallback day east"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [0, 0, 0, 255], "fallback day west"),
            (STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback night"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback clouds A"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback clouds BA"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback desert mask"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, [0, 0, 0, 255], "fallback height"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [128, 128, 255, 255], "fallback normal east"),
            (LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, [128, 128, 255, 255], "fallback normal west"),
        ];
        let mut textures = Vec::with_capacity(specs.len());
        for (format, address, bytes, label) in specs {
            match PinnedBgraTexture::create(device, resources, format, address, 1, 1, &bytes, label) {
                Ok(texture) => textures.push(texture),
                Err(error) => {
                    unsafe { for texture in textures { texture.destroy(device); } }
                    return Err(error);
                }
            }
        }
        match Self::atmosphere_lut(device, resources) {
            Ok(texture) => textures.push(texture),
            Err(error) => {
                unsafe { for texture in textures { texture.destroy(device); } }
                return Err(error);
            }
        }
        let descriptor_set = match allocate_texture_descriptor_set(device, resources) {
            Ok(set) => set,
            Err(error) => {
                unsafe { for texture in textures { texture.destroy(device); } }
                return Err(error);
            }
        };
        let infos: Vec<_> = textures.iter().map(|texture| vk::DescriptorImageInfo::default()
            .sampler(texture.sampler)
            .image_view(texture.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)).collect();
        let writes: Vec<_> = infos.iter().enumerate().map(|(binding, info)| {
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))
        }).collect();
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        let mut textures = textures.into_iter();
        let result = Self {
            tiling_noise: textures.next().unwrap(),
            resources: *resources,
            east: textures.next().unwrap(),
            west: textures.next().unwrap(),
            night: textures.next().unwrap(),
            cloud_a: textures.next().unwrap(),
            cloud_ba: textures.next().unwrap(),
            desert_cloud_mask: textures.next().unwrap(),
            height: textures.next().unwrap(),
            normal_east: textures.next().unwrap(),
            normal_west: textures.next().unwrap(),
            atmosphere: textures.next().unwrap(),
            weather_fields: None,
            cloud_height: None,
            descriptor_set,
            earth_resident: true,
        };
        result.bind_environment_fields(device);
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn create(
        device: &Device,
        resources: &StarTextureResources,
        hemispheres: &DayColorHemispheres,
        surface_normals: Option<&SurfaceNormalHemispheres>,
        night_emission: Option<&NightEmissionPreview>,
        cloud_previews: Option<&CloudPreviews>,
        tiling_noise: Option<&TilingNoisePreview>,
        desert_cloud_mask: Option<&DesertCloudMaskPreview>,
        height_preview: Option<&HeightPreview>,
    ) -> RendererResult<Self> {
        let east = {
            let mapped = hemispheres.east().map_canonical_payload(true)?;
            PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.east(), &mapped, "day-colour east hemisphere")?
        };
        let west = {
            let mapped = hemispheres.west().map_canonical_payload(false)?;
            match PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, hemispheres.west(), &mapped, "day-colour west hemisphere") {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe { east.destroy(device) };
                    return Err(error);
                }
            }
        };
        let night = match night_emission {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "night-emission preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "night-emission fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let cloud_a = match cloud_previews {
            Some(previews) => {
                let texture = previews.a();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "cloud A preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "cloud A fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let cloud_ba = match cloud_previews {
            Some(previews) => {
                let texture = previews.ba();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "cloud BA preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "cloud BA fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let tiling_noise = match tiling_noise {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, STAR_PANORAMA_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "cloud tiling-noise preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                STAR_PANORAMA_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[255, 255, 255, 255],
                "cloud tiling-noise fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let desert_cloud_mask = match desert_cloud_mask {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "desert-cloud permission preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            // A zero desert-distribution source means no authored terrain
            // suppression, preserving the legacy diagnostic when omitted.
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "desert-cloud permission fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let height = match height_preview {
            Some(preview) => {
                let texture = preview.texture();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::REPEAT, texture, mapped.bytes(), "terrain-height preview") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::REPEAT,
                1,
                1,
                &[0, 0, 0, 255],
                "terrain-height fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                        desert_cloud_mask.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let normal_east = match surface_normals {
            Some(normals) => {
                let texture = normals.east();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, texture, mapped.bytes(), "surface-normal east hemisphere") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[255, 128, 128, 255],
                "surface-normal east fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                        desert_cloud_mask.destroy(device);
                        height.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let normal_west = match surface_normals {
            Some(normals) => {
                let texture = normals.west();
                let mapped = match texture.map_payload() {
                    Ok(mapped) => mapped,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                            normal_east.destroy(device);
                        }
                        return Err(error.into());
                    }
                };
                match PinnedBgraTexture::create_from_preview(device, resources, LINEAR_PREVIEW_FORMAT, vk::SamplerAddressMode::CLAMP_TO_EDGE, texture, mapped.bytes(), "surface-normal west hemisphere") {
                    Ok(texture) => texture,
                    Err(error) => {
                        unsafe {
                            east.destroy(device);
                            west.destroy(device);
                            night.destroy(device);
                            cloud_a.destroy(device);
                            cloud_ba.destroy(device);
                            tiling_noise.destroy(device);
                            desert_cloud_mask.destroy(device);
                            height.destroy(device);
                            normal_east.destroy(device);
                        }
                        return Err(error);
                    }
                }
            }
            None => match PinnedBgraTexture::create(
                device,
                resources,
                LINEAR_PREVIEW_FORMAT,
                vk::SamplerAddressMode::CLAMP_TO_EDGE,
                1,
                1,
                &[255, 128, 128, 255],
                "surface-normal west fallback",
            ) {
                Ok(texture) => texture,
                Err(error) => {
                    unsafe {
                        east.destroy(device);
                        west.destroy(device);
                        night.destroy(device);
                        cloud_a.destroy(device);
                        cloud_ba.destroy(device);
                        tiling_noise.destroy(device);
                        desert_cloud_mask.destroy(device);
                        height.destroy(device);
                        normal_east.destroy(device);
                    }
                    return Err(error);
                }
            },
        };
        let descriptor_set = match allocate_texture_descriptor_set(device, resources) {
            Ok(descriptor_set) => descriptor_set,
            Err(error) => {
                unsafe {
                    east.destroy(device);
                    west.destroy(device);
                    night.destroy(device);
                    cloud_a.destroy(device);
                    cloud_ba.destroy(device);
                    tiling_noise.destroy(device);
                    desert_cloud_mask.destroy(device);
                    height.destroy(device);
                    normal_east.destroy(device);
                    normal_west.destroy(device);
                }
                return Err(error);
            }
        };
        let east_info = [vk::DescriptorImageInfo::default()
            .sampler(east.sampler)
            .image_view(east.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let west_info = [vk::DescriptorImageInfo::default()
            .sampler(west.sampler)
            .image_view(west.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let night_info = [vk::DescriptorImageInfo::default()
            .sampler(night.sampler)
            .image_view(night.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let cloud_a_info = [vk::DescriptorImageInfo::default()
            .sampler(cloud_a.sampler)
            .image_view(cloud_a.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let cloud_ba_info = [vk::DescriptorImageInfo::default()
            .sampler(cloud_ba.sampler)
            .image_view(cloud_ba.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let tiling_noise_info = [vk::DescriptorImageInfo::default()
            .sampler(tiling_noise.sampler)
            .image_view(tiling_noise.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let desert_cloud_mask_info = [vk::DescriptorImageInfo::default()
            .sampler(desert_cloud_mask.sampler)
            .image_view(desert_cloud_mask.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let height_info = [vk::DescriptorImageInfo::default()
            .sampler(height.sampler)
            .image_view(height.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let normal_east_info = [vk::DescriptorImageInfo::default()
            .sampler(normal_east.sampler)
            .image_view(normal_east.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let normal_west_info = [vk::DescriptorImageInfo::default()
            .sampler(normal_west.sampler)
            .image_view(normal_west.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&tiling_noise_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&east_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&west_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&night_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&cloud_a_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&cloud_ba_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&desert_cloud_mask_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&height_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&normal_east_info),
            vk::WriteDescriptorSet::default()
                .dst_set(descriptor_set)
                .dst_binding(9)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&normal_west_info),
        ];
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        let mut result = Self {
            east,
            resources: *resources,
            west,
            normal_east,
            normal_west,
            night,
            cloud_a,
            cloud_ba,
            tiling_noise,
            desert_cloud_mask,
            height,
            atmosphere: Self::atmosphere_lut(device, resources)?,
            weather_fields: None,
            cloud_height: None,
            descriptor_set,
            earth_resident: true,
        };
        if let Err(error) = result.load_cloud_height(device) {
            unsafe { result.destroy(device); }
            return Err(error);
        }
        result.bind_environment_fields(device);
        let info = [vk::DescriptorImageInfo::default()
            .sampler(result.atmosphere.sampler).image_view(result.atmosphere.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = [vk::WriteDescriptorSet::default().dst_set(descriptor_set).dst_binding(10)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(&info)];
        unsafe { device.update_descriptor_sets(&write, &[]) };
        Ok(result)
    }

    pub(super) unsafe fn destroy(&self, device: &Device) {
        self.east.destroy(device);
        self.west.destroy(device);
        self.normal_east.destroy(device);
        self.normal_west.destroy(device);
        self.night.destroy(device);
        self.cloud_a.destroy(device);
        self.cloud_ba.destroy(device);
        self.tiling_noise.destroy(device);
        self.desert_cloud_mask.destroy(device);
        self.height.destroy(device);
        self.atmosphere.destroy(device);
        if let Some(texture) = &self.weather_fields { texture.destroy(device); }
        if let Some(texture) = &self.cloud_height { texture.destroy(device); }
    }
}
