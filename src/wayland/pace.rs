//! When each output's next frame is due.
//!
//! A timer that asks for "20 frames a second" cannot make even motion: the
//! frames land on whichever refresh comes next, and drift against it. Here
//! an output's frames are held for a whole number of its own refreshes, each
//! committed at the same point of a refresh, and drawn for the moment it
//! will be on screen. The compositor says when frames really appeared
//! (wp_presentation): that keeps the grid on the monitor's own clock, and it
//! is what `status` counts, not how often a frame was attempted.
//!
//! Times are seconds on one monotonic clock (`Clock`).

use std::{collections::VecDeque, time::Instant};

/// A frame is handed over this far into a refresh: early enough to be drawn
/// and composed for the next one, late enough to be past the last.
const COMMIT_PHASE: f64 = 0.15;
/// How long the compositor needs from there until the frame is on screen
/// (refreshes). Only its steadiness matters, not its value.
const TO_SCREEN: f64 = 0.85;
/// How far each report moves the refresh grid toward itself. A monitor's
/// page flips agree to a few microseconds; a nested or virtual one's do not.
const FOLLOW: f64 = 0.1;
/// The refresh assumed until the monitor's own is known.
const DEFAULT_REFRESH: f64 = 1.0 / 60.0;
/// Shown frames remembered for `status`.
const REMEMBERED: usize = 256;

/// The app's monotonic clock, in seconds from its start.
#[derive(Clone, Copy, Debug)]
pub(super) struct Clock {
    zero: Instant,
    /// The compositor's clock at `zero`: what presentation times count from.
    zero_presented: f64,
}

impl Clock {
    pub fn new() -> Self {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut clock = Self { zero: Instant::now(), zero_presented: f64::NAN };
        #[cfg(unix)]
        clock.presented_on(libc::CLOCK_MONOTONIC);
        clock
    }

    /// Presentation times count on this clock of the system's.
    #[cfg(unix)]
    pub fn presented_on(&mut self, id: libc::clockid_t) {
        let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `time` is a valid timespec to write to.
        let known = unsafe { libc::clock_gettime(id, &mut time) } == 0;
        let now = time.tv_sec as f64 + time.tv_nsec as f64 * 1.0e-9;
        self.zero_presented = if known { now - self.zero.elapsed().as_secs_f64() } else { f64::NAN };
    }

    pub fn seconds(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.zero).as_secs_f64()
    }

    /// A presentation time on this clock.
    pub fn from_presented(&self, seconds: u64, nanoseconds: u32) -> f64 {
        seconds as f64 - self.zero_presented + f64::from(nanoseconds) * 1.0e-9
    }
}

/// One output's frames.
#[derive(Debug)]
pub(super) struct Pace {
    /// Seconds a refresh takes.
    refresh: f64,
    /// A moment the monitor refreshed; None before the first is known.
    anchor: Option<f64>,
    /// Refreshes each frame is held for.
    hold: u32,
    /// When to commit the next frame; None: at once (the first, or after a
    /// pause).
    next: Option<f64>,
    /// When the last frames appeared.
    shown: VecDeque<f64>,
    /// Frames asked for, and those the compositor or the GPU was not ready
    /// for or that never appeared.
    pub asked: u64,
    pub missed: u64,
}

impl Pace {
    pub fn new(refresh: Option<f64>) -> Self {
        Self {
            refresh: refresh.filter(|r| (0.001..0.1).contains(r)).unwrap_or(DEFAULT_REFRESH),
            anchor: None,
            hold: 1,
            next: None,
            shown: VecDeque::with_capacity(REMEMBERED),
            asked: 0,
            missed: 0,
        }
    }

    /// The rate nearest `wanted` whose frames all last equally long.
    pub fn choose_rate(&mut self, wanted: f64) {
        self.hold = self.refreshes(wanted).round().clamp(1.0, 1000.0) as u32;
    }

    /// The same, but the last choice is kept a little past halfway to the
    /// next: a rate that swings around that point must not flicker from one
    /// to the other.
    pub fn set_rate(&mut self, wanted: f64) {
        if (self.refreshes(wanted) - f64::from(self.hold)).abs() > 0.6 {
            self.choose_rate(wanted);
        }
    }

    /// The refreshes a frame of that rate lasts.
    fn refreshes(&self, rate: f64) -> f64 {
        1.0 / (rate.max(1.0) * self.refresh)
    }

