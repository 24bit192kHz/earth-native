//! Locates the installed texture pack and exports the per-map variables the
//! loaders read, so `earth-native start` runs without a launcher script.
//!
//! Search order: `$EARTH_NATIVE_DATA_DIR`, `$XDG_DATA_HOME/earth-native`,
//! `~/.local/share/earth-native`, `<exe>/../share/earth-native`,
//! `/usr/local/share/earth-native`, `/usr/share/earth-native`. A data dir
//! holds `active.json` (naming its texture set, default `textures`). The
//! weather pipeline's `weather/current.json` is always looked for in the
//! user's data dir, wherever the textures came from. Variables that are
//! already set are never overridden.

use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// (variable, file stem, extensions in preference order)
const MAPS: &[(&str, &str, &[&str])] = &[
    ("EARTH_NATIVE_DAY_COLOR_EAST", "day-east", &["bc3", "bgra"]),
    ("EARTH_NATIVE_DAY_COLOR_WEST", "day-west", &["bc3", "bgra"]),
    ("EARTH_NATIVE_NIGHT_EMISSION", "night", &["bc4", "bgra"]),
    ("EARTH_NATIVE_SURFACE_NORMAL_EAST", "normal-east", &["bgra"]),
    ("EARTH_NATIVE_SURFACE_NORMAL_WEST", "normal-west", &["bgra"]),
    ("EARTH_NATIVE_HEIGHT", "height", &["bc4", "bgra"]),
    ("EARTH_NATIVE_RELIEF", "relief", &["bc5"]),
    ("EARTH_NATIVE_MOON", "moon", &["bc1", "bgra"]),
    ("EARTH_NATIVE_MOON_RELIEF", "moon-relief", &["bc5"]),
    ("EARTH_NATIVE_MOON_HEIGHT", "moon-height", &["bc4"]),
    ("EARTH_NATIVE_MERCURY", "mercury", &["bc1", "bgra"]),
    ("EARTH_NATIVE_VENUS", "venus", &["bc1", "bgra"]),
    ("EARTH_NATIVE_MARS", "mars", &["bc1", "bgra"]),
    ("EARTH_NATIVE_JUPITER", "jupiter", &["bc1", "bgra"]),
    ("EARTH_NATIVE_SATURN", "saturn", &["bgra", "bc1"]),
    ("EARTH_NATIVE_SATURN_RING", "saturn-ring", &["bgra"]),
    ("EARTH_NATIVE_URANUS", "uranus", &["bgra", "bc1"]),
    ("EARTH_NATIVE_NEPTUNE", "neptune", &["bgra", "bc1"]),
    ("EARTH_NATIVE_CLOUDS_A", "clouds", &["bc4"]),
    ("EARTH_NATIVE_CLOUDS_BA", "cloud-empty", &["bgra"]),
    ("EARTH_NATIVE_DESERT_CLOUD_MASK", "desert", &["bgra"]),
    ("EARTH_NATIVE_CLOUD_HEIGHT", "cloud-empty", &["bgra"]),
    ("EARTH_NATIVE_TILING_NOISE", "tiling-noise", &["bgra"]),
    ("EARTH_NATIVE_STAR_PANORAMA", "stars", &["bc1", "bgra"]),
];

fn candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = env::var_os("EARTH_NATIVE_DATA_DIR") {
        paths.push(PathBuf::from(dir));
    }
    #[cfg(windows)]
    paths.extend(local_app_data());
    if let Some(dir) = env::var_os("XDG_DATA_HOME") {
        paths.push(PathBuf::from(dir).join("earth-native"));
    }
    if let Some(home) = env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".local/share/earth-native"));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(prefix) = exe.parent().and_then(Path::parent) {
            paths.push(prefix.join("share/earth-native"));
        }
    }
    paths.push(PathBuf::from("/usr/local/share/earth-native"));
    paths.push(PathBuf::from("/usr/share/earth-native"));
    paths
}

