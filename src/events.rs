//! Astronomical events: solar and lunar eclipses, moon phases, equinoxes and
//! solstices, and Mercury/Venus transits of the Sun.
//!
//! All times are Unix seconds (UTC) as `f64`. Every event is returned as an
//! [`Event`], which can be serialised to the JSON shape used by the wire
//! protocol (docs/CONTROL.md, `events`) with [`Event::to_json`].
//!
//! The calculations come from Astronomy Engine through the
//! `astronomy-engine-bindings` crate.

use std::collections::VecDeque;

use astronomy_engine_bindings as ffi;
use serde_json::json;

/// Unix time of 2000-01-01 12:00 UTC (J2000 epoch).
const UNIX_AT_J2000: f64 = 946_728_000.0;

/// Seconds in one day.
const SECONDS_PER_DAY: f64 = 86_400.0;

/// Half a day in seconds. Used to search for the local view of an eclipse
/// that starts a little before the global peak.
const HALF_DAY_SECONDS: f64 = 43_200.0;

/// Every kind this module can produce, in a fixed order.
const ALL_KINDS: [&str; 5] = [
    "solar_eclipse",
    "lunar_eclipse",
    "moon_phase",
    "season",
    "transit",
];

/// One astronomical event.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// One of `solar_eclipse`, `lunar_eclipse`, `moon_phase`, `season`, `transit`.
    pub kind: String,
    /// Peak time (for eclipses, the instant of greatest eclipse) as Unix seconds.
    pub unix: f64,
    /// Short human-readable name, such as "Total solar eclipse".
    pub title: String,
    /// Extra detail, such as the place of greatest eclipse and its duration.
    /// Empty for moon phases and seasons.
    pub detail: String,
    /// Finer classification, such as `total`, `full` or `march_equinox`.
    pub subtype: String,
    /// Latitude in degrees north, if the event has a place.
    pub lat: Option<f64>,
    /// Longitude in degrees east, if the event has a place.
    pub lon: Option<f64>,
    /// Start of the event as Unix seconds, if known.
    pub start: Option<f64>,
    /// End of the event as Unix seconds, if known.
    pub end: Option<f64>,
}

impl Event {
    /// Serialises the event as a single-line JSON object. Missing values are
    /// written as `null`.
    pub fn to_json(&self) -> String {
        json!({
            "kind": self.kind,
            "unix": self.unix,
            "title": self.title,
            "detail": self.detail,
            "subtype": self.subtype,
            "lat": self.lat,
            "lon": self.lon,
            "start": self.start,
            "end": self.end,
        })
        .to_string()
    }
}

/// Returns the next `count` events at or after `from_unix`, across the given
/// kinds, sorted by time.
///
/// `kinds` may hold any of the five kind names. Unknown names are ignored, and
/// an empty slice selects every kind.
pub fn next_events(from_unix: f64, count: usize, kinds: &[&str]) -> Vec<Event> {
    if count == 0 {
        return Vec::new();
    }
    // Each kind contributes at most `count` events. The merged list is then
    // sorted and cut to `count`, which gives the right overall answer.
    let mut all = Vec::new();
    for kind in selected_kinds(kinds) {
        all.extend(collect_kind(kind, from_unix, f64::INFINITY, count));
    }
    sort_and_truncate(&mut all, count);
    all
}

/// Returns every event whose peak time lies in `[from_unix, to_unix]`, across
/// the given kinds, sorted by time. An empty `kinds` slice selects every kind.
pub fn events_between(from_unix: f64, to_unix: f64, kinds: &[&str]) -> Vec<Event> {
    if !(to_unix >= from_unix) {
        return Vec::new();
    }
    let mut all = Vec::new();
    for kind in selected_kinds(kinds) {
        all.extend(collect_kind(kind, from_unix, to_unix, usize::MAX));
    }
    sort_and_truncate(&mut all, usize::MAX);
    all
}

/// Finds the next solar eclipse that is visible from the given place, at or
/// after `from_unix`. Returns `None` if the search fails.
///
/// The event's `unix` is the peak as seen from that place. `lat` and `lon` are
/// the observer's position. `start` and `end` are the first and last contact
/// times of the partial phase.
pub fn local_solar_eclipse(lat: f64, lon: f64, from_unix: f64) -> Option<Event> {
    let observer = observer_at(lat, lon);
    let found = unsafe { ffi::Astronomy_SearchLocalSolarEclipse(time_at(from_unix), observer) };
    if found.status != ffi::astro_status_t_ASTRO_SUCCESS
        || found.kind == ffi::astro_eclipse_kind_t_ECLIPSE_NONE
    {
        return None;
    }
    Some(local_solar_event(lat, lon, &found))
}

