//! Graphics pipelines: the scene `Pipeline` and its creation helpers.

use std::{env, ffi::CString, io::Cursor, mem::size_of};

use ash::{util::read_spv, vk, Device};

use super::{
    Renderer, RendererResult, LINEAR_PREVIEW_FORMAT, PREVIEW_BC3_SRGB_FORMAT, PREVIEW_BC4_FORMAT,
    STAR_PANORAMA_BC1_FORMAT, STAR_PANORAMA_FORMAT,
};
use super::day_color_textures::PinnedDayColorTextures;
use super::frame::{ShaderFrame, StarFrame};
use super::post::{PostPipeline, HDR_FORMAT};
use super::textures::{upload_sky_luts, PinnedBgraTexture, PinnedStarTexture, StarTextureResources};
use super::vt::{VirtualTexture, VtKind};

pub(super) struct Pipeline {
    pub(super) color_format: vk::Format,
    pub(super) layout: vk::PipelineLayout,
    pub(super) star_descriptor_set_layout: vk::DescriptorSetLayout,
    pub(super) star_descriptor_pool: vk::DescriptorPool,
    pub(super) vt_descriptor_set_layout: vk::DescriptorSetLayout,
    pub(super) vt_descriptor_pool: vk::DescriptorPool,
    pub(super) stars_procedural: vk::Pipeline,
    pub(super) stars_textured: vk::Pipeline,
    pub(super) earth_procedural: vk::Pipeline,
    pub(super) earth_textured: vk::Pipeline,
    /// One additive quad per catalogue star, with its own push-constant block.
    pub(super) star_points_layout: vk::PipelineLayout,
    pub(super) star_points: vk::Pipeline,
    /// Camera stage: HDR scene target -> swapchain.
    pub(super) post: PostPipeline,
}

pub(super) fn uses_textured_celestial_pass(has_panorama: bool, has_moon: bool) -> bool {
    has_panorama || has_moon
}

