//! The ground as it is today, for the max-realism look: where the north is
//! white, and how much of the summer's green is gone.
//!
//! The ground map is one cloudless composite without snow. The weather
//! pipeline writes `ground-white.bc4` beside its manifest once a day (NOAA IMS,
//! `pipeline/snow_cover.py`); the season comes from the monthly NDVI climate
//! the live look's pipeline uses (`pipeline/surface_state.py`), worked out here
//! because this look keeps none of that pipeline's textures. Either may be
//! missing: the ground then stays the map's summer.

use std::path::{Path, PathBuf};

/// The sidecar's layout of the white map: Lambert's equal-area map of the
/// north from over the pole.
pub const WHITE_LAYOUT: &str = "north-polar-equal-area";
const MONTH_WIDTH: usize = 1440;
const MONTH_HEIGHT: usize = 720;
/// NDVI of ground without green leaves and of a closed canopy, and the green
/// share under which a place is desert (surface_state.py's).
const BARE: f32 = 0.15;
const FULL: f32 = 0.90;
const GREEN_AT_ALL: f32 = 0.10;

fn beside_manifest(manifest: Option<std::ffi::OsString>, name: &str) -> Option<PathBuf> {
    manifest.filter(|path| !path.is_empty()).map(|path| Path::new(&path).with_file_name(name))
}