/// The user's own data directory, whether it exists yet or not: the order of
/// `DATA` in pipeline/data_pipeline.py (empty values are unset).
pub fn user_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    if env::var_os("EARTH_NATIVE_DATA_DIR").is_none_or(|dir| dir.is_empty()) {
        return local_app_data();
    }
    user_data_dir_from(|name| env::var_os(name))
}

/// `%LOCALAPPDATA%\earth-native`: textures, settings, log and lock. Windows
/// lets no other user read there.
#[cfg(windows)]
pub fn local_app_data() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA").filter(|dir| !dir.is_empty()).map(|dir| PathBuf::from(dir).join("earth-native"))
}

fn user_data_dir_from(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name| var(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    var("EARTH_NATIVE_DATA_DIR")
        .or_else(|| var("XDG_DATA_HOME").map(|dir| dir.join("earth-native")))
        .or_else(|| var("HOME").map(|home| home.join(".local/share/earth-native")))
}

pub fn texture_dir(data_dir: &Path) -> PathBuf {
    let name = std::fs::read(data_dir.join("active.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| value.get("textures")?.as_str().map(str::to_owned))
        .filter(|name| !name.contains('/') && !name.starts_with('.'))
        .unwrap_or_else(|| "textures".to_owned());
    data_dir.join(name)
}

/// `path` when the map is there, plain or as `path.zst` (packed_file.rs).
fn with_sidecar(path: PathBuf) -> Option<PathBuf> {
    crate::packed_file::exists_with_sidecar(&path).then_some(path)
}

/// Export the texture pack's variables; returns the texture directory used.
pub fn configure_environment() -> Option<PathBuf> {
    if env::var_os("EARTH_NATIVE_NASA_DATA").is_some() {
        return None; // A launcher already configured everything explicitly.
    }
    let (data_dir, textures) = candidates().into_iter().find_map(|dir| {
        let textures = texture_dir(&dir);
        with_sidecar(textures.join("day-east.bc3"))
            .or_else(|| with_sidecar(textures.join("day-east.bgra")))
            .map(|_| (dir, textures))
    })?;
    // SAFETY (single-threaded): runs at startup before any thread is spawned.
    env::set_var("EARTH_NATIVE_NASA_DATA", &textures);
    let clouds_ok = ["clouds.bc4", "clouds-tail.bc4"].iter().any(|name| with_sidecar(textures.join(name)).is_some());
    if clouds_ok && env::var_os("EARTH_NATIVE_CLOUDS_A").is_none() {
        env::set_var("EARTH_NATIVE_NASA_CLOUDS", "1");
    }
    // The static virtual texture streams the finest levels of the night
    // lights, NASA cloud map and relief (tools/earth-bake static-vt); their
    // resident maps are then only the small tails. Without all three tails
    // the full maps load as before.
    let static_vt = textures.join("earth-static.earthvt");
    let tails = ["night-tail.bc4", "clouds-tail.bc4", "relief-tail.bc5"];
    let use_static = static_vt.is_file()
        && tails.iter().all(|tail| with_sidecar(textures.join(tail)).is_some())
        && env::var_os("EARTH_NATIVE_STATIC_VT").is_none();
    if use_static {
        env::set_var("EARTH_NATIVE_STATIC_VT", &static_vt);
    }
    for (variable, stem, extensions) in MAPS {
        if env::var_os(variable).is_some() {
            continue;
        }
        let find = |stem: &str| {
            extensions.iter().find_map(|extension| with_sidecar(textures.join(format!("{stem}.{extension}"))))
        };
        // With the streamed container only the tails; without it the full
        // map, or on the small texture set the tail alone (10 km a texel).
        let tail = || find(&format!("{stem}-tail"));
        let path = match (*stem, use_static) {
            ("night" | "clouds" | "relief", true) => tail(),
            ("night" | "clouds" | "relief", false) => find(stem).or_else(tail),
            _ => find(stem),
        };
        if let Some(path) = path {
            env::set_var(variable, path);
        }
    }
    // The 500 m Blue Marble virtual texture: the month's own composite
    // (snow, vegetation and sea ice follow the season) if baked, else the
    // nearest baked month, else any.
    if env::var_os("EARTH_NATIVE_EARTHVT").is_none() {
        let mut names: Vec<String> = months_nearest_first(current_month())
            .map(|month| format!("earth-day-{month:02}.earthvt"))
            .collect();
        names.push("earth-day.earthvt".to_owned());
        if let Some(path) = names.iter().flat_map(|name| [textures.join(name), data_dir.join("vt").join(name)])
            .find(|path| path.is_file())
        {
            env::set_var("EARTH_NATIVE_EARTHVT", path);
        }
    }
    // The moons' and small bodies' ephemerides (pipeline/ephemeris_kit.py).
    if env::var_os(crate::ephemeris::EPHEMERIS_ENV).is_none() {
        let file = textures.join("ephemeris.bin");
        if file.is_file() {
            env::set_var(crate::ephemeris::EPHEMERIS_ENV, file);
        }
    }
    // Point at the weather feed's manifest even before it exists, so a feed
    // started later is picked up by `earth-native weather reload`.
    if env::var_os("EARTH_NATIVE_WEATHER_MANIFEST").is_none() {
        env::set_var("EARTH_NATIVE_WEATHER_MANIFEST", weather_manifest(&data_dir, |name| env::var_os(name)));
    }
    Some(textures)
}

/// The weather pipeline always writes to the user's data dir, even when the
/// texture pack comes from a system prefix such as `/usr/share`.
/// Falls back to the texture pack's dir only when no home is known.
fn weather_manifest(data_dir: &Path, var: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    user_data_dir_from(var).unwrap_or_else(|| data_dir.to_owned()).join("weather/current.json")
}

/// UTC calendar month (1-12) of the system clock.
fn current_month() -> u32 {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() / 86_400) as i64;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    (if mp < 10 { mp + 3 } else { mp - 9 }) as u32
}

/// All twelve months ordered by seasonal distance from `month`: the month
/// itself, the next, the previous, two ahead, two back, and so on.
fn months_nearest_first(month: u32) -> impl Iterator<Item = u32> {
    (0..12i32).map(move |step| {
        let offset = if step % 2 == 1 { (step + 1) / 2 } else { -(step / 2) };
        (month as i32 - 1 + offset).rem_euclid(12) as u32 + 1
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn month_is_in_range() {
        assert!((1..=12).contains(&super::current_month()));
    }

    #[test]
    fn weather_manifest_is_where_the_pipeline_writes() {
        use std::{ffi::OsString, path::Path};
        let system = Path::new("/usr/share/earth-native");
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| OsString::from(value))
        };
        let home = super::weather_manifest(system, env(&[("HOME", "/home/u")]));
        assert_eq!(home, Path::new("/home/u/.local/share/earth-native/weather/current.json"));
        let xdg = super::weather_manifest(system, env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/x")]));
        assert_eq!(xdg, Path::new("/x/earth-native/weather/current.json"));
        let empty_xdg = super::weather_manifest(system, env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "")]));
        assert_eq!(empty_xdg, home);
        let explicit = super::weather_manifest(system,
            env(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/x"), ("EARTH_NATIVE_DATA_DIR", "/data")]));
        assert_eq!(explicit, Path::new("/data/weather/current.json"));
        assert_eq!(super::weather_manifest(system, env(&[])), system.join("weather/current.json"));
    }

    #[test]
    fn months_are_tried_nearest_first() {
        let order: Vec<u32> = super::months_nearest_first(1).collect();
        assert_eq!(order, [1, 2, 12, 3, 11, 4, 10, 5, 9, 6, 8, 7]);
        let mut sorted = super::months_nearest_first(9).collect::<Vec<_>>();
        sorted.sort();
        assert_eq!(sorted, (1..=12).collect::<Vec<_>>());
    }
}
