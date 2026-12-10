//! Hyprland skips a layer's fade-in when the layer maps on a monitor showing a
//! fullscreen window, and when the window later leaves fullscreen it brings
//! back only the top layers. A wallpaper started behind a fullscreen window
//! therefore stays at alpha 0 for good, drawn but never shown.
//!
//! Hyprland does recompute a layer's alpha when the layer changes level, so
//! the app moves a stranded layer away and back once nothing covers it. This
//! module only finds the stranded outputs; on other compositors it is inert.
//!
//! The control panel (tools/earth-control, its own process) is a bottom
//! layer too and strands the same way: taken into control, or restarted,
//! while a fullscreen window shows, it stayed invisible ("no UI at all",
//! 2026-11-10). It cannot see its own alpha, so this module looks for it as
//! well and the app tells the panel to map its surface afresh (the state's
//! `panel_remap` count).

use std::{
    path::{Path, PathBuf},
    process,
    time::{Duration, Instant},
};

use serde_json::Value;

use super::hypr_ipc::{request, socket_path};

const CHECK_EVERY: Duration = Duration::from_secs(1);
/// Back off blocking Hyprland `j/layers` checks once all layers are healthy;
/// compositor events immediately re-arm via `arm_now`.
const CHECK_IDLE: Duration = Duration::from_secs(5);
const NAMESPACE: &str = "earth-native";
const PANEL_NAMESPACE: &str = "earth-control";
/// The panel gets this long to map afresh before it is asked again.
const PANEL_RETRY: Duration = Duration::from_secs(5);

pub(super) struct LayerFadeWatch {
    socket: Option<PathBuf>,
    next_check: Instant,
    /// Outputs that looked stranded at the last check. A layer sits at alpha 0
    /// for an instant as it fades in, so a single sighting proves nothing.
    suspects: Vec<String>,
    /// The same for the control panel's layer, and when it was last asked
    /// to map afresh.
    panel_suspects: Vec<String>,
    panel_asked: Option<Instant>,
    panel_stranded: bool,
}

impl LayerFadeWatch {
    pub(super) fn new(now: Instant) -> Self {
        Self { socket: socket_path(), next_check: now, suspects: Vec::new(), panel_suspects: Vec::new(), panel_asked: None, panel_stranded: false }
    }

    pub(super) fn arm_now(&mut self, now: Instant) {
        self.next_check = now;
    }

    /// Output names whose layer has been stranded for two checks in a row.
    pub(super) fn stranded_outputs(&mut self, now: Instant) -> Vec<String> {
        let Some(socket) = self.socket.as_deref() else {
            return Vec::new();
        };
        if now < self.next_check {
            return Vec::new();
        }
        // No answer is not "nothing is stranded": the count carries on.
        let Some((current, panel)) = query_stranded(socket) else {
            self.next_check = now + CHECK_EVERY;
            return Vec::new();
        };
        let (confirmed, suspects) = split_confirmed(current, &self.suspects);
        self.suspects = suspects;
        let (panel_confirmed, panel_suspects) = split_confirmed(panel, &self.panel_suspects);
        self.panel_suspects = panel_suspects;
        self.next_check = now + if self.suspects.is_empty() && self.panel_suspects.is_empty() { CHECK_IDLE } else { CHECK_EVERY };
        if !panel_confirmed.is_empty() && self.panel_asked.is_none_or(|at| now.duration_since(at) >= PANEL_RETRY) {
            self.panel_asked = Some(now);
            self.panel_stranded = true;
        }
        confirmed
    }

    /// The control panel's layer has been stranded for two checks in a row
    /// (reported once; again after `PANEL_RETRY` if it still is).
    pub(super) fn take_panel_stranded(&mut self) -> bool {
        std::mem::take(&mut self.panel_stranded)
    }
}

/// Separates outputs also seen at the last check from first sightings. A
/// confirmed output leaves the suspects, so a repair restarts its count.
fn split_confirmed(current: Vec<String>, suspects: &[String]) -> (Vec<String>, Vec<String>) {
    current.into_iter().partition(|name| suspects.contains(name))
}

/// Outputs whose wallpaper layer, and outputs whose control panel layer, is
/// at alpha 0 with no fullscreen window to explain it.
fn query_stranded(socket: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let layers = request(socket, "j/layers")?;
    let mut invisible = invisible_outputs(&layers, NAMESPACE, Some(process::id()));
    let mut panel = invisible_outputs(&layers, PANEL_NAMESPACE, None);
    if invisible.is_empty() && panel.is_empty() {
        return Some((invisible, panel));
    }
    let monitors = request(socket, "j/monitors")?;
    let workspaces = request(socket, "j/workspaces")?;
    invisible.retain(|name| !has_fullscreen(&monitors, &workspaces, name));
    panel.retain(|name| !has_fullscreen(&monitors, &workspaces, name));
    Some((invisible, panel))
}

/// Outputs where a layer of this namespace (and process, if given) is at alpha 0.
fn invisible_outputs(layers: &Value, namespace: &str, pid: Option<u32>) -> Vec<String> {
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
                layer.get("namespace").and_then(Value::as_str) == Some(namespace)
                    && pid.is_none_or(|pid| layer.get("pid").and_then(Value::as_u64) == Some(u64::from(pid)))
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
        assert_eq!(invisible_outputs(&layers(0.0, 7, NAMESPACE), NAMESPACE, Some(7)), ["DP-1"]);
        assert!(invisible_outputs(&layers(1.0, 7, NAMESPACE), NAMESPACE, Some(7)).is_empty());
        assert!(invisible_outputs(&layers(0.5, 7, NAMESPACE), NAMESPACE, Some(7)).is_empty());
        assert!(invisible_outputs(&layers(0.0, 8, NAMESPACE), NAMESPACE, Some(7)).is_empty());
        assert!(invisible_outputs(&layers(0.0, 7, "side"), NAMESPACE, Some(7)).is_empty());
        // The control panel is another process: any pid, its own namespace.
        assert_eq!(invisible_outputs(&layers(0.0, 99, PANEL_NAMESPACE), PANEL_NAMESPACE, None), ["DP-1"]);
        assert!(invisible_outputs(&layers(1.0, 99, PANEL_NAMESPACE), PANEL_NAMESPACE, None).is_empty());
        assert!(invisible_outputs(&layers(0.0, 7, NAMESPACE), PANEL_NAMESPACE, None).is_empty());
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
