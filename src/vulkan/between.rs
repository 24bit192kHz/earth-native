//! Frames shown between rendered stills (shaders/between.frag).
//!
//! From the ISS the ground crosses a desktop monitor at ~40 px/s. Rendering
//! the scene for every frame shown forced a choice between a picture that
//! steps two pixels at a time and a GPU that never rests. But nothing in that
//! motion has to be rendered: the camera's path is known ahead, the ground is
//! a sphere and the sky is at infinity. So each output keeps a few finished
//! pictures ("stills") made for moments just ahead of the screen, and what it
//! shows at any moment is the two or three stills around it, each moved to
//! where the camera is now. A shown frame costs one pass of a few texture
//! reads.
//!
//! What the stills weigh is a quadratic B-spline over their moments: no still
//! ever stands alone, none comes or goes with a step, and whatever the motion
//! does not explain (the Sun's glint, cloud tops 10 km over the sphere) fades
//! from one into the next. Every still is also drawn a fraction of a pixel
//! aside from the others, so that a frame has two or three samples of each
//! point: lamps and cloud edges do not flicker as they cross the pixel grid,
//! and the picture is as sharp at a still's own moment as between two. A
//! still that comes late costs only that blend: the last is moved on alone.

use std::{io::Cursor, mem::size_of};

use ash::{util::read_spv, vk, Device};

use crate::frame::*;
use super::{find_memory_type, RendererResult};

/// Stills keep the display encoding in 10 bits: finer than either swapchain
/// needs after two of them are resampled and blended, at 4 bytes a pixel.
pub(super) const STILL_FORMAT: vk::Format = vk::Format::A2B10G10R10_UNORM_PACK32;
const MAX_OUTPUTS: u32 = 32;

pub(super) struct BetweenPipeline {
    set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    sampler: vk::Sampler,
}

impl BetweenPipeline {
    pub fn create(device: &Device, swapchain_format: vk::Format) -> RendererResult<Self> {
        let vertex_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/earth.vert.spv"))))?;
        let fragment_code = read_spv(&mut Cursor::new(include_bytes!(concat!(env!("OUT_DIR"), "/between.frag.spv"))))?;
        // One set per still; a frame binds three of them.
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let mut made = Self {
            set_layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            sampler: vk::Sampler::null(),
        };
        // Destroying a null handle does nothing, so one path releases
        // whatever an error leaves half made.
        let built = (|| -> RendererResult<()> {
            unsafe {
                made.set_layout = device.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)?;
                let sizes = [vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(MAX_OUTPUTS * STILLS as u32)];
                made.pool = device.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                        .max_sets(MAX_OUTPUTS * STILLS as u32)
                        .pool_sizes(&sizes),
                    None,
                )?;
                let set_layouts = [made.set_layout; 3];
                let push = [vk::PushConstantRange::default()
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                    .size(size_of::<BetweenFrame>() as u32)];
                made.layout = device.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts).push_constant_ranges(&push), None)?;
                made.sampler = device.create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                    None,
                )?;
                let vertex = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&vertex_code), None)?;
                let fragment = match device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&fragment_code), None) {
                    Ok(module) => module,
                    Err(error) => {
                        device.destroy_shader_module(vertex, None);
                        return Err(error.into());
                    }
                };
                let pipeline = super::create_graphics_pipeline(
                    device, vertex, fragment, made.layout, swapchain_format, super::Blend::Opaque);
                device.destroy_shader_module(fragment, None);
                device.destroy_shader_module(vertex, None);
                made.pipeline = pipeline?;
            }
            Ok(())
        })();
        match built {
            Ok(()) => Ok(made),
            Err(error) => {
                unsafe { made.destroy(device) };
                Err(error)
            }
        }
    }

    pub unsafe fn destroy(&self, device: &Device) {
        device.destroy_pipeline(self.pipeline, None);
        device.destroy_sampler(self.sampler, None);
        device.destroy_pipeline_layout(self.layout, None);
        device.destroy_descriptor_pool(self.pool, None);
        device.destroy_descriptor_set_layout(self.set_layout, None);
    }
}

/// One finished picture of an output.
#[derive(Clone, Copy)]
struct Still {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    set: vk::DescriptorSet,
}

/// An output's stills, reused in turn.
pub(super) struct Stills {
    pub extent: vk::Extent2D,
    pub held: HeldStills,
    pool: vk::DescriptorPool,
    stills: [Still; STILLS],
}

