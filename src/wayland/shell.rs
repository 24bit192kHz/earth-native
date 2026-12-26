//! The Wayland frontend: one wlr-layer-shell background surface per output,
//! and what the compositor says about outputs, power, frames and input.
//! Rendering, camera, astronomy and IPC are the shared `NativeApp` paths.

use std::time::{Duration, Instant};

use ash::vk;
use wayland_client::{
    delegate_noop,
    protocol::{
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{self, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, ZwlrLayerSurfaceV1},
};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self, ZwlrOutputPowerV1},
};


use super::{hypr_ipc, orbit_delta_from_surface_motion, smooth, visibility, LayerState, NativeApp, OutputState, PointerState};
use crate::{
    camera::{OutputTransform, PixelSize, Vec2},
    vulkan::LogicalRect,
};

#[derive(Clone, Copy, Debug)]
pub struct OutputToken {
    global_name: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct SurfaceToken {
    output_id: u32,
}

impl NativeApp {
    /// Reads the compositor's window list when due and re-arms the probes;
    /// the time until it wants to run again (its own timer in main.rs).
    pub fn visibility_tick(&mut self) -> Duration {
        let (Some(qh), false) = (self.queue_handle.clone(), self.renderer.all_outputs_suspended()) else {
            return Duration::from_secs(1);
        };
        let facts: Vec<visibility::OutputFacts> = self.layers.iter().filter_map(|(id, layer)| {
            let output = self.outputs.get(id)?;
            let rect = output.logical_rect()?;
            // The probes hang off a mapped wallpaper.
            (layer.configured_width > 0).then_some(visibility::OutputFacts {
                id: *id,
                name: output.name.as_deref()?,
                origin: (rect.origin.x.round() as i32, rect.origin.y.round() as i32),
                size: (layer.configured_width as i32, layer.configured_height as i32),
                surface: &layer.surface,
            })
        }).collect();
        let wait = self.visibility.tick(Instant::now(), &facts, self.compositor.as_ref(), &qh);
        if std::mem::take(&mut self.visibility.wake) {
            self.uncovered = true;
            self.render_wake = true;
        }
        wait
    }

    pub(super) fn apply_layer_input(&mut self, output_id: u32, enabled: bool) {
        let (Some(compositor), Some(queue_handle)) = (self.compositor.as_ref(), self.queue_handle.as_ref()) else {
            return;
        };
        let Some(layer) = self.layers.get(&output_id) else {
            return;
        };
        let region = compositor.create_region(queue_handle, ());
        if enabled {
            let width = layer.configured_width.min(i32::MAX as u32) as i32;
            let height = layer.configured_height.min(i32::MAX as u32) as i32;
            if width > 0 && height > 0 {
                region.add(0, 0, width, height);
            }
            layer
                .layer_surface
                .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand);
        } else {
            layer
                .layer_surface
                .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        }
        layer.surface.set_input_region(Some(&region));
        region.destroy();
        layer.surface.commit();
    }

    /// See `layer_fade`: moving a layer away and back makes Hyprland show it.
    pub(super) fn restore_stranded_layers(&mut self, now: Instant) {
        let stranded = self.layer_fade.stranded_outputs(now);
        if self.layer_fade.take_panel_stranded() {
            // The panel maps its surface afresh when this count changes.
            self.panel_remap = self.panel_remap.wrapping_add(1);
            eprintln!("earth-native: the control panel's layer is stranded at alpha 0; asking it to map afresh");
        }
        for name in stranded {
            let layer = self
                .outputs
                .iter()
                .find(|(_, output)| output.name.as_deref() == Some(name.as_str()))
                .and_then(|(output_id, _)| self.layers.get(output_id));
            let Some(layer) = layer.filter(|layer| layer.layer_surface.version() >= 2) else {
                continue;
            };
            layer.layer_surface.set_layer(zwlr_layer_shell_v1::Layer::Bottom);
            layer.surface.commit();
            layer.layer_surface.set_layer(zwlr_layer_shell_v1::Layer::Background);
            layer.surface.commit();
        }
    }