// ---------------------------------------------------------------------------
// Dispatch and merging
// ---------------------------------------------------------------------------

/// Turns the caller's kind list into a clean list of known kinds. An empty
/// input means all kinds. Duplicates are removed, and the result is in
/// canonical order.
fn selected_kinds(kinds: &[&str]) -> Vec<&'static str> {
    let wanted: Vec<&str> = if kinds.is_empty() {
        ALL_KINDS.to_vec()
    } else {
        kinds.to_vec()
    };
    let mut out = Vec::new();
    for known in ALL_KINDS {
        if wanted.contains(&known) {
            out.push(known);
        }
    }
    out
}

/// Collects events of one kind with peak time in `[from, to]`, at most `limit`.
fn collect_kind(kind: &str, from: f64, to: f64, limit: usize) -> Vec<Event> {
    match kind {
        "solar_eclipse" => walk(solar_stepper(from), from, to, limit),
        "lunar_eclipse" => walk(lunar_stepper(from), from, to, limit),
        "moon_phase" => walk(moon_stepper(from), from, to, limit),
        "season" => walk(season_stepper(from), from, to, limit),
        "transit" => {
            // Mercury and Venus are searched separately, then merged.
            let mut both = walk(
                transit_stepper(ffi::astro_body_t_BODY_MERCURY, from),
                from,
                to,
                limit,
            );
            both.extend(walk(
                transit_stepper(ffi::astro_body_t_BODY_VENUS, from),
                from,
                to,
                limit,
            ));
            sort_and_truncate(&mut both, limit);
            both
        }
        _ => Vec::new(),
    }
}

/// Pulls events from `step` until it fails, runs past `to`, or `limit` events
/// have been kept. Events before `from` are skipped.
fn walk(mut step: impl FnMut() -> Option<Event>, from: f64, to: f64, limit: usize) -> Vec<Event> {
    let mut out = Vec::new();
    let mut last = f64::NEG_INFINITY;
    while out.len() < limit {
        let Some(event) = step() else { break };
        // The library must move strictly forward in time. If it does not, stop
        // rather than loop forever.
        if event.unix <= last {
            break;
        }
        last = event.unix;
        if event.unix > to {
            break;
        }
        if event.unix >= from {
            out.push(event);
        }
    }
    out
}

fn sort_and_truncate(events: &mut Vec<Event>, limit: usize) {
    events.sort_by(|a, b| a.unix.total_cmp(&b.unix));
    events.truncate(limit);
}

// ---------------------------------------------------------------------------
// Per-kind steppers. Each returns a closure that gives the next event each time
// it is called, starting at `from`.
// ---------------------------------------------------------------------------

/// Global solar eclipses. The first call searches forward from `from`. Later
/// calls continue from the previous peak.
fn solar_stepper(from: f64) -> impl FnMut() -> Option<Event> {
    let mut prev: Option<ffi::astro_global_solar_eclipse_t> = None;
    move || {
        let found = match &prev {
            None => unsafe { ffi::Astronomy_SearchGlobalSolarEclipse(time_at(from)) },
            Some(p) => unsafe { ffi::Astronomy_NextGlobalSolarEclipse(p.peak) },
        };
        if found.status != ffi::astro_status_t_ASTRO_SUCCESS {
            return None;
        }
        let event = global_solar_event(&found);
        prev = Some(found);
        Some(event)
    }
}

/// Lunar eclipses, including penumbral ones.
fn lunar_stepper(from: f64) -> impl FnMut() -> Option<Event> {
    let mut prev: Option<ffi::astro_lunar_eclipse_t> = None;
    move || {
        let found = match &prev {
            None => unsafe { ffi::Astronomy_SearchLunarEclipse(time_at(from)) },
            Some(p) => unsafe { ffi::Astronomy_NextLunarEclipse(p.peak) },
        };
        if found.status != ffi::astro_status_t_ASTRO_SUCCESS {
            return None;
        }
        let event = lunar_event(&found);
        prev = Some(found);
        Some(event)
    }
}

/// The four principal lunar phases, in time order.
fn moon_stepper(from: f64) -> impl FnMut() -> Option<Event> {
    let mut prev: Option<ffi::astro_moon_quarter_t> = None;
    move || {
        let found = match prev {
            None => unsafe { ffi::Astronomy_SearchMoonQuarter(time_at(from)) },
            Some(p) => unsafe { ffi::Astronomy_NextMoonQuarter(p) },
        };
        if found.status != ffi::astro_status_t_ASTRO_SUCCESS {
            return None;
        }
        let event = moon_event(&found);
        prev = Some(found);
        Some(event)
    }
}

