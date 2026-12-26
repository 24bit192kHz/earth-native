//! Where there is no Hyprland to ask (see hypr_ipc.rs).

use std::path::{Path, PathBuf};

use serde_json::Value;

pub(super) fn socket_path() -> Option<PathBuf> {
    None
}

pub(super) fn request(_socket: &Path, _command: &str) -> Option<Value> {
    None
}

pub(super) fn watch_events(_changed: impl Fn() -> bool + Send + 'static) -> bool {
    false
}