    fn try_create_layer_surface(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        if self.layers.contains_key(&output_id) {
            return;
        }
        let (Some(compositor), Some(layer_shell), Some(output)) = (
            self.compositor.as_ref(),
            self.layer_shell.as_ref(),
            self.outputs
                .get(&output_id)
                .and_then(|state| state.output.as_ref()),
        ) else {
            return;
        };
        let surface = compositor.create_surface(qh, ());
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            Some(output),
            zwlr_layer_shell_v1::Layer::Background,
            "earth-native".to_owned(),
            qh,
            SurfaceToken { output_id },
        );
        layer_surface.set_size(0, 0);
        layer_surface.set_anchor(
            zwlr_layer_surface_v1::Anchor::Top
                | zwlr_layer_surface_v1::Anchor::Bottom
                | zwlr_layer_surface_v1::Anchor::Left
                | zwlr_layer_surface_v1::Anchor::Right,
        );
        layer_surface.set_exclusive_zone(-1);
        layer_surface
            .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
        let empty_region = compositor.create_region(qh, ());
        surface.set_input_region(Some(&empty_region));
        empty_region.destroy();
        surface.commit();
        self.layers.insert(
            output_id,
            LayerState {
                surface,
                layer_surface,
                configured_width: 0,
                configured_height: 0,
            },
        );
    }

    fn attach_xdg_output(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        let Some(manager) = self.xdg_output_manager.as_ref() else {
            return;
        };
        let Some(output) = self.outputs.get_mut(&output_id) else {
            return;
        };
        if output.xdg_output.is_some() {
            return;
        }
        let Some(wl_output) = output.output.as_ref() else {
            return;
        };
        output.xdg_output = Some(manager.get_xdg_output(
            wl_output,
            qh,
            OutputToken {
                global_name: output_id,
            },
        ));
    }

    fn create_pending_surfaces(&mut self, qh: &QueueHandle<Self>) {
        let output_ids: Vec<_> = self.outputs.keys().copied().collect();
        for output_id in output_ids {
            self.try_create_layer_surface(output_id, qh);
        }
    }

    fn attach_pending_xdg_outputs(&mut self, qh: &QueueHandle<Self>) {
        let output_ids: Vec<_> = self.outputs.keys().copied().collect();
        for output_id in output_ids {
            self.attach_xdg_output(output_id, qh);
        }
    }

    fn attach_output_power(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        if self.output_powers.contains_key(&output_id) {
            return;
        }
        if let (Some(manager), Some(output)) = (
            self.output_power_manager.as_ref(),
            self.outputs.get(&output_id).and_then(|state| state.output.as_ref()),
        ) {
            self.output_powers.insert(output_id, manager.get_output_power(
                output, qh, OutputToken { global_name: output_id },
            ));
        }
    }

    fn configure_layer_surface(&mut self, output_id: u32, serial: u32, width: u32, height: u32) {
        self.colour_depths = hypr_ipc::colour_depths();
        let Some(layer) = self.layers.get_mut(&output_id) else {
            return;
        };
        layer.layer_surface.ack_configure(serial);
        layer.configured_width = width;
        layer.configured_height = height;
        let scale = self
            .outputs
            .get(&output_id)
            .map(OutputState::scale_factor)
            .unwrap_or(1);
        layer.surface.set_buffer_scale(scale);
        // No wl_surface.set_buffer_transform: the layer-shell configure size is
        // already in the output's logical (post-rotation) space and the
        // compositor rotates the composited frame itself at scanout. Declaring
        // a buffer transform on top double-rotates the surface, so a portrait
        // output clips the buffer to a square intersection and the per-frame
        // mismatch work stalls the compositor (slow swapchain acquires).
        let viewport = self
            .outputs
            .get(&output_id)
            .and_then(OutputState::logical_rect)
            .map(|rect| LogicalRect {
                x: rect.origin.x,
                y: rect.origin.y,
                width: rect.size.x,
                height: rect.size.y,
            })
            .unwrap_or(LogicalRect {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
            });
        let extent = vk::Extent2D {
            width: width.saturating_mul(scale as u32),
            height: height.saturating_mul(scale as u32),
        };
        let output_name = self
            .outputs
            .get(&output_id)
            .and_then(|output| output.name.clone())
            .unwrap_or_else(|| format!("output-{output_id}"));
        let Some(display) = self.display.as_ref() else {
            return;
        };
        let source = crate::vulkan::SurfaceSource::Wayland {
            display: display.id().as_ptr().cast::<vk::wl_display>(),
            surface: layer.surface.id().as_ptr().cast::<vk::wl_surface>(),
        };
        // A 10-bit desktop gets 10-bit frames (the first output made settles
        // the format for all of them).
        let depth = |name: &str| self.colour_depths.iter().find(|(monitor, _)| monitor == name).map_or(8, |(_, bits)| *bits);
        self.renderer.set_deep_colour(self.colour_depths.iter().any(|(_, bits)| *bits >= 10));
        if let Err(error) = unsafe {
            self.renderer.configure_output(output_id, source, extent, viewport, &output_name)
        } {
            eprintln!("earth-native: Vulkan output {output_id} configuration failed: {error}");
        }
        self.renderer.set_output_depth(output_id, depth(&output_name));
        self.layout_dirty = true;
        if self.controlled_output == Some(output_id) {
            self.apply_input_region(output_id, true);
        }
    }

    fn pointer_output_for_surface(&self, surface: &WlSurface) -> Option<u32> {
        self.layers.iter().find_map(|(output_id, layer)| {
            (layer.surface.id() == surface.id()).then_some(*output_id)
        })
    }
}