/// Equinoxes and solstices. These come one year at a time, so the stepper
/// keeps a short queue of the current year's four events.
fn season_stepper(from: f64) -> impl FnMut() -> Option<Event> {
    // Begin one year early so no season near `from` is missed. The walk
    // drops anything before `from`.
    let mut year = year_of(from) - 1;
    let mut queue: VecDeque<Event> = VecDeque::new();
    move || {
        loop {
            if let Some(event) = queue.pop_front() {
                return Some(event);
            }
            let seasons = unsafe { ffi::Astronomy_Seasons(year) };
            if seasons.status != ffi::astro_status_t_ASTRO_SUCCESS {
                return None;
            }
            year += 1;
            queue.extend(season_events(&seasons));
        }
    }
}

/// Transits of one inner planet (Mercury or Venus) across the Sun.
fn transit_stepper(body: ffi::astro_body_t, from: f64) -> impl FnMut() -> Option<Event> {
    let mut prev: Option<ffi::astro_transit_t> = None;
    move || {
        let found = match &prev {
            None => unsafe { ffi::Astronomy_SearchTransit(body, time_at(from)) },
            Some(p) => unsafe { ffi::Astronomy_NextTransit(body, p.peak) },
        };
        if found.status != ffi::astro_status_t_ASTRO_SUCCESS {
            return None;
        }
        let event = transit_event(body, &found);
        prev = Some(found);
        Some(event)
    }
}

// ---------------------------------------------------------------------------
// Event builders
// ---------------------------------------------------------------------------

/// Builds a global solar eclipse event from the library's greatest-eclipse data.
fn global_solar_event(e: &ffi::astro_global_solar_eclipse_t) -> Event {
    let peak = unix_of(e.peak);
    let (title, subtype) = solar_names(e.kind);
    let place = fmt_latlon(e.latitude, e.longitude);
    // Only total and annular eclipses have a duration of totality. For those,
    // a local search at the greatest point gives the length of the totality.
    let detail = match (
        subtype,
        totality_at(e.latitude, e.longitude, peak),
    ) {
        ("total" | "annular", Some(seconds)) => {
            format!("greatest eclipse {place}, {}", fmt_duration(seconds))
        }
        _ => format!("greatest eclipse {place}"),
    };
    Event {
        kind: "solar_eclipse".to_string(),
        unix: peak,
        title: title.to_string(),
        detail,
        subtype: subtype.to_string(),
        lat: Some(e.latitude),
        lon: Some(e.longitude),
        // The global search does not give contact times, so these stay empty.
        start: None,
        end: None,
    }
}

/// Builds a solar eclipse event seen from one observer.
fn local_solar_event(lat: f64, lon: f64, e: &ffi::astro_local_solar_eclipse_t) -> Event {
    let (title, subtype) = solar_names(e.kind);
    let altitude = e.peak.altitude;
    let sun = if altitude >= 0.0 {
        format!("sun {:.0} deg up at peak", altitude)
    } else {
        format!("sun {:.0} deg down at peak", -altitude)
    };
    let detail = match (subtype, totality_seconds(e)) {
        ("total" | "annular", Some(seconds)) => {
            format!("local eclipse, {sun}, totality {}", fmt_duration(seconds))
        }
        _ => format!("local eclipse, {sun}"),
    };
    Event {
        kind: "solar_eclipse".to_string(),
        unix: unix_of(e.peak.time),
        title: title.to_string(),
        detail,
        subtype: subtype.to_string(),
        // For a local event, the place is the observer.
        lat: Some(lat),
        lon: Some(lon),
        start: Some(unix_of(e.partial_begin.time)),
        end: Some(unix_of(e.partial_end.time)),
    }
}

