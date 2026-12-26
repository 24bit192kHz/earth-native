//! Smooth motion on little power: the view from the ISS while nobody steers.
//!
//! The ground under the station crosses a desktop monitor at ~40 px/s. While
//! every frame was the scene drawn in full, the wallpaper kept to 20 or 24 of
//! them a second: steps of two pixels, from a GPU that never rested. Here the
//! scene is drawn only a few times a second, for moments a little ahead, and
//! each monitor is given frames on its own refresh clock (pace.rs), up to 60
//! a second, made from the pictures around their moment (vulkan/between.rs).
//! Those pictures ("stills") are drawn in parts, in the gaps between the
//! frames, so that neither the frames nor the desktop wait for them.
//!
//! What is steered or flown, other bodies, a clock that is stopped or fast,
//! and readbacks are drawn in full, frame by frame, as before
//! (`NativeApp::render_directly`); with EARTH_NATIVE_SMOOTH=0 everything is.

use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant, SystemTime},
};

use super::{
    continuous_rendering, output_motion_px,
    pace::{Clock, Pace},
    visibility::Seen,
    CachedProjection, NativeApp, ViewSample,
};
use crate::{
    camera::Vec3,
    orbit::unix_utc_timestamp,
    vulkan::{OutputView, RendererResult, Shot, Shown, StillPlan},
};

/// A frame moves the ground at most this far (px), at these rates (frames a
/// second). Two thirds of a pixel is under what an eye resolves at a desk.
const STEP_PX: f64 = 0.67;
const SHOWN_RATES: (f64, f64) = (30.0, 60.0);
/// With less of a monitor than this free of windows, the ground is seen only
/// in the gaps between them and through frosted ones: the slower rate does.
const GLIMPSE_SHARE: f32 = 0.12;
/// From one still to the next the ground moves this far (px), within these
/// times (s). What the motion does not explain (the glint, cloud tops) is off
/// by at most half of that, and fades.
const STILL_STEP_PX: f64 = 6.0;
const STILL_EVERY: (f64, f64) = (0.12, 0.30);
/// A late still costs nothing visible for this long (s): the last one is
/// moved on alone.
const PAST: f64 = 0.5;
/// A still is submitted in parts of about this much GPU time (ms): what a
/// frame of the desktop may have to wait for at worst.
const PART_MS: f32 = 2.0;
/// Stills and frames each get at most this much of the GPU's time.
const GPU_SHARE: f64 = 0.25;
/// Frames due this soon (s) are shown now, instead of waking up again.
const TOGETHER: f64 = 0.0003;
/// The wall clock was set, not merely nudged, when it moves by this (s).
const CLOCK_STEP: f64 = 0.25;

/// Which output a frame's feedback belongs to.
#[derive(Clone, Copy, Debug)]
pub struct FrameToken {
    output_id: u32,
}

/// One output's frames and stills.
struct Flow {
    pace: Pace,
    /// How fast the ground crosses it (px/s); None until two moments are known.
    motion: Option<f64>,
    /// Seconds from one still to the next.
    every: f64,
    /// Little of it is free of windows (`GLIMPSE_SHARE`).
    glimpse: bool,
    /// The last moment shown.
    shown_at: f64,
    view: OutputView,
    /// When the last stills were begun, for `status`.
    stills: VecDeque<f64>,
}

impl Flow {
    fn new(refresh: Option<f64>) -> Self {
        Self {
            pace: Pace::new(refresh),
            motion: None,
            every: STILL_EVERY.0,
            glimpse: false,
            shown_at: 0.0,
            view: OutputView::Full,
            stills: VecDeque::new(),
        }
    }

