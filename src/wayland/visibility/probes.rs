//! The probes' surfaces: small windows into what the compositor shows.

use std::{
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

use serde_json::Value;
use wayland_client::{
    protocol::{
        wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_shm::{self, WlShm},
        wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
    },
    Dispatch, QueueHandle,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation, wp_presentation_feedback::WpPresentationFeedback,
};


use super::*;
use crate::wayland::hypr_ipc::request;

pub(super) type ProbeSurfaces = (WlSurface, WlSubsurface);

/// What the compositor offers that probes need.
#[derive(Default)]
pub(in crate::wayland) struct Globals {
    pub presentation: Option<WpPresentation>,
    pub subcompositor: Option<WlSubcompositor>,
    pub shm: Option<WlShm>,
    buffer: Option<WlBuffer>,
}

impl Globals {
    pub(super) fn complete(&self) -> bool {
        self.presentation.is_some() && self.subcompositor.is_some() && self.shm.is_some()
    }
}

/// The output facts a poll needs (no borrow of the app).
pub(in crate::wayland) struct OutputFacts<'a> {
    pub id: u32,
    pub name: &'a str,
    pub origin: (i32, i32),
    pub size: (i32, i32),
    pub surface: &'a WlSurface,
}

impl Probe {
    pub(super) fn destroy(self) {
        if let Some((surface, subsurface)) = self.handles {
            subsurface.destroy();
            surface.destroy();
        }
    }
}

impl Visibility {
    /// Reads the window list when due and moves the probes to match.
    /// Returns the time until this wants to run again.
    pub(in crate::wayland) fn tick<D>(&mut self, now: Instant, outputs: &[OutputFacts], compositor: Option<&WlCompositor>, qh: &QueueHandle<D>) -> Duration
    where
        D: Dispatch<WlSurface, ()> + Dispatch<WlSubsurface, ()> + Dispatch<WlBuffer, ()>
            + Dispatch<wayland_client::protocol::wl_shm_pool::WlShmPool, ()>
            + Dispatch<wayland_client::protocol::wl_region::WlRegion, ()>
            + Dispatch<WpPresentationFeedback, ProbeToken> + 'static,
    {
        let (true, Some(compositor)) = (self.active(), compositor) else {
            return POLL_EVERY;
        };
        self.watches.retain(|id, watch| {
            let keep = outputs.iter().any(|output| output.id == *id);
            if !keep {
                watch.covers.drain(..).for_each(|cover| cover.probes.into_iter().for_each(Probe::destroy));
            }
            keep
        });
        if now >= self.next_poll {
            let socket = self.socket.clone().expect("active");
            if self.polls % 16 == 0 {
                if let Some(rounding) = request(&socket, "j/getoption decoration:rounding")
                    .and_then(|value| value.get("int").and_then(Value::as_i64)) {
                    self.rounding = rounding.clamp(0, 64) as i32;
                }
            }
            self.polls = self.polls.wrapping_add(1);
            let listed = request(&socket, "j/monitors").zip(request(&socket, "j/clients"));
            let mut changed = false;
            // No answer: keep what is known; the probes still report any change.
            for output in outputs.iter().filter(|_| listed.is_some()) {
                let Some((monitors, clients)) = &listed else { break };
                let windows = windows_on(monitors, clients, output.name, output.origin, output.size, self.rounding);
                let debug = self.debug.then(|| format!("{windows:?}"));
                let adopted = self.adopt(now, output, windows, compositor, qh);
                if let (true, Some(windows)) = (adopted, debug) {
                    eprintln!("earth-native: visibility {} windows {windows}", output.name);
                }
                changed |= adopted;
            }
            self.next_poll = now + if changed { POLL_AFTER_CHANGE } else { POLL_EVERY };
        }
        self.ask(now, qh);
        self.next_wake(now)
    }