/// Builds a lunar eclipse event. `start` and `end` are the first and last
/// penumbral contacts, from the penumbral semi-duration.
fn lunar_event(e: &ffi::astro_lunar_eclipse_t) -> Event {
    let peak = unix_of(e.peak);
    let penumbral_half = e.sd_penum * 60.0;
    let (title, subtype, detail) = match e.kind {
        ffi::astro_eclipse_kind_t_ECLIPSE_TOTAL => (
            "Total lunar eclipse",
            "total",
            format!(
                "{:.0}% of disc in umbra, totality {}",
                e.obscuration * 100.0,
                fmt_duration(2.0 * e.sd_total * 60.0)
            ),
        ),
        ffi::astro_eclipse_kind_t_ECLIPSE_PARTIAL => (
            "Partial lunar eclipse",
            "partial",
            format!(
                "{:.0}% of disc in umbra, partial phase {}",
                e.obscuration * 100.0,
                fmt_duration(2.0 * e.sd_partial * 60.0)
            ),
        ),
        _ => (
            "Penumbral lunar eclipse",
            "penumbral",
            format!(
                "penumbral only, penumbral phase {}",
                fmt_duration(2.0 * penumbral_half)
            ),
        ),
    };
    Event {
        kind: "lunar_eclipse".to_string(),
        unix: peak,
        title: title.to_string(),
        detail,
        subtype: subtype.to_string(),
        lat: None,
        lon: None,
        start: Some(peak - penumbral_half),
        end: Some(peak + penumbral_half),
    }
}

/// Builds a moon phase event from a lunar quarter. Quarter 0 is new moon, 1 is
/// first quarter, 2 is full moon and 3 is last quarter.
fn moon_event(q: &ffi::astro_moon_quarter_t) -> Event {
    let (title, subtype) = match q.quarter {
        0 => ("New moon", "new"),
        1 => ("First quarter moon", "first_quarter"),
        2 => ("Full moon", "full"),
        _ => ("Last quarter moon", "last_quarter"),
    };
    simple_event("moon_phase", unix_of(q.time), title, subtype)
}

/// Builds the four season events for one year.
fn season_events(s: &ffi::astro_seasons_t) -> Vec<Event> {
    vec![
        simple_event(
            "season",
            unix_of(s.mar_equinox),
            "March equinox",
            "march_equinox",
        ),
        simple_event(
            "season",
            unix_of(s.jun_solstice),
            "June solstice",
            "june_solstice",
        ),
        simple_event(
            "season",
            unix_of(s.sep_equinox),
            "September equinox",
            "september_equinox",
        ),
        simple_event(
            "season",
            unix_of(s.dec_solstice),
            "December solstice",
            "december_solstice",
        ),
    ]
}

/// Builds a transit event. `start` and `end` are the first and last contact
/// times of the transit.
fn transit_event(body: ffi::astro_body_t, t: &ffi::astro_transit_t) -> Event {
    let (title, subtype) = if body == ffi::astro_body_t_BODY_MERCURY {
        ("Transit of Mercury", "mercury")
    } else {
        ("Transit of Venus", "venus")
    };
    let start = unix_of(t.start);
    let end = unix_of(t.finish);
    Event {
        kind: "transit".to_string(),
        unix: unix_of(t.peak),
        title: title.to_string(),
        detail: format!(
            "duration {}, centres {:.1}' apart at peak",
            fmt_duration(end - start),
            t.separation
        ),
        subtype: subtype.to_string(),
        lat: None,
        lon: None,
        start: Some(start),
        end: Some(end),
    }
}

/// Builds an event that has only a kind, a time, a title and a subtype.
fn simple_event(kind: &str, unix: f64, title: &str, subtype: &str) -> Event {
    Event {
        kind: kind.to_string(),
        unix,
        title: title.to_string(),
        detail: String::new(),
        subtype: subtype.to_string(),
        lat: None,
        lon: None,
        start: None,
        end: None,
    }
}

// ---------------------------------------------------------------------------
// Helpers for eclipse classification and duration
// ---------------------------------------------------------------------------

/// Maps a solar eclipse kind to its title and subtype. Only total and annular
/// eclipses are named as such. Everything else is called partial.
fn solar_names(kind: ffi::astro_eclipse_kind_t) -> (&'static str, &'static str) {
    match kind {
        ffi::astro_eclipse_kind_t_ECLIPSE_TOTAL => ("Total solar eclipse", "total"),
        ffi::astro_eclipse_kind_t_ECLIPSE_ANNULAR => ("Annular solar eclipse", "annular"),
        _ => ("Partial solar eclipse", "partial"),
    }
}

/// Length of totality or annularity, in seconds, for a local solar eclipse.
/// Returns `None` if this observer does not see a total or annular phase.
fn totality_seconds(e: &ffi::astro_local_solar_eclipse_t) -> Option<f64> {
    match e.kind {
        ffi::astro_eclipse_kind_t_ECLIPSE_TOTAL | ffi::astro_eclipse_kind_t_ECLIPSE_ANNULAR => {
            Some(unix_of(e.total_end.time) - unix_of(e.total_begin.time))
        }
        _ => None,
    }
}

