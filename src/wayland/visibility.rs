//! Draw only what can be seen.
//!
//! A wallpaper is mostly covered while its owner works: tiled windows leave
//! a bar strip and some gaps, a fullscreen window leaves nothing. The
//! compositor still composes the background layer's frames, so the renderer
//! cannot tell from frame callbacks. This module works out, per output, the
//! part opaque windows cover, and the frame then redraws only the rest.
//!
//! Two sources, both needed:
//! - Hyprland's window list gives exact rectangles, but not whether a window
//!   is opaque (an opacity rule, a translucent terminal).
//! - The compositor's own answer for a point: a 1x1 transparent subsurface
//!   of the wallpaper asks for presentation feedback, and Hyprland reports
//!   `discarded` when opaque content covers it, `presented` when it would
//!   show. Five such probes sit just inside each window's rectangle. A
//!   window counts as cover only while all five are discarded, and a probe
//!   that turns `presented` (window moved, closed, faded, workspace switched,
//!   screen locked with the wallpaper showing through) uncovers the output in
//!   the same compositor frame.
//!
//! A probe asks again by damaging its own pixel. Without that the question
//! went out with whatever frame the compositor drew next, and if that frame
//! only touched another corner of the screen (a cursor blinking in a
//! terminal), Hyprland had nothing to draw at the probe and said `discarded`:
//! see-through windows were taken for opaque ones, and the wallpaper behind
//! them fell to one frame a second. Only under a fullscreen window does a
//! probe still ask with a bare commit, so a game's frames stay its own. What
//! stays covered is redrawn once a second anyway (`REFRESH`), so the frame
//! shown while a window slides away is at most that old. A fullscreen window
//! has the output to itself once it is open: the compositor then composes the
//! wallpaper no more and answers no probe, and that silence means covered too.
//!
//! A probe answers only with a compositor frame and re-arms a tenth of a
//! second later, and under a fullscreen window nothing is redrawn at all:
//! a wallpaper coming into view sat on its last frame for a moment (up to
//! a second, the frame minutes old). So Hyprland's event socket is listened
//! to as well (`hypr_ipc::watch_events`): the moment a workspace, a window
//! or a fullscreen state changes, every output is drawn whole again and the
//! window list re-read (`nudge`); `status` reports the last such wake as
//! `wake_ms`.
//!
//! Without Hyprland's socket or the presentation protocol every output is
//! simply drawn whole, as before.

use std::{
    collections::BTreeMap,
    env,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    path::PathBuf,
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

use super::hypr_ipc::{request, socket_path};
use crate::vulkan::OutputView;

/// The window list is read this often; Hyprland's event socket wakes immediately
/// on window/workspace/fullscreen changes via `nudge()`.
const POLL_EVERY: Duration = Duration::from_secs(3);
const POLL_AFTER_CHANGE: Duration = Duration::from_millis(250);
/// A probe that answered asks again after this long (only a compositor that
/// keeps drawing answers at once; a still one answers at its next frame).
const REARM: Duration = Duration::from_millis(250);
/// After the windows changed the whole output is drawn for this long: the
/// compositor may still be animating them.
const SETTLE: Duration = Duration::from_millis(400);
/// A new probe still unanswered after this long, and after this many of the
/// wallpaper's own frames, is not being composed at all (a fullscreen window
/// takes the output alone): it counts as covered.
const UNANSWERED_AFTER: Duration = Duration::from_millis(300);
const UNANSWERED_FRAMES: u64 = 3;
/// Under a fullscreen window the same goes for a probe that answered before,
/// once it has been silent this long. Its last answer may date from the
/// window's opening, when the wallpaper still showed around it: it stood for
/// as long as the window did, and the wallpaper was drawn behind every game.
const SILENT_AFTER: Duration = Duration::from_secs(1);
/// Covered parts are redrawn this often, so what a moving window uncovers is
/// never older (the visible parts keep the normal cadence).
pub(super) const REFRESH: Duration = Duration::from_secs(1);
/// Probes sit this far inside a window's opaque box.
const PROBE_INSET: i32 = 3;
/// Smaller windows are not worth five surfaces.
const MIN_COVER_PX: i32 = 96;
/// Partial drawing is not worth its bookkeeping above this visible share.
const WORTHWHILE_SHARE: f64 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn clipped(self, width: i32, height: i32) -> Option<Self> {
        let left = self.x.max(0);
        let top = self.y.max(0);
        let right = (self.x + self.w).min(width);
        let bottom = (self.y + self.h).min(height);
        (right > left && bottom > top).then_some(Self { x: left, y: top, w: right - left, h: bottom - top })
    }

    fn inset(self, by: i32) -> Self {
        Self { x: self.x + by, y: self.y + by, w: self.w - 2 * by, h: self.h - 2 * by }
    }
}