impl Renderer {
    pub(super) fn ensure_pipeline(&mut self, color_format: vk::Format) -> RendererResult<()> {
        let (
            memory_properties,
            max_star_image_dimension,
            max_push_constants_size,
            srgb_format_features,
            bc1_format_features,
            bc3_format_features,
            bc4_format_features,
            linear_format_features,
            max_anisotropy,
        ) = {
            let device = self
                .device
                .as_ref()
                .expect("device initialized before pipeline");
            let physical_device = device.physical_device;
            let memory_properties = unsafe {
                self.instance
                    .get_physical_device_memory_properties(physical_device)
            };
            let properties = unsafe {
                self.instance
                    .get_physical_device_properties(physical_device)
            };
            let srgb_format_properties = unsafe {
                self.instance
                    .get_physical_device_format_properties(physical_device, STAR_PANORAMA_FORMAT)
            };
            let linear_format_properties = unsafe {
                self.instance
                    .get_physical_device_format_properties(physical_device, LINEAR_PREVIEW_FORMAT)
            };
            let format_features = |format| unsafe {
                self.instance
                    .get_physical_device_format_properties(physical_device, format)
                    .optimal_tiling_features
            };
            let bc1_format_properties = unsafe {
                self.instance.get_physical_device_format_properties(
                    physical_device,
                    STAR_PANORAMA_BC1_FORMAT,
                )
            };
            (
                memory_properties,
                properties.limits.max_image_dimension2_d,
                properties.limits.max_push_constants_size,
                srgb_format_properties.optimal_tiling_features,
                bc1_format_properties.optimal_tiling_features,
                format_features(PREVIEW_BC3_SRGB_FORMAT),
                format_features(PREVIEW_BC4_FORMAT),
                linear_format_properties.optimal_tiling_features,
                {
                    let features = unsafe { self.instance.get_physical_device_features(physical_device) };
                    if features.sampler_anisotropy == vk::TRUE {
                        properties.limits.max_sampler_anisotropy.min(8.0)
                    } else {
                        0.0
                    }
                },
            )
        };
        let device = self
            .device
            .as_mut()
            .expect("device initialized before pipeline");
        if max_push_constants_size < size_of::<ShaderFrame>() as u32 {
            return Err(format!(
                "GPU supports {max_push_constants_size} push-constant bytes; celestial frame requires {}",
                size_of::<ShaderFrame>()
            )
            .into());
        }
        if let Some(pipeline) = device.pipeline.as_ref() {
            if pipeline.color_format == color_format {
                return Ok(());
            }
            return Err("Wayland outputs selected incompatible swapchain color formats".into());
        }
        // Borrow, never take: EXP-001 re-uploads these after an off-Earth
        // eviction, and the descriptors hold only paths and dimensions.
        let star_panorama = self.star_panorama.as_ref();
        let day_color = self.day_color.as_ref();
        let surface_normals = self.surface_normals.as_ref();
        let night_emission = self.night_emission.as_ref();
        let cloud_previews = self.cloud_previews.as_ref();
        let tiling_noise = self.tiling_noise.as_ref();
        let desert_cloud_mask = self.desert_cloud_mask.as_ref();
        let height_preview = self.height_preview.as_ref();
        let moon_preview = self.moon_preview.as_ref();
        let planet_previews = &self.planet_previews;
        let saturn_ring_preview = self.saturn_ring_preview.as_ref();
        let pipeline = Pipeline::create(&device.device, color_format)?;
        let star_resources = StarTextureResources {
            memory_properties,
            max_image_dimension: max_star_image_dimension,
            srgb_format_features,
            bc1_format_features,
            bc3_format_features,
            bc4_format_features,
            linear_format_features,
            max_anisotropy,
            queue: device.queue,
            command_pool: device.command_pool,
            descriptor_pool: pipeline.star_descriptor_pool,
            descriptor_set_layout: pipeline.star_descriptor_set_layout,
        };
        // Each resource is released again if a later one fails, so a
        // retry on the next output configure starts clean instead of
        // leaking the previous attempt's textures.
        let mut star_texture = None;
        let mut day_color_textures = None;
        let mut vt: Option<VirtualTexture> = None;
        let mut static_texture = None;
        let built = (|| -> RendererResult<Vec<PinnedBgraTexture>> {
            if uses_textured_celestial_pass(star_panorama.is_some(), moon_preview.is_some()) || planet_previews.any() {
                star_texture = Some(PinnedStarTexture::create(
                    &device.device,
                    &star_resources,
                    star_panorama,
                    moon_preview,
                    self.current_body,
                    planet_previews,
                    saturn_ring_preview,
                )?);
            }
            day_color_textures = Some(match day_color {
                Some(hemispheres) => PinnedDayColorTextures::create(
                    &device.device,
                    &star_resources,
                    hemispheres,
                    surface_normals,
                    night_emission,
                    cloud_previews,
                    tiling_noise,
                    desert_cloud_mask,
                    height_preview,
                )?,
                None => PinnedDayColorTextures::create_fallback(&device.device, &star_resources)?,
            });
            let day_vt = vt.insert(VirtualTexture::create_disabled(
                &device.device,
                &self.instance,
                device.physical_device,
                device.queue,
                device.command_pool,
                pipeline.vt_descriptor_pool,
                pipeline.vt_descriptor_set_layout,
                memory_properties,
                self.vt_config,
                VtKind::Day,
                None,
            )?);
            // Always created (1x1 and disabled without the file): the shader
            // statically uses bindings 3-7 of the day VT's set.
            static_texture = Some(VirtualTexture::create_disabled(
                &device.device,
                &self.instance,
                device.physical_device,
                device.queue,
                device.command_pool,
                pipeline.vt_descriptor_pool,
                pipeline.vt_descriptor_set_layout,
                memory_properties,
                self.static_vt_config,
                VtKind::Static,
                Some(day_vt.descriptor_set),
            )?);
            upload_sky_luts(&device.device, &star_resources)
        })();
        let sky_luts = match built {
            Ok(luts) => luts,
            Err(error) => {
                unsafe {
                    if let Some(mut texture) = static_texture {
                        texture.destroy(&device.device, device.command_pool);
                    }
                    if let Some(mut texture) = vt {
                        texture.destroy(&device.device, device.command_pool);
                    }
                    if let Some(textures) = day_color_textures.as_ref() {
                        textures.destroy(&device.device);
                    }
                    if let Some(texture) = star_texture.as_ref() {
                        texture.destroy(&device.device);
                    }
                    pipeline.destroy(&device.device);
                }
                return Err(error);
            }
        };
        if let Some(textures) = day_color_textures.as_ref() {
            let infos: Vec<_> = sky_luts.iter().map(|texture| vk::DescriptorImageInfo::default()
                .sampler(texture.sampler)
                .image_view(texture.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)).collect();
            let writes: Vec<_> = infos.iter().enumerate().map(|(index, info)| vk::WriteDescriptorSet::default()
                .dst_set(textures.descriptor_set)
                .dst_binding(17 + index as u32)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(std::slice::from_ref(info))).collect();
            unsafe { device.device.update_descriptor_sets(&writes, &[]) };
        }
        device.sky_luts = sky_luts;
        device.star_texture = star_texture;
        device.day_color_textures = day_color_textures;
        device.virtual_texture = vt;
        device.static_texture = static_texture;
        device.pipeline = Some(pipeline);
        Ok(())
    }
}