    /// Sets the rates from how fast the ground moves, how much of the output
    /// is free of windows, and what a still and a frame cost (GPU ms).
    fn adjust(&mut self, bare: f32, still_ms: f32, frame_ms: f32) {
        let motion = self.motion.unwrap_or(0.0).max(0.1);
        let affordable = |ms: f32| f64::from(ms) * 1.0e-3 / GPU_SHARE;
        let glimpse = bare < GLIMPSE_SHARE;
        let wanted = if glimpse { SHOWN_RATES.0 } else { (motion / STEP_PX).clamp(SHOWN_RATES.0, SHOWN_RATES.1) };
        let wanted = wanted.min(1.0 / affordable(frame_ms).max(1.0e-3)).max(10.0);
        if std::mem::replace(&mut self.glimpse, glimpse) == glimpse {
            self.pace.set_rate(wanted);
        } else {
            // Windows opened or closed: another case, not a swing.
            self.pace.choose_rate(wanted);
        }
        self.every = (STILL_STEP_PX / motion).clamp(STILL_EVERY.0, STILL_EVERY.1).max(affordable(still_ms)).min(PAST);
    }

    /// How the next still is drawn. In parts, the camera stage by itself,
    /// when it is more than the desktop should wait for at once.
    fn plan(&self, whole: bool, still_ms: f32) -> StillPlan {
        StillPlan {
            steps: if still_ms <= 1.5 * PART_MS { 1 } else { (still_ms / PART_MS).ceil() as u32 + 1 },
            whole,
            aside: true,
            // It is part of the frames up to one and a half stills away.
            reach_px: (self.motion.unwrap_or(0.0) * self.every * 1.75) as f32,
        }
    }

    fn stills_per_second(&self, now: f64) -> f64 {
        self.stills.iter().filter(|&&at| now - at < 4.0).count() as f64 / 4.0
    }
}

pub(super) struct Smooth {
    allowed: bool,
    /// EARTH_NATIVE_SMOOTH_DEBUG=1 logs every frame shown.
    debug: bool,
    clock: Clock,
    /// The last frame was made here.
    active: bool,
    /// When this wants to run next.
    next: f64,
    flows: BTreeMap<u32, Flow>,
    /// Unix time less this clock's.
    wall_ahead: f64,
}

impl Smooth {
    pub fn new() -> Self {
        Self {
            allowed: std::env::var_os("EARTH_NATIVE_SMOOTH").is_none_or(|value| value != "0"),
            debug: std::env::var_os("EARTH_NATIVE_SMOOTH_DEBUG").is_some(),
            clock: Clock::new(),
            active: false,
            next: 0.0,
            flows: BTreeMap::new(),
            wall_ahead: 0.0,
        }
    }

    /// Nothing shows anywhere: no frame is due, and the pause is no gap.
    pub fn rest(&mut self) {
        self.flows.values_mut().for_each(|flow| flow.pace.rest());
    }

    pub fn remove_output(&mut self, output_id: u32) {
        self.flows.remove(&output_id);
    }

    /// A frame is begun: should it end early, whatever for, the next is soon,
    /// not at once.
    pub fn look_again(&mut self, now: Instant) {
        self.next = self.clock.seconds(now) + 0.05;
    }

    /// Time until this wants to run again; None: frames are drawn directly.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.active.then(|| Duration::from_secs_f64((self.next - self.clock.seconds(now)).clamp(0.0, 1.0)))
    }

    /// The most frames a second any output is given now.
    pub fn target_rate(&self) -> Option<u32> {
        self.active.then(|| self.flows.values().filter(|flow| flow.view != OutputView::Hidden)
            .map(|flow| flow.pace.rate().round() as u32).max().unwrap_or(0))
    }

    /// The most frames a second seen on any output; None: nobody says.
    pub fn seen_rate(&self, now: Instant) -> Option<f64> {
        let now = self.clock.seconds(now);
        self.flows.values().filter_map(|flow| flow.pace.seen(now)).map(|(rate, _)| rate).reduce(f64::max)
    }

    /// The system clock (its id) that the compositor times frames by.
    #[cfg(unix)]
    pub fn presented_on(&mut self, clock: u32) {
        self.clock.presented_on(clock as libc::clockid_t);
    }

    pub fn frame_appeared(&mut self, token: FrameToken, seconds: u64, nanoseconds: u32, refresh: u32) {
        let at = self.clock.from_presented(seconds, nanoseconds);
        if let Some(flow) = self.flows.get_mut(&token.output_id) {
            flow.pace.appeared(at, (refresh > 0).then(|| f64::from(refresh) * 1.0e-9));
        }
    }

    /// The page's display refreshed at `at`, and the frame drawn at the
    /// refresh before was seen. The next one is due just before a refresh is
    /// told, never just after.
    #[cfg(target_family = "wasm")]
    pub fn refreshed(&mut self, at: Instant, refresh: f64) {
        let at = self.clock.seconds(at) - 0.25 * refresh;
        self.flows.values_mut().for_each(|flow| flow.pace.appeared(at, Some(refresh)));
    }

    pub fn frame_lost(&mut self, token: FrameToken) {
        if let Some(flow) = self.flows.get_mut(&token.output_id) {
            flow.pace.missed += 1;
        }
    }
}