/// Which probe a feedback object belongs to.
#[derive(Clone, Copy, Debug)]
pub struct ProbeToken {
    pub output_id: u32,
    pub probe: u64,
}

struct Probe {
    id: u64,
    /// The probe's surface and subsurface (None only in unit tests).
    handles: Option<(WlSurface, WlSubsurface)>,
    /// A feedback is out since then.
    asked: Option<Instant>,
    /// The output's frame count when it was asked.
    asked_at_frame: u64,
    answered: Option<Instant>,
    covered: Option<bool>,
}

impl Probe {
    fn destroy(self) {
        if let Some((surface, subsurface)) = self.handles {
            subsurface.destroy();
            surface.destroy();
        }
    }
}

struct Cover {
    address: String,
    /// The window's opaque box on the output (logical pixels).
    rect: Rect,
    fullscreen: bool,
    probes: Vec<Probe>,
}

struct Watch {
    size: (i32, i32),
    covers: Vec<Cover>,
    /// The share of the output that lies under no window, opaque or not.
    bare: f32,
    /// The windows last changed, or a probe showed through.
    changed: Instant,
    refresh_due: Instant,
    /// Frames of the wallpaper drawn on this output.
    frames: u64,
    last_view: OutputView,
    last_steady: OutputView,
}

/// What can be seen of an output.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Seen {
    pub view: OutputView,
    /// What windows cover is due a fresh picture too.
    pub refresh: bool,
    /// The share of the output that lies under no window at all.
    pub bare: f32,
}

impl Seen {
    /// An output nothing is known about, or one that must be drawn whole.
    pub const WHOLE: Self = Self { view: OutputView::Full, refresh: false, bare: 1.0 };
    /// An output that is switched off.
    pub const NOTHING: Self = Self { view: OutputView::Hidden, refresh: false, bare: 0.0 };

    /// What a frame drawn in full now has to draw.
    pub fn to_draw(&self) -> OutputView {
        if self.refresh { OutputView::Full } else { self.view.clone() }
    }
}

/// A window on an output, from the compositor's list.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Window {
    pub address: String,
    pub rect: Rect,
    pub fullscreen: bool,
}

pub(super) struct Visibility {
    socket: Option<PathBuf>,
    pub presentation: Option<WpPresentation>,
    pub subcompositor: Option<WlSubcompositor>,
    pub shm: Option<WlShm>,
    buffer: Option<WlBuffer>,
    watches: BTreeMap<u32, Watch>,
    next_poll: Instant,
    next_probe: u64,
    /// Windows' corner rounding (logical pixels), from the compositor.
    rounding: i32,
    polls: u32,
    /// Something showed through: draw a frame now instead of at the timer.
    pub wake: bool,
    /// EARTH_NATIVE_VISIBILITY_DEBUG=1 logs every change of mind.
    debug: bool,
}

/// The output facts a poll needs (no borrow of the app).
pub(super) struct OutputFacts<'a> {
    pub id: u32,
    pub name: &'a str,
    pub origin: (i32, i32),
    pub size: (i32, i32),
    pub surface: &'a WlSurface,
}

impl Visibility {
    pub(super) fn new(now: Instant) -> Self {
        // EARTH_NATIVE_DRAW_HIDDEN=1 keeps the old behaviour (draw it all).
        let socket = env::var_os("EARTH_NATIVE_DRAW_HIDDEN").is_none().then(socket_path).flatten();
        Self {
            socket,
            presentation: None,
            subcompositor: None,
            shm: None,
            buffer: None,
            watches: BTreeMap::new(),
            next_poll: now,
            next_probe: 1,
            rounding: 0,
            polls: 0,
            wake: false,
            debug: env::var_os("EARTH_NATIVE_VISIBILITY_DEBUG").is_some(),
        }
    }