impl Pipeline {
    pub(super) fn create(device: &Device, color_format: vk::Format) -> RendererResult<Self> {
        let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/earth.vert.spv"
        ))))?;
        let stars_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/stars.frag.spv"
        ))))?;
        let stars_textured_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/stars_textured.frag.spv"
        ))))?;
        let earth_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/earth.frag.spv"
        ))))?;
        let earth_textured_code = read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/earth_textured.frag.spv"
        ))))?;
        let vertex_module_info = vk::ShaderModuleCreateInfo::default().code(&vertex_code);
        let stars_procedural_module_info = vk::ShaderModuleCreateInfo::default().code(&stars_code);
        let stars_textured_module_info =
            vk::ShaderModuleCreateInfo::default().code(&stars_textured_code);
        let earth_module_info = vk::ShaderModuleCreateInfo::default().code(&earth_code);
        let earth_textured_module_info =
            vk::ShaderModuleCreateInfo::default().code(&earth_textured_code);
        let vertex_module = unsafe { device.create_shader_module(&vertex_module_info, None)? };
        let stars_procedural_module =
            match unsafe { device.create_shader_module(&stars_procedural_module_info, None) } {
                Ok(module) => module,
                Err(error) => {
                    unsafe { device.destroy_shader_module(vertex_module, None) };
                    return Err(error.into());
                }
            };
        let stars_textured_module =
            match unsafe { device.create_shader_module(&stars_textured_module_info, None) } {
                Ok(module) => module,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                    }
                    return Err(error.into());
                }
            };
        let earth_module = match unsafe { device.create_shader_module(&earth_module_info, None) } {
            Ok(module) => module,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                }
                return Err(error.into());
            }
        };
        let earth_textured_module =
            match unsafe { device.create_shader_module(&earth_textured_module_info, None) } {
                Ok(module) => module,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                        device.destroy_shader_module(stars_textured_module, None);
                        device.destroy_shader_module(earth_module, None);
                    }
                    return Err(error.into());
                }
            };
        let descriptor_bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(8)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(9)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(10)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(11)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(12)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(13)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(14)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(15)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),            // Hipparcos star catalogue (star set only, stars_points.vert).
            vk::DescriptorSetLayoutBinding::default()
                .binding(16)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::VERTEX),
            // Atmosphere tables (Earth set only): transmittance, multiple
            // scattering, sky irradiance.
            vk::DescriptorSetLayoutBinding::default()
                .binding(17)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(18)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(19)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            // GEBCO relief normals (Earth set only).
            vk::DescriptorSetLayoutBinding::default()
                .binding(20)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let descriptor_layout_info =
            vk::DescriptorSetLayoutCreateInfo::default().bindings(&descriptor_bindings);
        let star_descriptor_set_layout =
            match unsafe { device.create_descriptor_set_layout(&descriptor_layout_info, None) } {
                Ok(layout) => layout,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                        device.destroy_shader_module(stars_textured_module, None);
                        device.destroy_shader_module(earth_module, None);
                        device.destroy_shader_module(earth_textured_module, None);
                    }
                    return Err(error.into());
                }
            };
        let descriptor_pool_sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(42)];
        let descriptor_pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(2)
            .pool_sizes(&descriptor_pool_sizes);
        let star_descriptor_pool =
            match unsafe { device.create_descriptor_pool(&descriptor_pool_info, None) } {
                Ok(pool) => pool,
                Err(error) => {
                    unsafe {
                        device.destroy_shader_module(vertex_module, None);
                        device.destroy_shader_module(stars_procedural_module, None);
                        device.destroy_shader_module(stars_textured_module, None);
                        device.destroy_shader_module(earth_module, None);
                        device.destroy_shader_module(earth_textured_module, None);
                        device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                    }
                    return Err(error.into());
                }
            };
        let vt_bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            // Static VT (VtKind::Static): page table, parameters, night,
            // cloud and relief atlases.
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(4)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            vk::DescriptorSetLayoutBinding::default()
                .binding(7)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let vt_layout_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&vt_bindings);
        let vt_descriptor_set_layout = match unsafe {
            device.create_descriptor_set_layout(&vt_layout_info, None)
        } {
            Ok(layout) => layout,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error.into());
            }
        };
        let vt_pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(6),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(2),
        ];
        let vt_pool_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(1)
            .pool_sizes(&vt_pool_sizes);
        let vt_descriptor_pool = match unsafe { device.create_descriptor_pool(&vt_pool_info, None) } {
            Ok(pool) => pool,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_set_layout(vt_descriptor_set_layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error.into());
            }
        };
        let push_constants = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(size_of::<ShaderFrame>() as u32)];
        let set_layouts = [star_descriptor_set_layout, vt_descriptor_set_layout];
        let layout_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts)
            .push_constant_ranges(&push_constants);
        let layout = match unsafe { device.create_pipeline_layout(&layout_info, None) } {
            Ok(layout) => layout,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_descriptor_pool(vt_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(vt_descriptor_set_layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error.into());
            }
        };
        let stars_procedural = create_graphics_pipeline(
            device,
            vertex_module,
            stars_procedural_module,
            layout,
            HDR_FORMAT,
            Blend::Opaque,
        );
        let stars_procedural = match stars_procedural {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let stars_textured = create_graphics_pipeline(
            device,
            vertex_module,
            stars_textured_module,
            layout,
            HDR_FORMAT,
            Blend::Opaque,
        );
        let stars_textured = match stars_textured {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let earth_procedural = create_graphics_pipeline(
            device,
            vertex_module,
            earth_module,
            layout,
            HDR_FORMAT,
            Blend::Transmittance,
        );
        let earth_procedural = match earth_procedural {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_shader_module(vertex_module, None);
                    device.destroy_shader_module(stars_procedural_module, None);
                    device.destroy_shader_module(stars_textured_module, None);
                    device.destroy_shader_module(earth_module, None);
                    device.destroy_shader_module(earth_textured_module, None);
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let earth_textured = create_graphics_pipeline(
            device,
            vertex_module,
            earth_textured_module,
            layout,
            HDR_FORMAT,
            Blend::Transmittance,
        );
        unsafe {
            device.destroy_shader_module(vertex_module, None);
            device.destroy_shader_module(stars_procedural_module, None);
            device.destroy_shader_module(stars_textured_module, None);
            device.destroy_shader_module(earth_module, None);
            device.destroy_shader_module(earth_textured_module, None);
        }
        let earth_textured = match earth_textured {
            Ok(pipeline) => pipeline,
            Err(error) => {
                unsafe {
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        let (star_points_layout, star_points) =
            match create_star_points_pipeline(device, star_descriptor_set_layout, HDR_FORMAT) {
                Ok(created) => created,
                Err(error) => {
                    unsafe {
                        device.destroy_pipeline(stars_procedural, None);
                        device.destroy_pipeline(stars_textured, None);
                        device.destroy_pipeline(earth_procedural, None);
                        device.destroy_pipeline(earth_textured, None);
                        device.destroy_pipeline_layout(layout, None);
                        device.destroy_descriptor_pool(star_descriptor_pool, None);
                        device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                    }
                    return Err(error);
                }
            };
        let post = match PostPipeline::create(device, color_format) {
            Ok(post) => post,
            Err(error) => {
                unsafe {
                    device.destroy_pipeline(stars_procedural, None);
                    device.destroy_pipeline(stars_textured, None);
                    device.destroy_pipeline(earth_procedural, None);
                    device.destroy_pipeline(earth_textured, None);
                    device.destroy_pipeline(star_points, None);
                    device.destroy_pipeline_layout(star_points_layout, None);
                    device.destroy_pipeline_layout(layout, None);
                    device.destroy_descriptor_pool(star_descriptor_pool, None);
                    device.destroy_descriptor_set_layout(star_descriptor_set_layout, None);
                }
                return Err(error);
            }
        };
        Ok(Self {
            post,
            star_points_layout,
            star_points,
            color_format,
            layout,
            star_descriptor_set_layout,
            star_descriptor_pool,
            vt_descriptor_set_layout,
            vt_descriptor_pool,
            stars_procedural,
            stars_textured,
            earth_procedural,
            earth_textured,
        })
    }

    pub(super) unsafe fn destroy(&self, device: &Device) {
        self.post.destroy(device);
        device.destroy_pipeline(self.stars_procedural, None);
        device.destroy_pipeline(self.stars_textured, None);
        device.destroy_pipeline(self.earth_procedural, None);
        device.destroy_pipeline(self.earth_textured, None);
        device.destroy_pipeline(self.star_points, None);
        device.destroy_pipeline_layout(self.star_points_layout, None);
        device.destroy_pipeline_layout(self.layout, None);
        device.destroy_descriptor_pool(self.vt_descriptor_pool, None);
        device.destroy_descriptor_set_layout(self.vt_descriptor_set_layout, None);
        device.destroy_descriptor_pool(self.star_descriptor_pool, None);
        device.destroy_descriptor_set_layout(self.star_descriptor_set_layout, None);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Blend {
    Opaque,
    Additive,
    /// Dual-source: premultiplied radiance plus per-channel transmittance of
    /// what lies behind (the air reddens the Sun and stars it covers).
    Transmittance,
}

/// Layout (star texture set + `StarFrame` push constants) and additive
/// pipeline for the per-star quads.
pub(super) fn create_star_points_pipeline(
    device: &Device,
    star_descriptor_set_layout: vk::DescriptorSetLayout,
    color_format: vk::Format,
) -> RendererResult<(vk::PipelineLayout, vk::Pipeline)> {
    let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/stars_points.vert.spv"))))?;
    let fragment_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/stars_points.frag.spv"))))?;
    let set_layouts = [star_descriptor_set_layout];
    let push_ranges = [vk::PushConstantRange::default()
        .stage_flags(vk::ShaderStageFlags::VERTEX)
        .offset(0)
        .size(size_of::<StarFrame>() as u32)];
    let layout_info = vk::PipelineLayoutCreateInfo::default()
        .set_layouts(&set_layouts)
        .push_constant_ranges(&push_ranges);
    let layout = unsafe { device.create_pipeline_layout(&layout_info, None) }?;
    let modules = unsafe {
        let vertex = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vertex_code), None);
        let fragment = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&fragment_code), None);
        match (vertex, fragment) {
            (Ok(vertex), Ok(fragment)) => Ok((vertex, fragment)),
            (vertex, fragment) => {
                for module in [vertex.ok(), fragment.ok()].into_iter().flatten() {
                    device.destroy_shader_module(module, None);
                }
                device.destroy_pipeline_layout(layout, None);
                Err(vertex.err().or(fragment.err()).unwrap_or(vk::Result::ERROR_UNKNOWN))
            }
        }
    }?;
    let pipeline = create_graphics_pipeline(device, modules.0, modules.1, layout, color_format, Blend::Additive);
    unsafe {
        device.destroy_shader_module(modules.0, None);
        device.destroy_shader_module(modules.1, None);
    }
    match pipeline {
        Ok(pipeline) => Ok((layout, pipeline)),
        Err(error) => {
            unsafe { device.destroy_pipeline_layout(layout, None) };
            Err(error)
        }
    }
}

pub(super) fn create_graphics_pipeline(
    device: &Device,
    vertex_module: vk::ShaderModule,
    fragment_module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    color_format: vk::Format,
    blend: Blend,
) -> RendererResult<vk::Pipeline> {
    let entry_name = CString::new("main")?;
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex_module)
            .name(&entry_name),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment_module)
            .name(&entry_name),
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport_state = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    // Additive keeps the destination alpha: (0 * src) + (1 * dst).
    let (src_color, dst_color, src_alpha, dst_alpha) = match blend {
        Blend::Additive => (vk::BlendFactor::ONE, vk::BlendFactor::ONE, vk::BlendFactor::ZERO, vk::BlendFactor::ONE),
        _ => (vk::BlendFactor::ONE, vk::BlendFactor::SRC1_COLOR, vk::BlendFactor::ONE, vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
    };
    let color_attachment = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(blend != Blend::Opaque)
        .src_color_blend_factor(src_color)
        .dst_color_blend_factor(dst_color)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(src_alpha)
        .dst_alpha_blend_factor(dst_alpha)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let color_blend =
        vk::PipelineColorBlendStateCreateInfo::default().attachments(&color_attachment);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic_state =
        vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let color_formats = [color_format];
    let mut rendering_info =
        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&color_formats);
    let pipeline_info = [vk::GraphicsPipelineCreateInfo::default()
        .push_next(&mut rendering_info)
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport_state)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&color_blend)
        .dynamic_state(&dynamic_state)
        .layout(layout)
        .render_pass(vk::RenderPass::null())];
    match unsafe {
        device.create_graphics_pipelines(vk::PipelineCache::null(), &pipeline_info, None)
    } {
        Ok(mut pipelines) => Ok(pipelines.remove(0)),
        Err((pipelines, error)) => {
            unsafe {
                for pipeline in pipelines {
                    device.destroy_pipeline(pipeline, None);
                }
            }
            Err(error.into())
        }
    }
}