impl NativeApp {
    /// The camera follows a path known ahead, at the clock's own speed, and
    /// nothing else moves it or waits for a frame drawn in full.
    pub(super) fn smooth_applies(&self, now: Instant) -> bool {
        self.smooth.allowed
            && (self.on_wayland() || cfg!(target_family = "wasm"))
            && self.riding_iss()
            && self.iss.tle_epoch_unix_seconds().is_some()
            && (self.time.is_live() || (self.time.is_running() && self.time.rate == 1.0))
            && !self.is_interactive(now)
            && self.flight.is_none()
            && self.globe_turn.is_none()
            && self.glide.is_none()
            && !self.climate.busy()
            && !continuous_rendering()
            && !self.renderer.needs_whole_frame()
    }

    /// Frames are drawn directly from now on.
    pub(super) fn leave_smooth(&mut self) -> RendererResult<()> {
        if std::mem::take(&mut self.smooth.active) {
            self.dirty = true;
            self.renderer.close_still()?;
        }
        Ok(())
    }

    /// Asks the compositor to say when the next frame of an output is seen.
    #[cfg(not(unix))]
    pub(super) fn ask_when_seen(&mut self, _output_id: u32) {}

    /// Asks the compositor to say when the next frame of an output is seen.
    #[cfg(unix)]
    pub(super) fn ask_when_seen(&mut self, output_id: u32) {
        let (Some(presentation), Some(queue), Some(layer)) =
            (self.visibility.globals.presentation.as_ref(), self.queue_handle.as_ref(), self.layers.get(&output_id)) else { return };
        presentation.feedback(&layer.surface, queue, FrameToken { output_id });
        self.flow(output_id);
    }

    fn flow(&mut self, output_id: u32) -> &mut Flow {
        let refresh = self.outputs.get(&output_id).and_then(|output| output.refresh);
        self.smooth.flows.entry(output_id).or_insert_with(|| Flow::new(refresh))
    }