    fn active(&self) -> bool {
        self.socket.is_some() && self.presentation.is_some() && self.subcompositor.is_some() && self.shm.is_some()
    }

    /// Reads the window list when due and moves the probes to match.
    /// Returns the time until this wants to run again.
    pub(super) fn tick<D>(&mut self, now: Instant, outputs: &[OutputFacts], compositor: Option<&WlCompositor>, qh: &QueueHandle<D>) -> Duration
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
        let subcompositor = self.subcompositor.clone().expect("active");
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
        let Some(presentation) = self.presentation.as_ref() else {
            return;
        };
        for (output_id, watch) in &mut self.watches {
            let frames = watch.frames;
            for cover in &mut watch.covers {
                let own_frame = self.buffer.as_ref().filter(|_| !cover.fullscreen);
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

    fn next_wake(&self, now: Instant) -> Duration {
        let rearm = self.watches.values()
            .flat_map(|watch| watch.covers.iter())
            .flat_map(|cover| cover.probes.iter())
            .filter(|probe| probe.asked.is_none())
            .filter_map(|probe| probe.answered)
            .map(|at| (at + REARM).saturating_duration_since(now))
            .min();
        let poll = self.next_poll.saturating_duration_since(now);
        rearm.map_or(poll, |rearm| rearm.min(poll)).max(Duration::from_millis(5))
    }

    /// The compositor said a workspace, a window or a fullscreen state
    /// changed (hypr_ipc's events): every output is drawn whole from now
    /// until the probes have settled on the new layout, and the window list
    /// is read at once. Without this a wallpaper coming into view stayed on
    /// its last frame until a probe answered or the next poll (up to a
    /// second, under a fullscreen window a frame minutes old).
    pub(super) fn nudge(&mut self, now: Instant) {
        if !self.active() {
            return;
        }
        for watch in self.watches.values_mut() {
            watch.changed = now;
        }
        self.next_poll = now;
        self.wake = true;
    }

    /// The compositor's answer for one probe.
    pub(super) fn answer(&mut self, token: ProbeToken, presented: bool, now: Instant) {
        let Some(watch) = self.watches.get_mut(&token.output_id) else {
            return;
        };
        let covered_before = watch.covers.iter().map(|cover| cover.hides(now, watch.frames)).collect::<Vec<_>>();
        let Some((index, probe)) = watch.covers.iter_mut().enumerate()
            .find_map(|(index, cover)| cover.probes.iter_mut().find(|probe| probe.id == token.probe).map(|probe| (index, probe)))
        else {
            return;
        };
        probe.asked = None;
        probe.answered = Some(now);
        probe.covered = Some(!presented);
        if presented && covered_before[index] {
            // The wallpaper shows where a window hid it: draw it all, now.
            watch.changed = now;
            self.next_poll = now;
            self.wake = true;
            if self.debug {
                eprintln!("earth-native: visibility output {} probe {} shows through", token.output_id, token.probe);
            }
        }
    }

    /// The wallpaper drew a frame on this output (whole or in part).
    pub(super) fn drew(&mut self, output_id: u32, whole: bool, now: Instant) {
        if let Some(watch) = self.watches.get_mut(&output_id) {
            watch.frames += 1;
            if whole {
                watch.refresh_due = now + REFRESH;
            }
        }
    }

    /// What can be seen of an output now. `changed` reports something else to
    /// draw than the last time (the frame must then be drawn).
    pub(super) fn seen(&mut self, output_id: u32, now: Instant) -> (Seen, bool) {
        if !self.active() {
            return (Seen::WHOLE, false);
        }
        let Some(watch) = self.watches.get_mut(&output_id) else {
            return (Seen::WHOLE, false);
        };
        let steady = watch.steady_view(now);
        // What is covered still gets a fresh frame now and then, except under
        // a fullscreen window (a game should not share the GPU for a
        // picture that returns behind its own window anyway).
        let lone_fullscreen = steady == OutputView::Hidden && watch.covers.iter().any(|cover| cover.fullscreen);
        let refresh = steady != OutputView::Full && !lone_fullscreen && now >= watch.refresh_due;
        let seen = Seen { view: steady.clone(), refresh, bare: watch.bare };
        let view = seen.to_draw();
        let changed = view != watch.last_view;
        if changed && self.debug && (steady != watch.last_steady) {
            eprintln!("earth-native: visibility output {output_id} view {steady:?} probes {:?}",
                watch.covers.iter().map(|cover| cover.probes.iter().map(|probe| match (probe.covered, probe.asked.is_some()) {
                    (Some(true), _) => 'c',
                    (Some(false), _) => 'v',
                    (None, true) => '?',
                    (None, false) => '-',
                }).collect::<String>()).collect::<Vec<_>>());
        }
        watch.last_steady = steady;
        watch.last_view = view;
        (seen, changed)
    }

    /// No output shows anything and none is due a refresh soon: the frame
    /// timer can idle. (`None`: some output is drawn at the usual cadence.)
    pub(super) fn idle_for(&self, now: Instant, output_ids: impl Iterator<Item = u32>) -> Option<Duration> {
        if !self.active() {
            return None;
        }
        let mut wait = Duration::from_secs(3600);
        for id in output_ids {
            let watch = self.watches.get(&id)?;
            if watch.steady_view(now) != OutputView::Hidden {
                return None;
            }
            if !watch.covers.iter().any(|cover| cover.fullscreen) {
                wait = wait.min(watch.refresh_due.saturating_duration_since(now));
            }
        }
        Some(wait)
    }

    pub(super) fn remove_output(&mut self, output_id: u32) {
        if let Some(watch) = self.watches.remove(&output_id) {
            watch.covers.into_iter().for_each(|cover| cover.probes.into_iter().for_each(Probe::destroy));
        }
    }

    /// One transparent pixel, shared by every probe.
    fn probe_buffer<D>(&mut self, qh: &QueueHandle<D>) -> Option<WlBuffer>
    where
        D: Dispatch<WlBuffer, ()> + Dispatch<wayland_client::protocol::wl_shm_pool::WlShmPool, ()> + 'static,
    {
        if self.buffer.is_none() {
            let shm = self.shm.as_ref()?;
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
            self.buffer = Some(pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, qh, ()));
            pool.destroy();
        }
        self.buffer.clone()
    }
}

impl Cover {
    /// Nothing shows through the window: every probe says opaque content
    /// lies over it, or gets no answer though the wallpaper drew `frames`
    /// frames by now (the compositor is not composing this layer).
    fn hides(&self, now: Instant, frames: u64) -> bool {
        !self.probes.is_empty() && self.probes.iter().all(|probe| {
            let silent_for = |time: Duration| probe.asked.is_some_and(|at| now.duration_since(at) >= time)
                && frames.saturating_sub(probe.asked_at_frame) >= UNANSWERED_FRAMES;
            match probe.covered {
                Some(true) => true,
                Some(false) => self.fullscreen && silent_for(SILENT_AFTER),
                None => silent_for(UNANSWERED_AFTER),
            }
        })
    }
}

impl Watch {
    /// The view the covers allow, without the periodic refresh.
    fn steady_view(&self, now: Instant) -> OutputView {
        if now.duration_since(self.changed) < SETTLE {
            return OutputView::Full;
        }
        let opaque: Vec<Rect> = self.covers.iter()
            .filter(|cover| cover.hides(now, self.frames))
            .map(|cover| cover.rect)
            .collect();
        if opaque.is_empty() {
            return OutputView::Full;
        }
        let (width, height) = self.size;
        let visible = uncovered(width, height, &opaque);
        if visible.is_empty() {
            OutputView::Hidden
        } else if share(&visible, width, height) >= WORTHWHILE_SHARE {
            OutputView::Full
        } else {
            OutputView::Region(visible.iter().map(|rect| [rect.x, rect.y, rect.w, rect.h]).collect())
        }
    }
}

/// The corners and the centre of a window's opaque box, a little inside.
fn probe_points(rect: Rect) -> Vec<(i32, i32)> {
    let inner = rect.inset(PROBE_INSET);
    let (right, bottom) = (inner.x + inner.w - 1, inner.y + inner.h - 1);
    vec![
        (inner.x, inner.y),
        (right, inner.y),
        (inner.x, bottom),
        (right, bottom),
        (rect.x + rect.w / 2, rect.y + rect.h / 2),
    ]
}

/// How much of an output disjoint rectangles take up.
fn share(rects: &[Rect], width: i32, height: i32) -> f64 {
    let area: f64 = rects.iter().map(|rect| f64::from(rect.w) * f64::from(rect.h)).sum();
    area / (f64::from(width) * f64::from(height)).max(1.0)
}

/// The output minus the opaque boxes, as disjoint rectangles.
pub(super) fn uncovered(width: i32, height: i32, opaque: &[Rect]) -> Vec<Rect> {
    let mut edges = vec![0, height];
    for rect in opaque {
        edges.push(rect.y.clamp(0, height));
        edges.push((rect.y + rect.h).clamp(0, height));
    }
    edges.sort_unstable();
    edges.dedup();
    let mut out: Vec<Rect> = Vec::new();
    for band in edges.windows(2) {
        let (top, bottom) = (band[0], band[1]);
        let mut spans: Vec<(i32, i32)> = opaque.iter()
            .filter(|rect| rect.y <= top && rect.y + rect.h >= bottom)
            .map(|rect| (rect.x.clamp(0, width), (rect.x + rect.w).clamp(0, width)))
            .filter(|(left, right)| right > left)
            .collect();
        spans.sort_unstable();
        let mut free = Vec::new();
        let mut x = 0;
        for (left, right) in spans {
            if left > x {
                free.push((x, left));
            }
            x = x.max(right);
        }
        if x < width {
            free.push((x, width));
        }
        for (left, right) in free {
            // Grow the rectangle above when it spans the same columns.
            match out.iter_mut().find(|above| above.x == left && above.w == right - left && above.y + above.h == top) {
                Some(above) => above.h += bottom - top,
                None => out.push(Rect { x: left, y: top, w: right - left, h: bottom - top }),
            }
        }
    }
    out
}

/// The windows Hyprland shows on an output: those of its visible workspace,
/// of its open special workspace, and pinned ones; each as its opaque box
/// (the frame less the rounded corners' reach), relative to the output.
pub(super) fn windows_on(monitors: &Value, clients: &Value, output: &str, origin: (i32, i32), size: (i32, i32), rounding: i32) -> Vec<Window> {
    let Some(monitor) = monitors.as_array()
        .and_then(|list| list.iter().find(|monitor| monitor.get("name").and_then(Value::as_str) == Some(output)))
    else {
        return Vec::new();
    };
    let monitor_id = monitor.get("id").and_then(Value::as_i64);
    // A workspace is known by its name: Hyprland 0.57 gives special
    // workspaces no numeric id. An empty name is "no special workspace open".
    let name_of = |workspace: &Value| workspace.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()).map(str::to_owned);
    let shown: Vec<String> = ["activeWorkspace", "specialWorkspace"].iter()
        .filter_map(|key| monitor.get(key))
        .filter_map(name_of)
        .collect();
    let Some(clients) = clients.as_array() else {
        return Vec::new();
    };
    clients.iter().filter_map(|client| {
        if client.get("mapped").and_then(Value::as_bool) != Some(true)
            || client.get("hidden").and_then(Value::as_bool) == Some(true)
            || client.get("monitor").and_then(Value::as_i64) != monitor_id {
            return None;
        }
        let workspace = client.get("workspace").and_then(name_of)?;
        let pinned = client.get("pinned").and_then(Value::as_bool) == Some(true);
        if !pinned && !shown.contains(&workspace) {
            return None;
        }
        let pair = |key: &str| {
            let list = client.get(key)?.as_array()?;
            Some((list.first()?.as_i64()? as i32, list.get(1)?.as_i64()? as i32))
        };
        let (x, y) = pair("at")?;
        let (w, h) = pair("size")?;
        // 0 none, 1 maximised, 2 fullscreen, 3 both (a bool before 0.42).
        let fullscreen = match client.get("fullscreen") {
            Some(Value::Bool(on)) => *on,
            Some(value) => value.as_i64().is_some_and(|mode| mode >= 2),
            None => false,
        };
        let frame = Rect { x: x - origin.0, y: y - origin.1, w, h };
        let rect = if fullscreen { frame } else { frame.inset(rounding) }.clipped(size.0, size.1)?;
        (rect.w >= MIN_COVER_PX && rect.h >= MIN_COVER_PX).then(|| Window {
            address: client.get("address").and_then(Value::as_str).unwrap_or_default().to_owned(),
            rect,
            fullscreen,
        })
    }).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn area(rects: &[Rect]) -> i64 {
        rects.iter().map(|rect| i64::from(rect.w) * i64::from(rect.h)).sum()
    }