impl Stills {
    pub fn create(
        device: &Device,
        memory_properties: vk::PhysicalDeviceMemoryProperties,
        pipeline: &BetweenPipeline,
        extent: vk::Extent2D,
    ) -> RendererResult<Self> {
        let empty = Still {
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            set: vk::DescriptorSet::null(),
        };
        let mut made = Self {
            extent,
            held: HeldStills::default(),
            pool: pipeline.pool,
            stills: [empty; STILLS],
        };
        let built = (|| -> RendererResult<()> {
            for still in &mut made.stills {
                let layouts = [pipeline.set_layout];
                unsafe {
                    still.create(device, memory_properties, extent)?;
                    still.set = device.allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default().descriptor_pool(pipeline.pool).set_layouts(&layouts))?[0];
                    let image = [vk::DescriptorImageInfo::default()
                        .sampler(pipeline.sampler)
                        .image_view(still.view)
                        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                    device.update_descriptor_sets(&[vk::WriteDescriptorSet::default()
                        .dst_set(still.set)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&image)], &[]);
                }
            }
            Ok(())
        })();
        match built {
            Ok(()) => Ok(made),
            Err(error) => {
                unsafe { made.destroy(device) };
                Err(error)
            }
        }
    }

    pub unsafe fn destroy(&self, device: &Device) {
        for still in &self.stills {
            if still.set != vk::DescriptorSet::null() {
                let _ = device.free_descriptor_sets(self.pool, &[still.set]);
            }
            device.destroy_image_view(still.view, None);
            device.destroy_image(still.image, None);
            device.free_memory(still.memory, None);
        }
    }

    pub fn view(&self, index: usize) -> vk::ImageView {
        self.stills[index].view
    }

    /// Opens a still for the camera stage; `keep` leaves what is not drawn
    /// this time as it was. Returns whether the attachment may be loaded.
    pub unsafe fn record_begin(&self, device: &Device, command_buffer: vk::CommandBuffer, index: usize, keep: bool) -> bool {
        let keep = keep && self.held.0[index].written;
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(if keep { vk::AccessFlags::SHADER_READ } else { vk::AccessFlags::empty() })
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::COLOR_ATTACHMENT_READ)
            .old_layout(if keep { vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL } else { vk::ImageLayout::UNDEFINED })
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.stills[index].image)
            .subresource_range(COLOR);
        // Frames that still read this image were submitted before: wait for
        // their fragment shaders.
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
        keep
    }

    pub unsafe fn record_end(&self, device: &Device, command_buffer: vk::CommandBuffer, index: usize) {
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .image(self.stills[index].image)
            .subresource_range(COLOR);
        device.cmd_pipeline_barrier(command_buffer, vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::FRAGMENT_SHADER, vk::DependencyFlags::empty(), &[], &[], &[barrier]);
    }

    /// Draws what `shown` sees into the open rendering, only inside
    /// `scissors`.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn record_between(&self, device: &Device, command_buffer: vk::CommandBuffer, pipeline: &BetweenPipeline,
        shown: &Shot, around: &Around, viewport: LogicalRect, finish: Finish, seed: f32, scissors: &[vk::Rect2D]) {
        let [Some(a), Some(b), Some(c)] = around.stills.map(|i| self.held.0[i].shot) else { return };
        let frame = BetweenFrame::new(shown, [&a, &b, &c], around.share, viewport, self.extent, finish, seed);
        device.cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.pipeline);
        device.cmd_bind_descriptor_sets(command_buffer, vk::PipelineBindPoint::GRAPHICS, pipeline.layout, 0,
            &around.stills.map(|i| self.stills[i].set), &[]);
        device.cmd_push_constants(command_buffer, pipeline.layout, vk::ShaderStageFlags::FRAGMENT, 0,
            std::slice::from_raw_parts((&frame as *const BetweenFrame).cast::<u8>(), size_of::<BetweenFrame>()));
        device.cmd_set_viewport(command_buffer, 0, &[vk::Viewport {
            x: 0.0, y: 0.0, width: self.extent.width as f32, height: self.extent.height as f32, min_depth: 0.0, max_depth: 1.0,
        }]);
        for scissor in scissors {
            device.cmd_set_scissor(command_buffer, 0, &[*scissor]);
            device.cmd_draw(command_buffer, 3, 1, 0, 0);
        }
    }
}