    /// Shows the frames due now, then uses the time until the next one for a
    /// part of a still.
    pub(super) fn render_smooth(&mut self, started: Instant, seen: &[(u32, Seen)], cached: &CachedProjection) -> RendererResult<()> {
        let now = self.smooth.clock.seconds(started);
        self.uncovered = false;
        let (wall_seconds, wall_microseconds) = unix_utc_timestamp(SystemTime::now())
            .ok_or("system time is outside the supported Unix timestamp range")?;
        let wall_ahead = wall_seconds as f64 + f64::from(wall_microseconds) * 1.0e-6 - now;
        let clock_set = (wall_ahead - self.smooth.wall_ahead).abs() > CLOCK_STEP;
        self.smooth.wall_ahead = wall_ahead;
        let entered = !std::mem::replace(&mut self.smooth.active, true);
        if entered {
            self.smooth.rest();
        }
        if std::mem::take(&mut self.dirty) || entered || clock_set {
            // The stills show another picture than the one wanted now.
            for (id, _) in seen {
                self.renderer.forget_stills(*id)?;
            }
        }

        let mut next = now + 1.0;
        let mut rate = 0.0;
        for (id, seen) in seen {
            let hidden = seen.view == OutputView::Hidden;
            let flow = self.flow(*id);
            let grown = seen.view == OutputView::Full && flow.view != OutputView::Full;
            flow.view = seen.view.clone();
            if hidden {
                flow.pace.rest();
                if !seen.refresh {
                    self.set_output_view(*id, &OutputView::Hidden);
                    continue;
                }
            }
            let due = flow.pace.due(now);
            if due > now + TOGETHER && !grown {
                next = next.min(due);
                rate += flow.pace.rate();
                continue;
            }
            let at = flow.pace.commit(now);
            flow.shown_at = at;
            if hidden {
                // One fresh picture under the windows, then rest again.
                flow.pace.rest();
            } else {
                next = next.min(flow.pace.due(now));
                rate += flow.pace.rate();
            }
            self.set_output_view(*id, &seen.view);
            self.show_frame(*id, at, now, started, hidden, cached)?;
        }
        if let Some(asked) = self.wake_asked.take() {
            self.last_wake_ms = asked.elapsed().as_secs_f32() * 1000.0;
        }

        // The GPU's time until then: the next still, a part at a time.
        if self.renderer.still_in_progress().is_some() {
            self.renderer.continue_still()?;
        } else {
            self.begin_next_still(now, started, seen, cached)?;
        }
        if let Some((id, parts)) = self.renderer.still_in_progress() {
            // One part a frame is too slow: also wake up between them.
            let time_left = self.renderer.last_still(id).unwrap_or(now) - now;
            if f64::from(parts) > time_left * rate {
                next = next.min(now + f64::from(PART_MS) * 1.25e-3);
            }
        }
        self.smooth.next = next;
        self.renderer_clean = true;
        self.last_render_ms = started.elapsed().as_secs_f32() * 1000.0;
        self.frame_cadence.record_render(started);
        Ok(())
    }

    /// The scene's time at moment `at` of the smooth clock.
    fn scene_time(&self, at: f64, now: f64, started: Instant) -> (i64, i32) {
        let ahead = Duration::from_secs_f64((at - now).max(0.0));
        let unix = self.smooth.wall_ahead + at;
        let seconds = unix.floor();
        self.time.timestamp(started + ahead, (seconds as i64, (((unix - seconds) * 1.0e6) as i32).clamp(0, 999_999)))
    }

    /// Shows one output as it is at moment `at`, from its stills. Without any
    /// to show it from, a still for that very moment is drawn first.
    fn show_frame(&mut self, output_id: u32, at: f64, now: f64, started: Instant, hidden: bool, cached: &CachedProjection) -> RendererResult<()> {
        let (seconds, microseconds) = self.scene_time(at, now, started);
        let view = self.view_at(started, seconds, microseconds, cached);
        let shot = shot(at, &view, cached);
        self.ask_when_seen(output_id);
        let mut shown = if hidden { Shown::NoStill } else { self.renderer.show(output_id, &shot, PAST)? };
        if shown == Shown::NoStill {
            self.renderer.forget_stills(output_id)?;
            self.celestial_state_for(seconds);
            let uniforms = self.scene_uniforms(&view, seconds, microseconds, cached);
            // (Shown as it is: sampled where the frame's own pixels are.)
            let plan = StillPlan { steps: 1, whole: true, aside: false, reach_px: 0.0 };
            if self.renderer.begin_still(output_id, uniforms, at, plan)? {
                self.flow(output_id).stills.push_back(now);
                self.visibility.drew(output_id, true, started);
                shown = self.renderer.show(output_id, &shot, PAST)?;
            }
        }
        if shown == Shown::Yes {
            self.visibility.drew(output_id, false, started);
        } else {
            self.flow(output_id).pace.missed += 1;
        }
        if self.smooth.debug {
            eprintln!("earth-native: frame output={output_id} {shown:?} at={at:.5} scene={seconds}.{microseconds:06} last_still={:.5} late_ms={:.2}",
                self.renderer.last_still(output_id).unwrap_or(f64::NAN), (self.smooth.clock.seconds(Instant::now()) - now) * 1000.0);
        }
        // Where the direct path takes over from.
        self.presented_view = Some(view);
        self.prev_view = Some(view);
        self.prev_sample_at = Some(started);
        Ok(())
    }

