import QtQuick
import Quickshell
import Quickshell.Io

// Entry point for the earth-control panel (SPEC section 5).
// One overlay surface on the controlled monitor, created only while it is wanted:
// control is on, a 6 s peek is running, or the palette/help is open.
// Hidden means no surface at all.
ShellRoot {
    id: root

    // Ids differ from OverlayPanel's property names: "client: client" in
    // its component would bind the property to itself (undefined).
    EarthClient {
        id: earthClient
    }

    QtObject {
        id: uiState

        property bool peeking: false
        property bool paletteOpen: false
        property bool pickerOpen: false
        property bool helpOpen: false
        property real summonedAt: 0
        readonly property bool summoned: paletteOpen || pickerOpen || helpOpen

        // One sheet at a time.
        function summon(sheet) {
            paletteOpen = sheet === "palette";
            pickerOpen = sheet === "date";
            helpOpen = sheet === "help";
            summonedAt = Date.now();
        }
        function dismiss() {
            summon("");
            peeking = false;
        }
    }

    // Taking the monitor or giving it back puts away whatever is open: a
    // sheet must never outlive the key that brought the panel. (Word of the
    // monitor being taken comes late: a sheet asked for since then stays.)
    Connections {
        target: earthClient
        function onControlOnChanged() {
            if (!earthClient.controlOn || Date.now() - uiState.summonedAt > 3000)
                uiState.dismiss();
        }
    }

    // Monitor used when control is off (peek, palette, help). EARTH_CONTROL_MONITOR overrides it;
    // otherwise falls back to the first connected output so the panel works on any monitor setup.
    readonly property string envMonitor: Quickshell.env("EARTH_CONTROL_MONITOR") || ""
    readonly property string defaultMonitor: {
        if (envMonitor.length > 0)
            return envMonitor;
        return Quickshell.screens.length > 0 ? Quickshell.screens[0].name : "";
    }
    readonly property string wantMonitor: earthClient.controlOn ? earthClient.snapshot.control : root.defaultMonitor
    readonly property bool panelWanted: earthClient.controlOn || uiState.peeking || uiState.paletteOpen || uiState.helpOpen || uiState.pickerOpen

    // Hyprland leaves a bottom layer at alpha 0 when it maps while a
    // fullscreen window shows, and never brings it back: the panel was there
    // and invisible. The renderer watches for that and raises panel_remap in
    // its state; the surface is then dropped and made again (a fresh map,
    // with nothing fullscreen, fades in).
    property bool remapping: false
    property int remapSeen: -1
    readonly property int remapCount: earthClient.hasState && earthClient.snapshot.panel_remap !== undefined
        ? earthClient.snapshot.panel_remap : -1
    onRemapCountChanged: {
        if (remapCount < 0)
            return;
        if (remapSeen >= 0 && remapCount !== remapSeen) {
            remapping = true;
            remapTimer.restart();
        }
        remapSeen = remapCount;
    }
    Timer {
        id: remapTimer
        interval: 150
        repeat: false
        onTriggered: root.remapping = false
    }

    Timer {
        id: peekTimer
        interval: 6000
        repeat: false
        onTriggered: uiState.peeking = false
    }

    // One loader per output; only the one named by wantMonitor gets a panel.
    // Variants re-evaluates when outputs are hotplugged.
    Variants {
        model: Quickshell.screens

        delegate: LazyLoader {
            required property var modelData

            active: root.panelWanted && !root.remapping && modelData.name === root.wantMonitor

            component: OverlayPanel {
                client: earthClient
                ui: uiState
                targetScreen: modelData
            }
        }
    }

    IpcHandler {
        target: "earth"

        function peek() {
            uiState.peeking = true;
            peekTimer.restart();
        }

        function toggle() {
            earthClient.send("control", {"on": !earthClient.controlOn, "monitor": root.wantMonitor}, null);
        }

        function palette() {
            uiState.summon("palette");
        }

        function date() {
            uiState.summon("date");
        }

        // Addition beyond SPEC section 5: opens the key help without a keyboard.
        function help() {
            uiState.summon("help");
        }

        function clouds() {
            earthClient.send("clouds", {"look": "toggle"}, null);
        }
    }
}