    #[test]
    fn two_tiled_windows_leave_the_bar_strip_and_the_borders() {
        // The user's DP-2: a 36 px bar, two windows side by side, 1 px borders.
        let opaque = [
            Rect { x: 1, y: 37, w: 1718, h: 1402 },
            Rect { x: 1721, y: 37, w: 1718, h: 1402 },
        ];
        let free = uncovered(3440, 1440, &opaque);
        assert_eq!(area(&free), 3440 * 1440 - 2 * 1718 * 1402);
        assert!(free.contains(&Rect { x: 0, y: 0, w: 3440, h: 37 }), "the strip under the bar is one rectangle: {free:?}");
        assert!(free.len() <= 5, "{free:?}");
        // Disjoint: no pixel is counted twice.
        for (i, a) in free.iter().enumerate() {
            for b in &free[i + 1..] {
                let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn a_fullscreen_window_leaves_nothing_and_no_window_leaves_everything() {
        assert!(uncovered(1920, 1080, &[Rect { x: 0, y: 0, w: 1920, h: 1080 }]).is_empty());
        assert_eq!(uncovered(1920, 1080, &[]), [Rect { x: 0, y: 0, w: 1920, h: 1080 }]);
        // Overlapping windows are not subtracted twice.
        let free = uncovered(100, 100, &[Rect { x: 0, y: 0, w: 60, h: 100 }, Rect { x: 40, y: 0, w: 60, h: 50 }]);
        assert_eq!(area(&free), 40 * 50);
    }

    /// The shapes Hyprland 0.57 sends: a special workspace has a name and no
    /// `id`, and a monitor without an open one has an empty name.
    fn desktop() -> (Value, Value) {
        let monitors = json!([
            { "id": 0, "name": "DP-1", "activeWorkspace": { "id": 2, "name": "2" }, "specialWorkspace": { "address": "", "type": "", "name": "" } },
            { "id": 1, "name": "DP-2", "activeWorkspace": { "id": 3, "name": "3" }, "specialWorkspace": { "address": "special:special", "type": "special", "name": "special:special" } },
        ]);
        let clients = json!([
            { "address": "0xa", "mapped": true, "hidden": false, "monitor": 1, "workspace": { "id": 3, "name": "3" }, "at": [1081, 785], "size": [1718, 1402], "fullscreen": 0, "pinned": false },
            { "address": "0xb", "mapped": true, "hidden": false, "monitor": 1, "workspace": { "id": 4, "name": "4" }, "at": [1081, 785], "size": [818, 1402], "fullscreen": 0, "pinned": false },
            { "address": "0xc", "mapped": true, "hidden": false, "monitor": 1, "workspace": { "type": "special", "name": "special:special" }, "at": [1995, 785], "size": [2524, 1402], "fullscreen": 0, "pinned": false },
            { "address": "0xd", "mapped": true, "hidden": true, "monitor": 1, "workspace": { "id": 3, "name": "3" }, "at": [1081, 785], "size": [1718, 1402], "fullscreen": 0, "pinned": false },
            { "address": "0xe", "mapped": true, "hidden": false, "monitor": 0, "workspace": { "id": 2, "name": "2" }, "at": [0, 0], "size": [1080, 2560], "fullscreen": 2, "pinned": false },
            { "address": "0xf", "mapped": true, "hidden": false, "monitor": 1, "workspace": { "id": 3, "name": "3" }, "at": [1200, 800], "size": [40, 40], "fullscreen": 0, "pinned": false },
        ]);
        (monitors, clients)
    }

    #[test]
    fn only_windows_on_show_count_and_they_are_placed_on_their_output() {
        let (monitors, clients) = desktop();
        let windows = windows_on(&monitors, &clients, "DP-2", (1080, 748), (3440, 1440), 0);
        let addresses: Vec<&str> = windows.iter().map(|window| window.address.as_str()).collect();
        // The visible workspace's window and the open special workspace's;
        // not another workspace's, a hidden group member or a tiny window.
        assert_eq!(addresses, ["0xa", "0xc"]);
        assert_eq!(windows[0].rect, Rect { x: 1, y: 37, w: 1718, h: 1402 });
        let fullscreen = windows_on(&monitors, &clients, "DP-1", (0, 0), (1080, 2560), 10);
        assert_eq!(fullscreen.len(), 1);
        assert!(fullscreen[0].fullscreen);
        assert_eq!(fullscreen[0].rect, Rect { x: 0, y: 0, w: 1080, h: 2560 }, "a fullscreen window has no rounded corners");
        assert!(windows_on(&monitors, &clients, "HDMI-1", (0, 0), (1920, 1080), 0).is_empty());
    }

    fn probe(id: u64, covered: Option<bool>, asked: Option<Instant>, asked_at_frame: u64) -> Probe {
        Probe { id, handles: None, asked, asked_at_frame, answered: None, covered }
    }

    fn probes(covered: Option<bool>, asked: Option<Instant>, asked_at_frame: u64) -> Vec<Probe> {
        (1..=5).map(|id| probe(id, covered, asked, asked_at_frame)).collect()
    }

    /// A 1920x1080 output with one window.
    fn watch(rect: Rect, fullscreen: bool, probes: Vec<Probe>, changed: Instant, frames: u64) -> Watch {
        Watch {
            size: (1920, 1080),
            covers: vec![Cover { address: "0x1".into(), rect, fullscreen, probes }],
            bare: 0.0,
            changed,
            refresh_due: changed + REFRESH,
            frames,
            last_view: OutputView::Full,
            last_steady: OutputView::Full,
        }
    }

    const TILED: Rect = Rect { x: 1, y: 37, w: 1918, h: 1042 };
    const WHOLE: Rect = Rect { x: 0, y: 0, w: 1920, h: 1080 };

    #[test]
    fn a_window_whose_probes_are_all_covered_leaves_only_the_rest() {
        let start = Instant::now();
        let watch = watch(TILED, false, probes(Some(true), None, 0), start, 0);
        let OutputView::Region(rects) = watch.steady_view(start + Duration::from_secs(2)) else {
            panic!("a covered window must leave a region");
        };
        let area: i64 = rects.iter().map(|rect| i64::from(rect[2]) * i64::from(rect[3])).sum();
        assert_eq!(area, 1920 * 1080 - 1918 * 1042);
    }

    #[test]
    fn one_probe_showing_through_means_the_window_is_not_cover() {
        let start = Instant::now();
        let mut all = probes(Some(true), None, 0);
        all[2].covered = Some(false);
        let watch = watch(TILED, false, all, start, 0);
        assert_eq!(watch.steady_view(start + Duration::from_secs(2)), OutputView::Full);
    }

    #[test]
    fn nothing_is_trusted_while_the_windows_settle() {
        let start = Instant::now();
        let watch = watch(TILED, false, probes(Some(true), None, 0), start, 0);
        assert_eq!(watch.steady_view(start + Duration::from_millis(100)), OutputView::Full);
    }

    #[test]
    fn a_fullscreen_window_hides_the_output() {
        let start = Instant::now();
        let watch = watch(WHOLE, true, probes(Some(true), None, 0), start, 0);
        assert_eq!(watch.steady_view(start + Duration::from_secs(2)), OutputView::Hidden);
    }

    #[test]
    fn what_windows_cover_is_due_a_fresh_picture_once_a_second() {
        let start = Instant::now();
        let mut visibility = Visibility::new(start);
        // (`seen` answers "whole" for anything until all of this is there.)
        assert_eq!(visibility.seen(7, start), (Seen::WHOLE, false));
        visibility.watches.insert(7, watch(TILED, false, probes(Some(true), None, 0), start, 0));
        let watch = &visibility.watches[&7];
        let view = watch.steady_view(start + Duration::from_secs(2));
        let due = Seen { view: view.clone(), refresh: true, bare: 0.0 };
        assert_eq!(due.to_draw(), OutputView::Full);
        assert_eq!(Seen { refresh: false, ..due }.to_draw(), view);
        // Drawn whole: due again a second later.
        let drawn = start + Duration::from_secs(2);
        visibility.drew(7, true, drawn);
        assert_eq!(visibility.watches[&7].refresh_due, drawn + REFRESH);
    }

    #[test]
    fn probes_never_answered_while_frames_went_by_count_as_covered() {
        let start = Instant::now();
        let later = start + Duration::from_secs(2);
        // Three frames of the wallpaper drawn since the question: nobody composes it.
        let watch_drawn = watch(WHOLE, true, probes(None, Some(start), 10), start, 13);
        assert_eq!(watch_drawn.steady_view(later), OutputView::Hidden);
        // One frame is not enough to tell.
        let watch_young = watch(WHOLE, true, probes(None, Some(start), 10), start, 11);
        assert_eq!(watch_young.steady_view(later), OutputView::Full);
    }

    #[test]
    fn a_fullscreen_window_whose_probes_fall_silent_hides_the_output() {
        let start = Instant::now();
        // They saw the wallpaper while the window opened, and asked again at frame 10.
        let silent = |fullscreen, frames| watch(WHOLE, fullscreen, probes(Some(false), Some(start), 10), start, frames);
        assert_eq!(silent(true, 40).steady_view(start + Duration::from_millis(900)), OutputView::Full);
        assert_eq!(silent(true, 40).steady_view(start + Duration::from_millis(1100)), OutputView::Hidden);
        // Silence says nothing while the wallpaper draws nothing either, nor
        // under a tiled window, whose probes ask for a frame of their own.
        assert_eq!(silent(true, 12).steady_view(start + Duration::from_secs(9)), OutputView::Full);
        assert_eq!(silent(false, 40).steady_view(start + Duration::from_secs(9)), OutputView::Full);
        // The layer is composed again, and shows: the frame is due at once.
        let mut visibility = Visibility::new(start);
        visibility.watches.insert(7, silent(true, 40));
        visibility.answer(ProbeToken { output_id: 7, probe: 3 }, true, start + Duration::from_secs(9));
        assert!(visibility.wake);
    }

    #[test]
    fn a_probe_showing_through_wakes_the_frame_at_once() {
        let start = Instant::now();
        let later = start + Duration::from_secs(2);
        let mut visibility = Visibility::new(start);
        visibility.watches.insert(7, watch(WHOLE, true, probes(Some(true), None, 0), start, 0));
        assert!(!visibility.wake);
        visibility.answer(ProbeToken { output_id: 7, probe: 3 }, true, later);
        assert!(visibility.wake);
        assert_eq!(visibility.watches[&7].steady_view(later + Duration::from_millis(10)), OutputView::Full);
        // And it stays whole after the settle time: that window is no cover now.
        assert_eq!(visibility.watches[&7].steady_view(later + Duration::from_secs(5)), OutputView::Full);
        // An answer that changes nothing wakes nobody.
        visibility.wake = false;
        visibility.answer(ProbeToken { output_id: 7, probe: 4 }, false, later);
        assert!(!visibility.wake);
    }

    #[test]
    fn rounded_corners_shrink_the_opaque_box() {
        let (monitors, clients) = desktop();
        let windows = windows_on(&monitors, &clients, "DP-2", (1080, 748), (3440, 1440), 10);
        assert_eq!(windows[0].rect, Rect { x: 11, y: 47, w: 1698, h: 1382 });
        let points = probe_points(windows[0].rect);
        assert_eq!(points.len(), 5);
        for (x, y) in points {
            let rect = windows[0].rect;
            assert!(x >= rect.x && x < rect.x + rect.w && y >= rect.y && y < rect.y + rect.h);
        }
    }
}