    /// Begins the still that is needed soonest, if one is wanted and the GPU
    /// has finished that output's last.
    fn begin_next_still(&mut self, now: f64, started: Instant, seen: &[(u32, Seen)], cached: &CachedProjection) -> RendererResult<()> {
        let wanted = seen.iter().filter(|(_, seen)| seen.view != OutputView::Hidden).filter_map(|(id, seen)| {
            let flow = self.smooth.flows.get(id)?;
            // (Behind: the moment after the frames that cannot have it.)
            let at = (self.renderer.last_still(*id)? + flow.every).max(now + 0.5 * flow.every);
            (self.renderer.still_has_room(*id, flow.shown_at) && self.renderer.picture_finished(*id)).then_some((*id, seen, at))
        }).min_by(|x, y| x.2.total_cmp(&y.2));
        let Some((id, seen, at)) = wanted else { return Ok(()) };

        let (seconds, microseconds) = self.scene_time(at, now, started);
        let view = self.view_at(started, seconds, microseconds, cached);
        let (still_ms, frame_ms) = self.renderer.output_gpu_ms(id);
        if let (Some(output), Some(before), Some(flow)) = (self.outputs.get(&id), self.presented_view, self.smooth.flows.get_mut(&id)) {
            // (Any frame shown just now will do: the outputs share a camera.)
            let time = at - flow.shown_at;
            if time > 0.02 {
                flow.motion = Some(f64::from(output_motion_px(output, &before, &view, cached)) / time);
            }
            flow.adjust(seen.bare, still_ms, frame_ms);
        }
        self.motion_rate_px_per_s = self.smooth.flows.values().filter_map(|flow| flow.motion).fold(0.0, f64::max) as f32;
        self.celestial_state_for(seconds);
        let uniforms = self.scene_uniforms(&view, seconds, microseconds, cached);
        let whole = seen.refresh || seen.view == OutputView::Full;
        let plan = self.flow(id).plan(whole, still_ms);
        if self.renderer.begin_still(id, uniforms, at, plan)? {
            let flow = self.flow(id);
            if flow.stills.len() == 64 {
                flow.stills.pop_front();
            }
            flow.stills.push_back(now);
            if whole {
                self.visibility.drew(id, true, started);
            }
        }
        Ok(())
    }

    /// The Sun, the Moon and the stars for a still's moment. The outputs'
    /// stills take turns around a second's end: not back and forth for them.
    fn celestial_state_for(&mut self, seconds: i64) {
        if seconds > self.last_astronomy_second || seconds < self.last_astronomy_second - 2 {
            self.update_celestial_state(seconds);
        }
    }

    /// `status`: what the compositor says was seen, output by output.
    pub(super) fn smooth_fields(&self) -> String {
        let now = self.smooth.clock.seconds(Instant::now());
        let name = |id: &u32| self.outputs.get(id).and_then(|output| output.name.as_deref()).unwrap_or("?").to_owned();
        let shown: Vec<String> = self.smooth.flows.iter().map(|(id, flow)| match flow.pace.seen(now) {
            Some((rate, longest)) => format!("{}:{rate:.1}fps/{longest:.0}ms", name(id)),
            None => format!("{}:-", name(id)),
        }).collect();
        let stills: f64 = self.smooth.flows.values().map(|flow| flow.stills_per_second(now)).sum();
        let (asked, missed) = self.smooth.flows.values().fold((0, 0), |sum, flow| (sum.0 + flow.pace.asked, sum.1 + flow.pace.missed));
        let between_ms: f32 = self.smooth.flows.keys().map(|id| self.renderer.output_gpu_ms(*id).1).sum();
        format!("smooth={} shown={} stills_per_s={stills:.1} between_ms={between_ms:.2} missed={missed}/{asked}",
            if self.smooth.active { "on" } else { "off" },
            if shown.is_empty() { "-".to_owned() } else { shown.join(",") })
    }
}

