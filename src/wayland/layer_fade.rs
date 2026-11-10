//! Hyprland skips a layer's fade-in when the layer maps on a monitor showing a
//! fullscreen window, and when the window later leaves fullscreen it brings
//! back only the top layers. A wallpaper started behind a fullscreen window
//! therefore stays at alpha 0 for good, drawn but never shown.
//!
//! Hyprland does recompute a layer's alpha when the layer changes level, so
//! the app moves a stranded layer away and back once nothing covers it. This
//! module only finds the stranded outputs; on other compositors it is inert.

use std::{
    env,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process,
    time::{Duration, Instant},
};

use serde_json::Value;

const CHECK_EVERY: Duration = Duration::from_secs(1);
const SOCKET_TIMEOUT: Duration = Duration::from_millis(100);
const NAMESPACE: &str = "earth-native";

pub(super) struct LayerFadeWatch {
    socket: Option<PathBuf>,
    next_check: Instant,
    /// Outputs that looked stranded at the last check. A layer sits at alpha 0
    /// for an instant as it fades in, so a single sighting proves nothing.
    suspects: Vec<String>,
}

impl LayerFadeWatch {
    pub(super) fn new(now: Instant) -> Self {
        let socket = env::var_os("HYPRLAND_INSTANCE_SIGNATURE").and_then(|signature| {
            let runtime = env::var_os("XDG_RUNTIME_DIR")?;
            Some(PathBuf::from(runtime).join("hypr").join(signature).join(".socket.sock"))
        });
        Self { socket, next_check: now, suspects: Vec::new() }
    }

    /// Output names whose layer has been stranded for two checks in a row.
    pub(super) fn stranded_outputs(&mut self, now: Instant) -> Vec<String> {
        let Some(socket) = self.socket.as_deref() else {
            return Vec::new();
        };
        if now < self.next_check {
            return Vec::new();
        }
        self.next_check = now + CHECK_EVERY;
        let current = query_stranded(socket).unwrap_or_default();
        let (confirmed, suspects) = split_confirmed(current, &self.suspects);
        self.suspects = suspects;
        confirmed
    }
}

/// Separates outputs also seen at the last check from first sightings. A
/// confirmed output leaves the suspects, so a repair restarts its count.
fn split_confirmed(current: Vec<String>, suspects: &[String]) -> (Vec<String>, Vec<String>) {
    current.into_iter().partition(|name| suspects.contains(name))
}

fn request(socket: &Path, command: &str) -> Option<Value> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.write_all(command.as_bytes()).ok()?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).ok()?;
    serde_json::from_slice(&reply).ok()
}

fn query_stranded(socket: &Path) -> Option<Vec<String>> {
    let layers = request(socket, "j/layers")?;
    let mut invisible = invisible_outputs(&layers, process::id());
    if invisible.is_empty() {
        return Some(invisible);
    }
    let monitors = request(socket, "j/monitors")?;
    let workspaces = request(socket, "j/workspaces")?;
    invisible.retain(|name| !has_fullscreen(&monitors, &workspaces, name));
    Some(invisible)
}

/// Outputs where this process's wallpaper layer is at alpha 0.
fn invisible_outputs(layers: &Value, pid: u32) -> Vec<String> {
    let Some(outputs) = layers.as_object() else {
        return Vec::new();
    };
    outputs
        .iter()
        .filter(|(_, output)| {
            let Some(levels) = output.get("levels").and_then(Value::as_object) else {
                return false;
            };
            levels.values().filter_map(Value::as_array).flatten().any(|layer| {
                layer.get("namespace").and_then(Value::as_str) == Some(NAMESPACE)
                    && layer.get("pid").and_then(Value::as_u64) == Some(u64::from(pid))
                    && layer.get("alpha").and_then(Value::as_f64) == Some(0.0)
            })
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// Whether the monitor's visible workspace, or its open special workspace, has
/// a fullscreen window. An unknown monitor counts as covered, so nothing moves.
fn has_fullscreen(monitors: &Value, workspaces: &Value, output: &str) -> bool {
    let Some(monitor) = monitors
        .as_array()
        .and_then(|list| list.iter().find(|m| m.get("name").and_then(Value::as_str) == Some(output)))
    else {
        return true;
    };
    ["activeWorkspace", "specialWorkspace"].iter().any(|key| {
        let Some(name) = monitor
            .get(key)
            .and_then(|workspace| workspace.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            return false;
        };
        workspaces.as_array().is_some_and(|list| {
            list.iter().any(|workspace| {
                workspace.get("name").and_then(Value::as_str) == Some(name)
                    && workspace.get("hasfullscreen").and_then(Value::as_bool) == Some(true)
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn layers(alpha: f64, pid: u32, namespace: &str) -> Value {
        json!({ "DP-1": { "levels": { "0": [
            { "namespace": namespace, "pid": pid, "alpha": alpha }
        ], "2": [] } } })
    }

    fn monitors(active: &str, special: &str) -> Value {
        json!([{ "name": "DP-1",
                 "activeWorkspace": { "name": active },
                 "specialWorkspace": { "name": special } }])
    }

    fn workspaces() -> Value {
        json!([{ "name": "1", "hasfullscreen": true },
               { "name": "9", "hasfullscreen": false },
               { "name": "special:special", "hasfullscreen": true }])
    }

    #[test]
    fn only_our_fully_transparent_layer_counts() {
        assert_eq!(invisible_outputs(&layers(0.0, 7, NAMESPACE), 7), ["DP-1"]);
        assert!(invisible_outputs(&layers(1.0, 7, NAMESPACE), 7).is_empty());
        assert!(invisible_outputs(&layers(0.5, 7, NAMESPACE), 7).is_empty());
        assert!(invisible_outputs(&layers(0.0, 8, NAMESPACE), 7).is_empty());
        assert!(invisible_outputs(&layers(0.0, 7, "side"), 7).is_empty());
    }

    #[test]
    fn a_fullscreen_window_blocks_the_repair_until_it_goes() {
        assert!(has_fullscreen(&monitors("1", ""), &workspaces(), "DP-1"));
        assert!(!has_fullscreen(&monitors("9", ""), &workspaces(), "DP-1"));
        assert!(has_fullscreen(&monitors("9", "special:special"), &workspaces(), "DP-1"));
        assert!(has_fullscreen(&monitors("9", ""), &workspaces(), "HDMI-1"));
    }

    #[test]
    fn two_sightings_are_needed_and_a_repair_starts_the_count_again() {
        let seen = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();

        let (confirmed, suspects) = split_confirmed(seen(&["DP-1"]), &[]);
        assert!(confirmed.is_empty());
        assert_eq!(suspects, ["DP-1"]);

        let (confirmed, suspects) = split_confirmed(seen(&["DP-1", "DP-2"]), &suspects);
        assert_eq!(confirmed, ["DP-1"]);
        assert_eq!(suspects, ["DP-2"]);

        let (confirmed, suspects) = split_confirmed(Vec::new(), &suspects);
        assert!(confirmed.is_empty());
        assert!(suspects.is_empty());
    }
}
