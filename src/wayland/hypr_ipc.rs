//! Hyprland's request socket: one JSON question, one JSON answer. Used by
//! `layer_fade` and `visibility`; on other compositors there is no socket.
//! And its event socket: one line the moment a workspace, a window or a
//! fullscreen state changes, so the wallpaper is drawn again at once when
//! it comes into view instead of at the next poll.

use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::Value;

/// A compositor that does not answer in this time is treated as silent.
pub(super) const SOCKET_TIMEOUT: Duration = Duration::from_millis(100);

/// The request socket of the Hyprland instance this session runs in.
pub(super) fn socket_path() -> Option<PathBuf> {
    let signature = env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime).join("hypr").join(signature).join(".socket.sock"))
}

/// `None`: no answer, or not JSON.
pub(super) fn request(socket: &Path, command: &str) -> Option<Value> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.write_all(command.as_bytes()).ok()?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).ok()?;
    serde_json::from_slice(&reply).ok()
}

/// The event socket of the same instance: a line `name>>data` per event.
fn event_socket_path() -> Option<PathBuf> {
    socket_path().map(|path| path.with_file_name(".socket2.sock"))
}

/// Whether an event can change what shows of the wallpaper: a workspace,
/// window, layer or monitor coming, going, moving or changing its cover.
/// (Focus, titles and the like cannot.)
pub(super) fn changes_what_shows(line: &str) -> bool {
    let name = line.split(">>").next().unwrap_or("");
    matches!(name,
        "workspace" | "workspacev2" | "focusedmon" | "focusedmonv2" | "activespecial" | "activespecialv2"
        | "moveworkspace" | "moveworkspacev2" | "destroyworkspace" | "destroyworkspacev2"
        | "openwindow" | "closewindow" | "movewindow" | "movewindowv2" | "fullscreen" | "changefloatingmode"
        | "pin" | "minimized" | "togglegroup" | "moveintogroup" | "moveoutofgroup"
        | "openlayer" | "closelayer" | "monitoradded" | "monitoraddedv2" | "monitorremoved" | "monitorremovedv2")
}

/// Calls `changed` from a thread of its own whenever such an event arrives,
/// until it returns false. False when this is not a Hyprland session.
pub(super) fn watch_events(changed: impl Fn() -> bool + Send + 'static) -> bool {
    let Some(path) = event_socket_path() else {
        return false;
    };
    std::thread::Builder::new().name("hyprland-events".into()).spawn(move || loop {
        if let Ok(stream) = UnixStream::connect(&path) {
            let mut reader = BufReader::new(stream);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if changes_what_shows(String::from_utf8_lossy(&line).trim_end()) && !changed() {
                            return;
                        }
                    }
                }
            }
        }
        // The compositor went away or is restarting: look again in a while.
        std::thread::sleep(Duration::from_secs(3));
    }).is_ok()
}

#[cfg(test)]
mod tests {
    use super::changes_what_shows;

    #[test]
    fn only_events_that_can_uncover_the_wallpaper_wake_it() {
        for line in ["workspace>>3", "workspacev2>>3,3", "activespecial>>special:special,DP-2", "closewindow>>55d1c0e0a2b0",
                     "openwindow>>55d1c0e0a2b0,3,kitty,kitty", "fullscreen>>0", "movewindowv2>>55d1c0e0a2b0,4,4",
                     "changefloatingmode>>55d1c0e0a2b0,1", "monitoraddedv2>>1,DP-2,LG"] {
            assert!(changes_what_shows(line), "{line}");
        }
        for line in ["activewindow>>kitty,zsh", "activewindowv2>>55d1c0e0a2b0", "windowtitle>>55d1c0e0a2b0",
                     "activelayout>>keyboard,English (US)", "submap>>resize", "urgent>>55d1c0e0a2b0", "", "workspace"] {
            assert_eq!(changes_what_shows(line), line == "workspace", "{line}");
        }
    }
}