/// Length of totality or annularity, in seconds, at the given place, for the
/// eclipse whose peak is at `peak_unix`. Returns `None` if the place does not
/// see totality or annularity.
fn totality_at(lat: f64, lon: f64, peak_unix: f64) -> Option<f64> {
    // Start the local search half a day before the peak. This finds the eclipse
    // that peaks nearest to the global peak.
    let found = unsafe {
        ffi::Astronomy_SearchLocalSolarEclipse(
            time_at(peak_unix - HALF_DAY_SECONDS),
            observer_at(lat, lon),
        )
    };
    if found.status != ffi::astro_status_t_ASTRO_SUCCESS {
        return None;
    }
    totality_seconds(&found)
}

// ---------------------------------------------------------------------------
// Time, place and text helpers
// ---------------------------------------------------------------------------

/// Converts Unix seconds to Astronomy Engine time.
fn time_at(unix: f64) -> ffi::astro_time_t {
    unsafe { ffi::Astronomy_TimeFromDays((unix - UNIX_AT_J2000) / SECONDS_PER_DAY) }
}

/// Converts Astronomy Engine time to Unix seconds.
fn unix_of(t: ffi::astro_time_t) -> f64 {
    t.ut * SECONDS_PER_DAY + UNIX_AT_J2000
}

/// Approximate calendar year of a Unix time. It may be off by one near a year
/// boundary, which is why callers start one year early.
fn year_of(unix: f64) -> i32 {
    (2000.0 + (unix - UNIX_AT_J2000) / SECONDS_PER_DAY / 365.2425).floor() as i32
}

/// An observer at sea level at the given place.
fn observer_at(lat: f64, lon: f64) -> ffi::astro_observer_t {
    ffi::astro_observer_t {
        latitude: lat,
        longitude: lon,
        height: 0.0,
    }
}

/// Formats a place as, for example, "25.5N 33.2E" or "65.2N 25.2W".
fn fmt_latlon(lat: f64, lon: f64) -> String {
    let ns = if lat < 0.0 { 'S' } else { 'N' };
    let ew = if lon < 0.0 { 'W' } else { 'E' };
    format!("{:.1}{} {:.1}{}", lat.abs(), ns, lon.abs(), ew)
}

/// Formats a duration as "6m23s", or as "1h12m" when it is an hour or more.
fn fmt_duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as i64;
    if total >= 3600 {
        format!("{}h{:02}m", total / 3600, (total % 3600) / 60)
    } else {
        format!("{}m{:02}s", total / 60, total % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_format_matches_spec_example() {
        assert_eq!(fmt_duration(383.0), "6m23s");
        assert_eq!(fmt_duration(4320.0), "1h12m");
        assert_eq!(fmt_duration(59.4), "0m59s");
    }

    #[test]
    fn place_format_uses_compass_letters() {
        assert_eq!(fmt_latlon(25.5, 33.2), "25.5N 33.2E");
        assert_eq!(fmt_latlon(65.2, -25.2), "65.2N 25.2W");
        assert_eq!(fmt_latlon(-33.9, -70.6), "33.9S 70.6W");
    }

    #[test]
    fn unix_and_astronomy_time_round_trip() {
        // 2000-01-01 12:00 UTC is the J2000 epoch.
        let t = time_at(UNIX_AT_J2000);
        assert!(t.ut.abs() < 1e-9);
        let back = unix_of(time_at(1_800_000_000.0));
        assert!((back - 1_800_000_000.0).abs() < 1e-3);
    }

    #[test]
    fn json_has_all_keys_and_nulls() {
        let e = simple_event("moon_phase", 1_000_000_000.0, "Full moon", "full");
        let v: serde_json::Value = serde_json::from_str(&e.to_json()).unwrap();
        assert_eq!(v["kind"], "moon_phase");
        assert_eq!(v["subtype"], "full");
        assert_eq!(v["unix"], 1_000_000_000.0);
        assert!(v["lat"].is_null());
        assert!(v["lon"].is_null());
        assert!(v["start"].is_null());
        assert!(v["end"].is_null());
    }

    #[test]
    fn selected_kinds_handles_empty_unknown_and_duplicates() {
        assert_eq!(selected_kinds(&[]).len(), 5);
        assert!(selected_kinds(&["bogus"]).is_empty());
        assert_eq!(selected_kinds(&["season", "season"]), vec!["season"]);
    }
}
