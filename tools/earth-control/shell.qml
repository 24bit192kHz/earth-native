import QtQuick
import Quickshell
import Quickshell.Io

// Entry point for the earth-control panel (SPEC section 5).
// One overlay surface on the controlled monitor, created only while it is wanted:
// control is on, a 6 s peek is running, or the palette/help is open.
// Hidden means no surface at all.
ShellRoot {
    id: root

    EarthClient {
        id: client
    }

    QtObject {
        id: ui

        property bool peeking: false
        property bool paletteOpen: false
        property bool helpOpen: false
    }

    // Monitor used when control is off (peek, palette, help). EARTH_CONTROL_MONITOR overrides it.
    readonly property string defaultMonitor: Quickshell.env("EARTH_CONTROL_MONITOR") || "DP-2"
    readonly property string wantMonitor: client.controlOn ? client.snapshot.control : root.defaultMonitor
    readonly property bool panelWanted: client.controlOn || ui.peeking || ui.paletteOpen || ui.helpOpen

    Timer {
        id: peekTimer
        interval: 6000
        repeat: false
        onTriggered: ui.peeking = false
    }

    // One loader per output; only the one named by wantMonitor gets a panel.
    // Variants re-evaluates when outputs are hotplugged.
    Variants {
        model: Quickshell.screens

        delegate: LazyLoader {
            required property var modelData

            active: root.panelWanted && modelData.name === root.wantMonitor

            component: OverlayPanel {
                client: client
                ui: ui
                targetScreen: modelData
            }
        }
    }

    IpcHandler {
        target: "earth"

        function peek() {
            ui.peeking = true;
            peekTimer.restart();
        }

        function toggle() {
            client.send("control", {"on": !client.controlOn, "monitor": root.wantMonitor}, null);
        }

        function palette() {
            ui.paletteOpen = true;
        }

        // Addition beyond SPEC section 5: opens the key help without a keyboard.
        function help() {
            ui.helpOpen = true;
        }
    }
}