impl Dispatch<WlRegistry, ()> for NativeApp {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                    state.create_pending_surfaces(qh);
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(5), qh, ()));
                    state.create_pending_surfaces(qh);
                }
                // The three the visibility probes need (visibility.rs).
                "wp_presentation" => {
                    state.visibility.globals.presentation = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_subcompositor" => {
                    state.visibility.globals.subcompositor = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_shm" => {
                    state.visibility.globals.shm = Some(registry.bind(name, 1, qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    state.xdg_output_manager = Some(registry.bind(name, version.min(3), qh, ()));
                    state.attach_pending_xdg_outputs(qh);
                }
                "zwlr_output_power_manager_v1" => {
                    state.output_power_manager = Some(registry.bind(name, 1, qh, ()));
                    let ids: Vec<_> = state.outputs.keys().copied().collect();
                    for id in ids {
                        state.attach_output_power(id, qh);
                    }
                }
                "wl_output" => {
                    let output = registry.bind::<WlOutput, _, _>(
                        name,
                        version.min(4),
                        qh,
                        OutputToken { global_name: name },
                    );
                    state.outputs.insert(
                        name,
                        OutputState {
                            output: Some(output),
                            scale: 1,
                            ..OutputState::default()
                        },
                    );
                    state.attach_xdg_output(name, qh);
                    state.attach_output_power(name, qh);
                    state.try_create_layer_surface(name, qh);
                }
                "wl_seat" => {
                    registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ());
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(power) = state.output_powers.remove(&name) {
                    power.destroy();
                }
                state.renderer.destroy_output(name);
                state.visibility.remove_output(name);
                state.smooth.remove_output(name);
                if let Some(layer) = state.layers.remove(&name) {
                    layer.layer_surface.destroy();
                    layer.surface.destroy();
                }
                if let Some(output) = state.outputs.remove(&name) {
                    if let Some(xdg_output) = output.xdg_output {
                        xdg_output.destroy();
                    }
                    // wl_output.release exists from version 3; older
                    // compositors keep the proxy until disconnect.
                    if let Some(wl_output) = output.output.filter(|wl_output| wl_output.version() >= 3) {
                        wl_output.release();
                    }
                }
                if state.controlled_output == Some(name) {
                    state.release_control();
                }
                state.layout_dirty = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, OutputToken> for NativeApp {
    fn event(
        state: &mut Self,
        power: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        token: &OutputToken,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_power_v1::Event::Mode { mode } => {
                let suspended = matches!(mode, WEnum::Value(zwlr_output_power_v1::Mode::Off));
                let changed = state.renderer.set_output_suspended(token.global_name, suspended);
                if changed && !suspended {
                    state.renderer.snap_exposure();
                    state.dirty = true;
                }
            }
            zwlr_output_power_v1::Event::Failed => {
                // Unsupported or exclusively controlled outputs keep the
                // ordinary render policy. We never request a mode change.
                state.renderer.set_output_suspended(token.global_name, false);
                state.output_powers.remove(&token.global_name);
                power.destroy();
                state.dirty = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, OutputToken> for NativeApp {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        token: &OutputToken,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.get_mut(&token.global_name) else {
            return;
        };
        match event {
            wl_output::Event::Geometry { transform: WEnum::Value(transform), .. } => {
                output.transform = OutputTransform::from_wl_output(transform as u32)
                    .unwrap_or(OutputTransform::Normal);
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                if matches!(flags, WEnum::Value(value) if value.contains(wl_output::Mode::Current))
                {
                    output.mode = PixelSize::new(width.max(0) as u32, height.max(0) as u32);
                    output.refresh = (refresh > 0).then(|| 1000.0 / f64::from(refresh));
                }
            }
            wl_output::Event::Scale { factor } => output.scale = factor.max(1),
            wl_output::Event::Name { name } => output.name = Some(name),
            wl_output::Event::Done => {
                state.layout_dirty = true;
                state.try_create_layer_surface(token.global_name, qh);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for NativeApp {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: zxdg_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, OutputToken> for NativeApp {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        token: &OutputToken,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.get_mut(&token.global_name) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                output.logical_position = Some(Vec2::new(x as f32, y as f32));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                if width > 0 && height > 0 {
                    output.logical_size = Some(Vec2::new(width as f32, height as f32));
                }
            }
            zxdg_output_v1::Event::Name { name } => output.name = Some(name),
            zxdg_output_v1::Event::Done => state.layout_dirty = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for NativeApp {
    fn event(
        _: &mut Self,
        _: &ZwlrLayerShellV1,
        _: zwlr_layer_shell_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, SurfaceToken> for NativeApp {
    fn event(
        state: &mut Self,
        _: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        token: &SurfaceToken,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => state.configure_layer_surface(token.output_id, serial, width, height),
            zwlr_layer_surface_v1::Event::Closed => {
                state.renderer.destroy_output(token.output_id);
                if let Some(layer) = state.layers.remove(&token.output_id) {
                    layer.layer_surface.destroy();
                    layer.surface.destroy();
                }
                state.dirty = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for NativeApp {
    fn event(
        _: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
            if capabilities.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for NativeApp {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer.output_id = state.pointer_output_for_surface(&surface);
                state.pointer.last_position = Some((surface_x, surface_y));
            }
            wl_pointer::Event::Leave { .. } => state.pointer = PointerState::default(),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let previous = state.pointer.last_position.replace((surface_x, surface_y));
                if state.pointer.dragging && state.pointer.output_id == state.controlled_output {
                    if let Some((previous_x, previous_y)) = previous {
                        let (orbit_x, orbit_y) = orbit_delta_from_surface_motion(
                            surface_x - previous_x,
                            surface_y - previous_y,
                        );
                        if state.control_drag(orbit_x, orbit_y) {
                            state.mark_interactive();
                        }
                    }
                }
            }
            wl_pointer::Event::Button {
                button: 272,
                state: WEnum::Value(button_state),
                ..
            } => {
                state.pointer.dragging = button_state == wl_pointer::ButtonState::Pressed
                    && state.pointer.output_id == state.controlled_output;
                if state.pointer.dragging {
                    state.mark_interactive();
                }
            }
            // control_zoom changes state, so it stays out of a match guard.
            #[allow(clippy::collapsible_match)]
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                if state.pointer.output_id == state.controlled_output
                    && matches!(axis, WEnum::Value(wl_pointer::Axis::VerticalScroll))
                    && state.control_zoom(-(discrete as f32) * NativeApp::input_zoom_step(state.ctrl_held))
                {
                    state.mark_interactive();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for NativeApp {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Modifiers { mods_depressed, .. } = event {
            // Wayland modifier bit 2 is Control.
            state.ctrl_held = mods_depressed & (1 << 2) != 0;
            return;
        }
        let wl_keyboard::Event::Key {
            key,
            state: key_state,
            ..
        } = event
        else {
            return;
        };
        let WEnum::Value(key_state) = key_state else {
            return;
        };
        state.handle_evdev_key(key, key_state == wl_keyboard::KeyState::Pressed, state.ctrl_held);
    }
}

delegate_noop!(NativeApp: ignore WlCompositor);
delegate_noop!(NativeApp: ignore ZwlrOutputPowerManagerV1);
delegate_noop!(NativeApp: ignore WlSurface);
delegate_noop!(NativeApp: ignore WlRegion);
delegate_noop!(NativeApp: ignore WlShm);
delegate_noop!(NativeApp: ignore WlShmPool);
delegate_noop!(NativeApp: ignore wayland_client::protocol::wl_buffer::WlBuffer);
delegate_noop!(NativeApp: ignore WlSubcompositor);
delegate_noop!(NativeApp: ignore WlSubsurface);

impl Dispatch<WpPresentation, ()> for NativeApp {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.smooth.presented_on(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, visibility::ProbeToken> for NativeApp {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        token: &visibility::ProbeToken,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let presented = match event {
            wp_presentation_feedback::Event::Presented { .. } => true,
            wp_presentation_feedback::Event::Discarded => false,
            _ => return,
        };
        state.visibility.answer(*token, presented, Instant::now());
        if std::mem::take(&mut state.visibility.wake) {
            state.uncovered = true;
            state.render_wake = true;
        }
    }
}

impl Dispatch<WpPresentationFeedback, smooth::FrameToken> for NativeApp {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        token: &smooth::FrameToken,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, refresh, .. } => {
                let seconds = u64::from(tv_sec_hi) << 32 | u64::from(tv_sec_lo);
                state.smooth.frame_appeared(*token, seconds, tv_nsec, refresh);
            }
            wp_presentation_feedback::Event::Discarded => state.smooth.frame_lost(*token),
            _ => {}
        }
    }
}