    /// Frames a second this output is given.
    pub fn rate(&self) -> f64 {
        1.0 / (f64::from(self.hold) * self.refresh)
    }

    /// When the next frame is to be committed.
    pub fn due(&self, now: f64) -> f64 {
        self.next.unwrap_or(now)
    }

    /// A frame is committed now: the moment it will be seen at. Schedules
    /// the next one, whole refreshes later.
    pub fn commit(&mut self, now: f64) -> f64 {
        // The commit point at or before now (a timer fires a little late,
        // sometimes a little early).
        let phase = self.commit_point();
        let point = phase + ((now - phase) / self.refresh + 0.25).floor() * self.refresh;
        // Late by under half a frame: keep to the old beat. More: the
        // refreshes missed are gone, and so is the beat.
        let hold = f64::from(self.hold) * self.refresh;
        let next = match self.next {
            Some(planned) if (now - planned).abs() < 0.5 * hold => self.on_grid(planned) + hold,
            _ => point + hold,
        };
        self.next = Some(next);
        self.asked += 1;
        next - hold + (COMMIT_PHASE + TO_SCREEN) * self.refresh
    }

    /// One of the moments frames are committed at, a refresh apart.
    fn commit_point(&self) -> f64 {
        self.anchor.unwrap_or(0.0) + COMMIT_PHASE * self.refresh
    }

    /// The commit point nearest `at`.
    fn on_grid(&self, at: f64) -> f64 {
        let phase = self.commit_point();
        phase + ((at - phase) / self.refresh).round() * self.refresh
    }

    /// The compositor showed one of this output's frames at `at`.
    pub fn appeared(&mut self, at: f64, refresh: Option<f64>) {
        if !at.is_finite() {
            return;
        }
        // One frame may answer twice (a question that waited for it).
        if self.shown.back().is_some_and(|last| at - last < 1.0e-4) {
            return;
        }
        if let Some(refresh) = refresh.filter(|r| (0.001..0.1).contains(r)) {
            self.refresh = refresh;
        }
        self.anchor = Some(match self.anchor {
            None => at,
            Some(anchor) => {
                let refreshes = (at - anchor) / self.refresh;
                at - (refreshes - refreshes.round()) * self.refresh * (1.0 - FOLLOW)
            }
        });
        if self.shown.len() == REMEMBERED {
            self.shown.pop_front();
        }
        self.shown.push_back(at);
    }

    /// Nothing shows for now: the next frame is due the moment something
    /// does, and the pause is no gap between frames.
    pub fn rest(&mut self) {
        self.next = None;
        self.shown.clear();
    }

