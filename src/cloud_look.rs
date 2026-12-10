//! Switch between synced live satellite clouds (`Live`) and standalone
//! IncredibleEarth80K max-realism clouds, lighting, and aurora (`Unreal`).

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

pub const CLOUD_LOOK_ENV: &str = "EARTH_NATIVE_CLOUD_LOOK";
pub const CLOUD_LOOK_FILE_ENV: &str = "EARTH_NATIVE_CLOUD_LOOK_FILE";
const STATE_FILE: &str = "cloud-look";
const UNREAL_DIR: &str = "unreal";
const CLOUDS_FILE: &str = "unreal-clouds.bc4";
const AUX_FILE: &str = "unreal-aux.bgra";

/// Which Earth look is active.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CloudLook {
    #[default]
    Live,
    Unreal,
}

/// The two baked IncredibleEarth80K textures required by `CloudLook::Unreal`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnrealAssets {
    pub clouds_bc4: PathBuf,
    pub aux_bgra: PathBuf,
}

impl CloudLook {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Unreal => "unreal",
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Live => Self::Unreal,
            Self::Unreal => Self::Live,
        }
    }

    /// Parse a persisted or JSON look name.
    pub fn parse_strict(raw: &str) -> Option<Self> {
        match raw.trim() {
            "live" => Some(Self::Live),
            "unreal" => Some(Self::Unreal),
            _ => None,
        }
    }

    /// Parse a CLI or interactive look argument (accepts friendly aliases).
    pub fn parse_action(raw: &str, current: Self) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "live" | "realtime" | "real-time" => Some(Self::Live),
            "unreal" | "max" | "max-realism" | "realism" => Some(Self::Unreal),
            "toggle" => Some(current.toggled()),
            _ => None,
        }
    }
}

/// Resolve the state file path (`EARTH_NATIVE_CLOUD_LOOK_FILE` overrides
/// `<data_dir>/cloud-look`, e.g. for isolated E2E tests).
pub fn state_file_path(data_dir: &Path) -> PathBuf {
    std::env::var_os(CLOUD_LOOK_FILE_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir.join(STATE_FILE))
}

/// Resolve the startup look: `EARTH_NATIVE_CLOUD_LOOK` overrides `<state_file>`.
pub fn load_look(data_dir: &Path, env_override: Option<OsString>) -> CloudLook {
    load_look_at(&state_file_path(data_dir), env_override)
}

pub fn load_look_at(state_path: &Path, env_override: Option<OsString>) -> CloudLook {
    if let Some(raw) = env_override.and_then(|v| v.into_string().ok()) {
        if let Some(look) = CloudLook::parse_action(&raw, CloudLook::Live) {
            return look;
        }
    }
    fs::read_to_string(state_path)
        .ok()
        .and_then(|raw| CloudLook::parse_strict(&raw))
        .unwrap_or(CloudLook::Live)
}

/// Persist the selected look atomically.
pub fn save_look(data_dir: &Path, look: CloudLook) -> io::Result<()> {
    save_look_at(&state_file_path(data_dir), look)
}

pub fn save_look_at(target: &Path, look: CloudLook) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = target.with_extension("tmp");
    fs::write(&temp, look.as_str())?;
    fs::rename(&temp, target)
}

fn has_sidecar(path: &Path) -> bool {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(".json");
    path.is_file() && Path::new(&sidecar).is_file()
}

/// Locate the baked IncredibleEarth80K cloud and auxiliary mask textures.
/// Checks `data_dir/unreal` first, then the standard user data directory so
/// isolated runs with a custom `EARTH_NATIVE_DATA_DIR` can still resolve them
/// if installed beside the texture pack.
pub fn locate_unreal_assets(data_dir: &Path, fallback_dir: Option<&Path>) -> Option<UnrealAssets> {
    let candidates = std::iter::once(data_dir).chain(fallback_dir);
    for root in candidates {
        let dir = root.join(UNREAL_DIR);
        let clouds_bc4 = dir.join(CLOUDS_FILE);
        let aux_bgra = dir.join(AUX_FILE);
        if has_sidecar(&clouds_bc4) && has_sidecar(&aux_bgra) {
            return Some(UnrealAssets { clouds_bc4, aux_bgra });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "earth-native-cloud-look-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    #[test]
    fn parse_action_accepts_canonical_aliases_and_toggle() {
        assert_eq!(CloudLook::parse_action("live", CloudLook::Unreal), Some(CloudLook::Live));
        assert_eq!(CloudLook::parse_action("realtime", CloudLook::Unreal), Some(CloudLook::Live));
        assert_eq!(CloudLook::parse_action("unreal", CloudLook::Live), Some(CloudLook::Unreal));
        assert_eq!(CloudLook::parse_action("max", CloudLook::Live), Some(CloudLook::Unreal));
        assert_eq!(CloudLook::parse_action("max-realism", CloudLook::Live), Some(CloudLook::Unreal));
        assert_eq!(CloudLook::parse_action("toggle", CloudLook::Live), Some(CloudLook::Unreal));
        assert_eq!(CloudLook::parse_action("toggle", CloudLook::Unreal), Some(CloudLook::Live));
        assert_eq!(CloudLook::parse_action("bogus", CloudLook::Live), None);
    }

    #[test]
    fn save_and_load_look_round_trips_and_respects_env_override() {
        let dir = temp_dir("roundtrip");
        assert_eq!(load_look(&dir, None), CloudLook::Live);
        save_look(&dir, CloudLook::Unreal).expect("save unreal");
        assert_eq!(load_look(&dir, None), CloudLook::Unreal);
        assert_eq!(load_look(&dir, Some(OsString::from("live"))), CloudLook::Live);
        save_look(&dir, CloudLook::Live).expect("save live");
        assert_eq!(load_look(&dir, None), CloudLook::Live);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locate_unreal_assets_requires_both_files_and_sidecars() {
        let dir = temp_dir("assets");
        assert!(locate_unreal_assets(&dir, None).is_none());
        let unreal = dir.join("unreal");
        fs::create_dir_all(&unreal).expect("mkdir unreal");
        for name in ["unreal-clouds.bc4", "unreal-clouds.bc4.json", "unreal-aux.bgra"] {
            fs::write(unreal.join(name), b"{}").expect("write partial asset");
        }
        assert!(locate_unreal_assets(&dir, None).is_none());
        fs::write(unreal.join("unreal-aux.bgra.json"), b"{}").expect("write aux sidecar");
        let found = locate_unreal_assets(&dir, None).expect("assets present");
        assert_eq!(found.clouds_bc4, unreal.join("unreal-clouds.bc4"));
        assert_eq!(found.aux_bgra, unreal.join("unreal-aux.bgra"));
        let _ = fs::remove_dir_all(&dir);
    }
}