    /// Makes an output's covers match the listed windows. True if they changed.
    fn adopt<D>(&mut self, now: Instant, output: &OutputFacts, windows: Vec<Window>, compositor: &WlCompositor, qh: &QueueHandle<D>) -> bool
    where
        D: Dispatch<WlSurface, ()> + Dispatch<WlSubsurface, ()> + Dispatch<WlBuffer, ()>
            + Dispatch<wayland_client::protocol::wl_shm_pool::WlShmPool, ()>
            + Dispatch<wayland_client::protocol::wl_region::WlRegion, ()> + 'static,
    {
        let Some(buffer) = self.probe_buffer(qh) else {
            return false;
        };
        let subcompositor = self.globals.subcompositor.clone().expect("active");
        let watch = self.watches.entry(output.id).or_insert_with(|| Watch {
            size: output.size,
            covers: Vec::new(),
            bare: 1.0,
            changed: now,
            refresh_due: now + REFRESH,
            frames: 0,
            last_view: OutputView::Full,
            last_steady: OutputView::Full,
        });
        let mut changed = watch.size != output.size;
        watch.size = output.size;
        let mut kept = Vec::with_capacity(windows.len());
        let mut old: Vec<Cover> = std::mem::take(&mut watch.covers);
        for window in windows {
            match old.iter().position(|cover| cover.address == window.address && cover.rect == window.rect) {
                Some(index) => {
                    let mut cover = old.swap_remove(index);
                    cover.fullscreen = window.fullscreen;
                    kept.push(cover);
                }
                None => {
                    changed = true;
                    let probes = probe_points(window.rect).into_iter().map(|(x, y)| {
                        let surface = compositor.create_surface(qh, ());
                        let subsurface = subcompositor.get_subsurface(&surface, output.surface, qh, ());
                        subsurface.set_position(x, y);
                        subsurface.set_desync();
                        let nothing = compositor.create_region(qh, ());
                        surface.set_input_region(Some(&nothing));
                        nothing.destroy();
                        surface.attach(Some(&buffer), 0, 0);
                        surface.commit();
                        let id = self.next_probe;
                        self.next_probe += 1;
                        Probe { id, handles: Some((surface, subsurface)), asked: None, asked_at_frame: 0, answered: None, covered: None }
                    }).collect();
                    kept.push(Cover { address: window.address, rect: window.rect, fullscreen: window.fullscreen, probes });
                }
            }
        }
        // Windows that left or moved: their probes go.
        changed |= !old.is_empty();
        old.into_iter().for_each(|cover| cover.probes.into_iter().for_each(Probe::destroy));
        watch.covers = kept;
        if changed {
            let (width, height) = watch.size;
            let windows: Vec<Rect> = watch.covers.iter().map(|cover| cover.rect).collect();
            watch.bare = share(&uncovered(width, height, &windows), width, height) as f32;
            watch.changed = now;
            // Subsurface positions and removals apply with the parent's state.
            output.surface.commit();
        }
        changed
    }

    /// Sends a feedback request for every probe that has none out.
    fn ask<D>(&mut self, now: Instant, qh: &QueueHandle<D>)
    where
        D: Dispatch<WpPresentationFeedback, ProbeToken> + 'static,
    {
        let Some(presentation) = self.globals.presentation.as_ref() else {
            return;
        };
        for (output_id, watch) in &mut self.watches {
            let frames = watch.frames;
            for cover in &mut watch.covers {
                let own_frame = self.globals.buffer.as_ref().filter(|_| !cover.fullscreen);
                for probe in &mut cover.probes {
                    if probe.asked.is_some() || probe.answered.is_some_and(|at| now.duration_since(at) < REARM) {
                        continue;
                    }
                    let Some((surface, _)) = probe.handles.as_ref() else {
                        continue;
                    };
                    presentation.feedback(surface, qh, ProbeToken { output_id: *output_id, probe: probe.id });
                    if let Some(buffer) = own_frame {
                        surface.attach(Some(buffer), 0, 0);
                        surface.damage(0, 0, 1, 1);
                    }
                    surface.commit();
                    probe.asked = Some(now);
                    probe.asked_at_frame = frames;
                }
            }
        }
    }

    /// One transparent pixel, shared by every probe.
    fn probe_buffer<D>(&mut self, qh: &QueueHandle<D>) -> Option<WlBuffer>
    where
        D: Dispatch<WlBuffer, ()> + Dispatch<wayland_client::protocol::wl_shm_pool::WlShmPool, ()> + 'static,
    {
        if self.globals.buffer.is_none() {
            let shm = self.globals.shm.as_ref()?;
            // SAFETY: memfd_create returns a new descriptor this code owns.
            let fd = unsafe { libc::memfd_create(c"earth-native-probe".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return None;
            }
            // SAFETY: `fd` is valid and owned by nothing else.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: plain syscalls on an owned descriptor.
            if unsafe { libc::ftruncate(fd.as_raw_fd(), 4) } != 0 {
                return None;
            }
            let pool = shm.create_pool(fd.as_fd(), 4, qh, ());
            self.globals.buffer = Some(pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, qh, ()));
            pool.destroy();
        }
        self.globals.buffer.clone()
    }
}