const COLOR: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

impl Still {
    unsafe fn create(&mut self, device: &Device, memory_properties: vk::PhysicalDeviceMemoryProperties, extent: vk::Extent2D) -> RendererResult<()> {
        self.image = device.create_image(
            &vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(STILL_FORMAT)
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
        let requirements = device.get_image_memory_requirements(self.image);
        let index = find_memory_type(memory_properties, requirements.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        self.memory = device.allocate_memory(
            &vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index), None)?;
        device.bind_image_memory(self.image, self.memory, 0)?;
        self.view = device.create_image_view(
            &vk::ImageViewCreateInfo::default()
                .image(self.image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(STILL_FORMAT)
                .subresource_range(COLOR),
            None,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::SCENE_EARTH_RADIUS;

    const EXTENT: vk::Extent2D = vk::Extent2D { width: 3440, height: 1440 };
    const VIEWPORT: LogicalRect = LogicalRect { x: 1080.0, y: 807.0, width: 3440.0, height: 1440.0 };
    const FINISH: Finish = Finish { encoded: true, step: 0.0, grain: 0.0 };

    fn unit(v: [f64; 3]) -> [f64; 3] {
        let length = dot(v, v).sqrt().max(1.0e-12);
        v.map(|c| c / length)
    }

    /// A camera 420 km up looking `down` degrees under level, `along`
    /// kilometres into a flight along +y over the equator.
    fn flown(at: f64, along: f64, down: f64) -> Shot {
        let radius = f64::from(SCENE_EARTH_RADIUS) * (1.0 + 420.0 / 6378.137);
        let turn = along / (6378.137 + 420.0);
        let out = [turn.cos(), turn.sin(), 0.0];
        let ahead = [-turn.sin(), turn.cos(), 0.0];
        let (sine, cosine) = down.to_radians().sin_cos();
        let forward = [0, 1, 2].map(|c| ahead[c] * cosine - out[c] * sine);
        let up = [0, 1, 2].map(|c| out[c] * cosine + ahead[c] * sine);
        Shot {
            at,
            position: out.map(|c| c * radius),
            forward,
            right: [0.0, 0.0, 1.0],
            up,
            tan_half_fov: [1.06, 0.95],
            focus: [2800.0, 1540.0],
            canvas: [4520.0, 2560.0],
            aside: [0.0; 2],
        }
    }

    /// A frame made of one still alone.
    fn moved(shown: &Shot, still: &Shot) -> BetweenFrame {
        BetweenFrame::new(shown, [still; 3], [0.0, 1.0, 0.0], VIEWPORT, EXTENT, FINISH, 0.0)
    }

    /// The shader's own sums, for one pixel: where still `to` drew it.
    fn placed(frame: &BetweenFrame, pixel: [f64; 2]) -> [f64; 2] {
        let wide = |v: [f32; 4]| v.map(f64::from);
        let rays = wide(frame.rays);
        let direction = unit([rays[0] + pixel[0] * rays[2], rays[1] + pixel[1] * rays[3], 1.0]);
        let centre = wide(frame.centre);
        let shell = wide(frame.shell);
        let along = dot([centre[0], centre[1], centre[2]], direction);
        let hit = along * along - centre[3];
        let nearness = if along <= 0.0 {
            0.0
        } else if hit > 0.0 {
            (along + hit.sqrt()) / centre[3]
        } else {
            let height = (shell[0] * shell[0] - hit).max(0.0).sqrt() - shell[0];
            let t = ((height - shell[1]) / (shell[2] - shell[1])).clamp(0.0, 1.0);
            (1.0 - t * t * (3.0 - 2.0 * t)) / along
        };
        let row = |r: [f32; 4]| {
            let r = wide(r);
            r[0] * direction[0] + r[1] * direction[1] + r[2] * direction[2] + r[3] * nearness
        };
        let [x, y, z] = frame.to_still[1].map(row);
        [x / z, y / z]
    }

    /// Where a camera draws a point of the scene.
    fn drawn(shot: &Shot, point: [f64; 3]) -> [f64; 2] {
        let offset = [0, 1, 2].map(|c| point[c] - shot.position[c]);
        let depth = dot(offset, shot.forward);
        let image = shot.image(VIEWPORT, EXTENT);
        [image[0] + dot(offset, shot.right) / depth * image[2], image[1] + dot(offset, shot.up) / depth * image[3]]
    }

    #[test]
    fn a_still_shown_at_its_own_moment_is_itself() {
        let shot = flown(0.0, 0.0, 25.0);
        let frame = moved(&shot, &shot);
        for pixel in [[0.5, 0.5], [1720.0, 720.0], [3439.5, 1439.5], [12.5, 1300.5], [2000.5, 3.5]] {
            let p = placed(&frame, pixel);
            assert!((p[0] - pixel[0]).abs() < 2.0e-3 && (p[1] - pixel[1]).abs() < 2.0e-3, "{pixel:?} moved to {p:?}");
        }
    }

    #[test]
    fn a_still_sampled_aside_is_read_aside() {
        // Its pixel (x, y) looks where pixel (x + 0.3, y - 0.2) of the output
        // does, so what the frame wants at (x, y) it has at (x - 0.3, y + 0.2).
        let shot = flown(0.0, 0.0, 25.0);
        let still = Shot { aside: [0.3, -0.2], ..shot };
        let frame = moved(&shot, &still);
        for pixel in [[0.5, 0.5], [1720.0, 720.0], [3439.5, 1439.5]] {
            let p = placed(&frame, pixel);
            assert!((p[0] - pixel[0] + 0.3).abs() < 2.0e-3 && (p[1] - pixel[1] - 0.2).abs() < 2.0e-3, "{pixel:?} read at {p:?}");
        }
        // The rectangle the scene is drawn for moves the same way.
        let rect = still.viewport(VIEWPORT, EXTENT);
        let (from, of) = (still.rays(rect, EXTENT), shot.rays(VIEWPORT, EXTENT));
        assert!((from[0] - (of[0] + 0.3 * of[2])).abs() < 1.0e-6 && (from[1] - (of[1] - 0.2 * of[3])).abs() < 1.0e-6);
    }

    #[test]
    fn neighbouring_stills_sample_different_places() {
        for n in [0_u32, 7, 4000, 65_534, u32::MAX - 2] {
            let [a, b, c] = [n, n + 1, n + 2].map(aside);
            assert!([a, b, c].iter().flatten().all(|s| (-0.5..0.5).contains(s)));
            for (p, q) in [(a, b), (b, c), (a, c)] {
                // Around the pixel, which repeats.
                let apart = |i: usize| { let d = (p[i] - q[i]).abs(); d.min(1.0 - d) };
                assert!(apart(0).hypot(apart(1)) > 0.4, "{n}: {p:?} and {q:?}");
            }
        }
    }

    #[test]
    fn ground_lands_where_the_still_drew_it() {
        // A still 1.15 km (150 ms) back along the track.
        let still = flown(0.0, 0.0, 25.0);
        let shown = flown(0.15, 1.15, 25.0);
        let frame = moved(&shown, &still);
        let mut largest = 0.0_f64;
        for height_km in [0.0, 4.0, 12.0] {
            let radius = f64::from(SCENE_EARTH_RADIUS) + height_km * KM;
            for (ahead_km, side_km) in [(200.0, 0.0), (500.0, -300.0), (900.0, 400.0), (1500.0, 100.0)] {
                let (turn, lean) = (ahead_km / 6378.137_f64, side_km / 6378.137_f64);
                let point = [turn.cos() * lean.cos(), turn.sin() * lean.cos(), lean.sin()].map(|c| c * radius);
                let now = drawn(&shown, point);
                let then = drawn(&still, point);
                let p = placed(&frame, now);
                let off = (p[0] - then[0]).hypot(p[1] - then[1]);
                largest = largest.max((then[0] - now[0]).hypot(then[1] - now[1]));
                // The middle sphere is exact; sea level and 12 km cloud tops
                // are off by their share of the distance.
                assert!(off < if height_km == 4.0 { 0.01 } else { 0.35 }, "{height_km} km, {ahead_km} km ahead: {off} px");
            }
        }
        assert!(largest > 3.0, "the test must move the picture, not {largest} px");
    }

    #[test]
    fn the_limb_stays_and_the_sky_only_turns() {
        let still = flown(0.0, 0.0, 12.0);
        let shown = flown(0.15, 1.15, 12.0);
        let frame = moved(&shown, &still);
        // Follow one pixel column from the ground up through the limb into
        // the sky: no jump anywhere, least of all at the limb.
        let mut last: Option<[f64; 2]> = None;
        for row in (0..1440).rev() {
            let pixel = [1700.5, f64::from(row) + 0.5];
            let p = placed(&frame, pixel);
            let moved = [p[0] - pixel[0], p[1] - pixel[1]];
            assert!(moved[0].is_finite() && moved[1].is_finite());
            if let Some(last) = last {
                assert!((moved[0] - last[0]).abs() < 0.08 && (moved[1] - last[1]).abs() < 0.08, "row {row}: {last:?} then {moved:?}");
            }
            last = Some(moved);
        }
        // Up in the sky a star has moved by the camera's turn alone.
        let star = unit([-0.10, 1.0, 0.0]);
        let far = star.map(|c| c * 1.0e7);
        let (now, then) = (drawn(&shown, far), drawn(&still, far));
        assert!(now[1] > -2000.0 && now[1] < 700.0, "the star should be over the limb: {now:?}");
        let p = placed(&frame, now);
        assert!((p[0] - then[0]).hypot(p[1] - then[1]) < 0.02, "star {then:?} looked up at {p:?}");
    }

    fn stills(times: &[Option<f64>; STILLS]) -> HeldStills {
        HeldStills(times.map(|at| HeldStill {
            shot: at.map(|at| flown(at, at * 7.66, 25.0)),
            whole: true,
            written: at.is_some(),
        }))
    }

    /// What each of the held stills weighs at a moment.
    fn weights(held: &HeldStills, at: f64) -> [f64; STILLS] {
        let around = held.around(at, 0.1).unwrap();
        let mut weights = [0.0; STILLS];
        (0..3).for_each(|i| weights[around.stills[i]] += around.share[i]);
        weights
    }

    #[test]
    fn a_moment_is_made_of_the_stills_around_it() {
        // (Slots in no order; the steps between them need not be even.)
        let held = stills(&[Some(2.0), Some(1.0), Some(1.5), Some(2.4)]);
        assert_eq!(weights(&held, 1.5), [0.125, 0.125, 0.75, 0.0]);
        let halfway = weights(&held, 1.75);
        assert!((halfway[2] - 0.5).abs() < 1.0e-9 && (halfway[0] - 0.5).abs() < 1.0e-9);
        // Before the first and well past the last: a new still is needed.
        assert!(held.around(0.9, 0.1).is_none());
        assert!(held.around(2.45, 0.0).is_none());
        // Past the last one: soon it alone.
        assert_eq!(weights(&held, 2.49)[1..3], [0.0, 0.0]);
        assert_eq!(held.around(2.7, 0.5).unwrap().share, [0.0, 1.0, 0.0]);
        assert_eq!(held.span(), Some((1.0, 2.4)));
    }

    #[test]
    fn no_still_comes_or_goes_with_a_step() {
        let held = stills(&[Some(2.0), Some(1.0), Some(1.5), Some(2.4)]);
        let mut last = weights(&held, 1.0);
        for step in 1..=1400 {
            let now = weights(&held, 1.0 + f64::from(step) * 1.0e-3);
            assert!((now.iter().sum::<f64>() - 1.0).abs() < 1.0e-9 && now.iter().all(|w| *w >= 0.0));
            let jump = (0..STILLS).map(|i| (now[i] - last[i]).abs()).fold(0.0, f64::max);
            assert!(jump < 4.0e-3, "{jump} at step {step}: {last:?} then {now:?}");
            last = now;
        }
    }

    #[test]
    fn a_new_still_never_takes_one_in_use() {
        let held = stills(&[Some(2.0), Some(1.0), Some(1.5), Some(2.5)]);
        // Around 1.5 the first three are in use and the last one waits.
        assert!(!held.has_room(1.4) && !held.has_room(1.7));
        // Halfway from 1.5 to 2.0 the first is spent: it is drawn over.
        assert!(held.has_room(1.76));
        assert_eq!(held.next(), 1);
        let fresh = stills(&[None; STILLS]);
        assert!(fresh.has_room(0.0) && fresh.around(0.0, 1.0).is_none() && fresh.span().is_none());
        let started = stills(&[Some(1.0), None, None, None]);
        assert!(started.has_room(1.0));
        assert_eq!(started.next(), 1);
        // Late: only the last still is in use, however old it is.
        assert!(held.has_room(9.0));
        assert_eq!(held.next(), 1);
    }
}