    /// Frames a second that appeared over the last seconds, and the longest
    /// one stayed (ms).
    pub fn seen(&self, now: f64) -> Option<(f64, f64)> {
        let recent = || self.shown.iter().filter(|&&at| now - at < 4.0);
        let count = recent().count();
        let first = recent().next()?;
        let last = self.shown.back()?;
        if count < 2 || last <= first {
            return None;
        }
        let longest = recent().zip(recent().skip(1)).map(|(a, b)| b - a).fold(0.0, f64::max);
        Some(((count - 1) as f64 / (last - first), longest * 1000.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R240: f64 = 1.0 / 239.964;

    /// Commits when due, a little late each time, and reports each frame as
    /// seen at the refresh after: the moments the frames were drawn for.
    fn run(pace: &mut Pace, frames: usize, late: impl Fn(usize) -> f64) -> Vec<f64> {
        let mut now = 5.0;
        (0..frames).map(|i| {
            now = pace.due(now).max(now) + late(i);
            let at = pace.commit(now);
            let seen = ((now / R240).floor() + 1.0) * R240;
            pace.appeared(seen, Some(R240));
            at
        }).collect()
    }

    #[cfg(unix)]
    #[test]
    fn frames_are_timed_by_the_clock_the_compositor_names() {
        let mut clock = Clock::new();
        for id in [libc::CLOCK_MONOTONIC, libc::CLOCK_REALTIME] {
            clock.presented_on(id);
            let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: `time` is a valid timespec to write to.
            assert_eq!(unsafe { libc::clock_gettime(id, &mut time) }, 0);
            let at = clock.from_presented(time.tv_sec as u64, time.tv_nsec as u32);
            assert!((at - clock.seconds(Instant::now())).abs() < 0.01, "{id}: {at}");
        }
        // One this system does not have: no grid from it, and no harm.
        clock.presented_on(12_345);
        let mut pace = Pace::new(None);
        pace.appeared(clock.from_presented(5, 0), None);
        assert!(pace.anchor.is_none());
    }

    #[test]
    fn frames_are_held_for_equally_many_refreshes() {
        let mut pace = Pace::new(Some(R240));
        pace.set_rate(60.0);
        // Up to 0.4 ms late, unevenly.
        let times = run(&mut pace, 400, |i| 1.0e-4 * ((i * 7) % 5) as f64);
        for pair in times.windows(2).skip(4) {
            assert!((pair[1] - pair[0] - 4.0 * R240).abs() < 1.0e-5, "{}", (pair[1] - pair[0]) / R240);
        }
        assert!((pace.rate() - 59.99).abs() < 0.01);
        let (fps, longest) = pace.seen(times.last().unwrap() + 0.01).unwrap();
        assert!((fps - 59.99).abs() < 0.3 && longest < 4.1 * R240 * 1000.0, "{fps} {longest}");
    }

    #[test]
    fn a_late_frame_skips_whole_refreshes_and_the_beat_goes_on() {
        let mut pace = Pace::new(Some(R240));
        pace.set_rate(60.0);
        // Frame 200 comes 30 ms late.
        let times = run(&mut pace, 400, |i| if i == 200 { 0.030 } else { 0.0 });
        for (i, pair) in times.windows(2).enumerate().skip(4) {
            let refreshes = (pair[1] - pair[0]) / R240;
            assert!((refreshes - refreshes.round()).abs() < 1.0e-3, "frame {i}: {refreshes}");
            if i != 199 {
                assert_eq!(refreshes.round(), 4.0, "frame {i}");
            }
        }
        let gap = (times[200] - times[199]) / R240;
        assert!((10.5..12.5).contains(&gap), "{gap}");
    }

    #[test]
    fn a_rate_between_two_steps_does_not_flicker() {
        let mut pace = Pace::new(Some(R240));
        pace.set_rate(48.0);
        assert_eq!(pace.hold, 5);
        // 53.3 fps is the middle of 60 and 48.
        for wanted in [52.5, 54.0, 53.0, 54.4, 51.0, 54.4] {
            pace.set_rate(wanted);
            assert_eq!(pace.hold, 5, "{wanted}");
        }
        pace.set_rate(60.0);
        assert_eq!(pace.hold, 4);
        // Not faster than the monitor, and any refresh works.
        let mut slow = Pace::new(Some(1.0 / 59.95));
        slow.set_rate(120.0);
        assert_eq!(slow.hold, 1);
        // 100 Hz has no 60: 50, not the 100 it starts from.
        let mut odd = Pace::new(Some(1.0 / 99.943));
        odd.set_rate(60.0);
        assert!((odd.rate() - 49.97).abs() < 0.01);
    }

    #[test]
    fn unsteady_reports_do_not_shake_the_beat() {
        // A nested desktop: refreshes reported up to 2 ms off.
        let refresh = 1.0 / 60.0;
        let mut pace = Pace::new(Some(refresh));
        pace.set_rate(60.0);
        let mut now = 3.0;
        let mut times = Vec::new();
        for i in 0..600 {
            now = pace.due(now).max(now);
            times.push(pace.commit(now));
            let off = 0.002 * (((i * 7) % 11) as f64 / 5.0 - 1.0);
            pace.appeared(((now / refresh).floor() + 1.0) * refresh + off, Some(refresh));
        }
        for pair in times[100..].windows(2) {
            assert!((pair[1] - pair[0] - refresh).abs() < 0.0006, "{}", pair[1] - pair[0]);
        }
    }

    #[test]
    fn a_pause_is_not_a_gap() {
        let mut pace = Pace::new(Some(R240));
        pace.set_rate(60.0);
        run(&mut pace, 50, |_| 0.0);
        pace.rest();
        assert_eq!(pace.due(100.0), 100.0);
        assert!(pace.seen(100.0).is_none());
        let at = pace.commit(100.0);
        assert!((at - 100.0).abs() < 2.0 * R240);
        assert!((pace.due(100.0) - 100.0 - 4.0 * R240).abs() < 1.1 * R240);
    }
}