/// Today's white map, whether it exists or not.
pub fn white_path() -> Option<PathBuf> {
    std::env::var_os("EARTH_NATIVE_GROUND_WHITE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| beside_manifest(std::env::var_os("EARTH_NATIVE_WEATHER_MANIFEST"), "ground-white.bc4"))
}

/// Months since mid-January of some year, 0..12.
fn month_of(unix_day: i64) -> f32 {
    // 10957: 2000-01-01, at the start of a 400-year cycle.
    let day = (unix_day - 10957) as f64;
    let of_year = day.rem_euclid(365.2425);
    ((of_year - 14.7) / 30.436_875).rem_euclid(12.0) as f32
}

/// The share of each cell's greenest month that is gone on `unix_day`, 0..255,
/// on a `width` x `height` equirectangular grid (row 0 = 90N, column 0 = 180W),
/// or `None` when `months` is not the twelve monthly maps.
pub fn gone_green(months: &[u8], unix_day: i64, width: usize, height: usize) -> Option<Vec<u8>> {
    const CELLS: usize = MONTH_WIDTH * MONTH_HEIGHT;
    if months.len() != 12 * CELLS {
        return None;
    }
    // 0 is no data; 1..=255 is NDVI 0..1.
    let green: [f32; 256] = std::array::from_fn(|v| ((v as f32 - 1.0) / 254.0 - BARE).max(0.0).min(FULL - BARE) / (FULL - BARE));
    let month = month_of(unix_day);
    let (first, share) = (month as usize % 12, month.fract());
    let (from, to) = (&months[first * CELLS..][..CELLS], &months[(first + 1) % 12 * CELLS..][..CELLS]);
    let gone: Vec<Option<f32>> = (0..CELLS)
        .map(|cell| {
            let best = (0..12).map(|m| months[m * CELLS + cell]).max().unwrap_or(0);
            (best > 0).then(|| {
                let best = green[usize::from(best)];
                let now = green[usize::from(from[cell])] * (1.0 - share) + green[usize::from(to[cell])] * share;
                if best >= GREEN_AT_ALL { 1.0 - now.min(best) / best } else { 0.0 }
            })
        })
        .collect();
    // The mean of the land in each cell; a cell without any takes its
    // neighbours', so a coast is not greener than the land behind it.
    let span = |i: usize, cells: usize, of: usize| i * of / cells..((i + 1) * of).div_ceil(cells);
    let mean = |values: &mut dyn Iterator<Item = Option<f32>>| {
        let (sum, count) = values.flatten().fold((0.0, 0u32), |(sum, count), v| (sum + v, count + 1));
        (count > 0).then(|| sum / count as f32)
    };
    let mut cells: Vec<Option<f32>> = (0..width * height)
        .map(|i| {
            let (columns, rows) = (span(i % width, width, MONTH_WIDTH), span(i / width, height, MONTH_HEIGHT));
            mean(&mut rows.flat_map(|y| columns.clone().map(move |x| (x, y))).map(|(x, y)| gone[y * MONTH_WIDTH + x]))
        })
        .collect();
    for _ in 0..2 {
        let last = cells.clone();
        for (i, cell) in cells.iter_mut().enumerate().filter(|(_, cell)| cell.is_none()) {
            let (x, y) = (i % width, i / width);
            *cell = mean(&mut (0..9).filter_map(|k| {
                let row = (y + k / 3).checked_sub(1).filter(|row| *row < height)?;
                Some(last[row * width + (x + width + k % 3 - 1) % width])
            }));
        }
    }
    Some(cells.into_iter().map(|cell| (cell.unwrap_or(0.0) * 255.0).round() as u8).collect())
}

/// The season's gone green on `unix_day`, from the installed climate.
pub fn gone_green_on(unix_day: i64, width: usize, height: usize) -> Option<Vec<u8>> {
    let manifest = std::env::var_os("EARTH_NATIVE_WEATHER_MANIFEST").filter(|path| !path.is_empty())?;
    let months = std::fs::read(Path::new(&manifest).parent()?.parent()?.join("climate/ndvi-monthly.u8")).ok()?;
    gone_green(&months, unix_day, width, height)
}

/// The day in the middle of each month of a year (`month_of` is whole then).
#[cfg(target_family = "wasm")]
fn middle_of_month(month: usize) -> i64 {
    10957 + (14.7 + 30.436_875 * month as f64).round() as i64
}

/// `gone_green` in the middle of each month, one after the other: what the
/// web page carries instead of the climate (tools/web-build).
#[cfg(target_family = "wasm")]
pub fn seasons(months: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    Some((0..12).map(|month| gone_green(months, middle_of_month(month), width, height)).collect::<Option<Vec<_>>>()?.concat())
}

/// `gone_green` on `unix_day` out of `seasons`.
#[cfg(target_family = "wasm")]
pub fn gone_green_of(seasons: &[u8], unix_day: i64) -> Option<Vec<u8>> {
    let cells = seasons.len() / 12;
    let month = month_of(unix_day);
    let (first, share) = (month as usize % 12, month.fract());
    let (from, to) = (seasons.get(first * cells..(first + 1) * cells)?, seasons.get((first + 1) % 12 * cells..)?);
    Some(from.iter().zip(to).map(|(from, to)| (f32::from(*from) * (1.0 - share) + f32::from(*to) * share).round() as u8).collect())
}

/// The web page's maps of the snow: the year in this many, each from the chart
/// of its middle day (tools/web-pack).
#[cfg(target_family = "wasm")]
const SNOW_MAPS: usize = 24;

/// Which of them is `unix_day`'s.
#[cfg(target_family = "wasm")]
pub fn snow_map_of(unix_day: i64) -> usize {
    let of_year = ((unix_day - 10957) as f64).rem_euclid(365.2425);
    ((of_year * SNOW_MAPS as f64 / 365.2425) as usize).min(SNOW_MAPS - 1)
}

/// Whether today's snow lies on the ground shown at `scene_unix`: within two
/// weeks of now. The clock may be set to any other day, July among them.
pub fn snow_is_of(scene_unix: i64, now_unix: i64) -> bool {
    (scene_unix - now_unix).abs() < 14 * 86400
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-01-15 and 2026-07-15.
    const JANUARY: i64 = 20468;
    const JULY: i64 = 20649;

    #[test]
    fn the_year_starts_in_the_middle_of_january() {
        for (day, month) in [(JANUARY, 0.0), (JULY, 6.0)] {
            let at = month_of(day);
            assert!((at - month).abs().min(12.0 - (at - month).abs()) < 0.06, "{day}: {at}");
        }
        assert!((0..800).all(|d| (0.0..12.0).contains(&month_of(JANUARY + d))));
    }

    #[test]
    fn winter_takes_the_green_from_the_north_alone() {
        // The north is green (0.9) in July and bare in January, the south the
        // other way round; the equator is evergreen, and column 0 holds no land.
        let mut months = vec![0u8; 12 * MONTH_WIDTH * MONTH_HEIGHT];
        for m in 0..12 {
            let summer = 0.5 - 0.5 * (std::f32::consts::TAU * m as f32 / 12.0).cos();
            for y in 0..MONTH_HEIGHT {
                let ndvi = match y {
                    0..=239 => 0.15 + 0.75 * summer,
                    240..=479 => 0.8,
                    _ => 0.90 - 0.75 * summer,
                };
                months[(m * MONTH_HEIGHT + y) * MONTH_WIDTH + 3..][..MONTH_WIDTH - 3].fill(1 + (ndvi * 254.0).round() as u8);
            }
        }
        let january = gone_green(&months, JANUARY, 512, 256).unwrap();
        let july = gone_green(&months, JULY, 512, 256).unwrap();
        let at = |field: &[u8], y: usize| field[y * 512 + 300];
        assert!(at(&january, 40) > 245 && at(&january, 128) < 3 && at(&january, 220) < 10, "{} {}", at(&january, 40), at(&january, 220));
        assert!(at(&july, 40) < 10 && at(&july, 128) < 3 && at(&july, 220) > 245);
        // The sea beside the land takes the land's season, for the blend.
        assert!(january[40 * 512] > 245);
        assert!(gone_green(&months[1..], JULY, 512, 256).is_none());
    }

    #[test]
    fn todays_snow_does_not_lie_on_another_season() {
        let now = JANUARY * 86400;
        assert!(snow_is_of(now, now) && snow_is_of(now - 5 * 86400, now) && snow_is_of(now + 5 * 86400, now));
        assert!(!snow_is_of(JULY * 86400, now) && !snow_is_of(now - 60 * 86400, now));
    }

    #[test]
    fn the_white_map_lies_beside_the_weather_manifest() {
        let path = beside_manifest(Some("/data/weather/current.json".into()), "ground-white.bc4");
        assert_eq!(path, Some(PathBuf::from("/data/weather/ground-white.bc4")));
        assert_eq!(beside_manifest(Some("".into()), "x"), None);
        // One projection, written down in three places.
        let pipeline = include_str!("../pipeline/snow_cover.py");
        assert!(pipeline.contains(&format!("\"layout\": \"{WHITE_LAYOUT}\"")) && pipeline.contains("WHITE_SOUTH = 22.0"));
        let shader = include_str!("../shaders/unreal_earth.glsl");
        let reach = 22.0_f64.to_radians().cos() / (1.0 + 22.0_f64.to_radians().sin()).sqrt();
        assert!(shader.contains(&format!("const float UNREAL_WHITE_REACH = {reach:.5};")), "{reach:.5}");
    }
}