/// The camera of a frame shown at `at`.
fn shot(at: f64, view: &ViewSample, cached: &CachedProjection) -> Shot {
    let wide = |v: Vec3| [f64::from(v.x), f64::from(v.y), f64::from(v.z)];
    Shot {
        at,
        position: wide(view.pose.position),
        forward: wide(view.pose.forward),
        right: wide(view.pose.right),
        up: wide(view.pose.up),
        tan_half_fov: [f64::from(view.tan_half_fov_x), f64::from(view.tan_half_fov_y)],
        focus: [f64::from(cached.focus.x), f64::from(cached.focus.y)],
        canvas: [f64::from(cached.bounds.size.x), f64::from(cached.bounds.size.y)],
        aside: [0.0; 2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLED: f64 = 1.0 / 239.964;

    fn flow(motion: f64, bare: f32, still_ms: f32, frame_ms: f32) -> Flow {
        let mut flow = Flow::new(Some(OLED));
        flow.motion = Some(motion);
        flow.adjust(bare, still_ms, frame_ms);
        flow
    }

    #[test]
    fn the_ground_moves_under_a_pixel_a_frame() {
        // The default view on the 240 Hz monitor.
        let usual = flow(40.0, 1.0, 5.0, 0.4);
        assert!((usual.pace.rate() - 59.99).abs() < 0.01);
        assert!(40.0 / usual.pace.rate() < 0.7);
        assert!((usual.every - 0.15).abs() < 1.0e-9);
        // Slow ground needs neither the frames nor the stills.
        let slow = flow(8.0, 1.0, 5.0, 0.4);
        assert!((slow.pace.rate() - 30.0).abs() < 0.1 && slow.every == STILL_EVERY.1);
        // A long lens: as fast as allowed.
        let fast = flow(300.0, 1.0, 5.0, 0.4);
        assert!((fast.pace.rate() - 59.99).abs() < 0.01 && fast.every == STILL_EVERY.0);
    }

    #[test]
    fn gaps_between_windows_get_the_slower_rate() {
        assert!((flow(40.0, 0.08, 5.0, 0.4).pace.rate() - 30.0).abs() < 0.1);
        assert!((flow(40.0, 0.30, 5.0, 0.4).pace.rate() - 59.99).abs() < 0.01);
    }

    #[test]
    fn the_rate_is_the_same_again_once_the_windows_close() {
        // 40 frames a second lie between the 50 and the 33 of a 100 Hz monitor.
        let mut flow = Flow::new(Some(1.0 / 99.943));
        flow.motion = Some(27.0);
        flow.adjust(1.0, 5.0, 0.4);
        let open = flow.pace.rate();
        flow.adjust(0.0, 5.0, 0.4);
        assert!(flow.pace.rate() < 0.7 * open);
        flow.adjust(1.0, 5.0, 0.4);
        assert_eq!(flow.pace.rate(), open);
    }

    #[test]
    fn a_slow_gpu_is_not_given_more_than_its_share() {
        // A still of 100 ms, frames of 10: a quarter of the time each.
        let loaded = flow(40.0, 1.0, 100.0, 10.0);
        assert!(loaded.every >= 0.4 - 1.0e-6 && loaded.every <= PAST);
        assert!(loaded.pace.rate() <= 25.5, "{}", loaded.pace.rate());
        // Never slower than the last still may be moved on alone.
        assert_eq!(flow(40.0, 1.0, 1000.0, 1.0).every, PAST);
    }

    #[test]
    fn long_stills_come_in_parts_and_reach_past_what_shows() {
        let usual = flow(40.0, 1.0, 5.0, 0.4);
        assert_eq!(usual.plan(true, 2.5).steps, 1);
        // 7.4 ms: four parts of the scene, then the camera stage.
        assert_eq!(usual.plan(false, 7.4).steps, 5);
        // A frame is at most one and a half stills from those it is made of.
        assert!(usual.plan(false, 5.0).reach_px >= 40.0 * 0.15 * 1.5);
    }
}
