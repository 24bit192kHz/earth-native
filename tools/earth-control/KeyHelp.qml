import QtQuick
import "Fmt.js" as Fmt

// The keys and gestures (Keys on the panel, or IPC: earth help).
Sheet {
    id: root

    required property var ui
    property var st: ({})

    heading: "Keys and gestures"
    implicitWidth: Theme.s(560)
    visible: ui.helpOpen
    focus: visible

    Component.onCompleted: if (visible) forceActiveFocus()
    onVisibleChanged: if (visible) forceActiveFocus()
    Keys.onEscapePressed: root.ui.helpOpen = false
    Keys.onPressed: event => {
        if (event.text === "?") {
            root.ui.helpOpen = false;
            event.accepted = true;
        }
    }

    Repeater {
        model: [
            ["On the picture", [["Drag, arrows", "Look around, or turn the globe"], ["Scroll, Q E", "Zoom"],
                ["W A S D", "Fly over the ground; with Shift four times as fast"], ["C", "Low orbit or whole globe, at any world"],
                ["R", "Look straight ahead again"], ["Ctrl \u2190 \u2192", "The next world"], ["H", "Home, to the ISS"], ["Esc", "Give the desktop back"]]],
            ["On the ribbon of light", [["Drag", "Move through time"], ["Scroll", "One hour"], ["Click a mark", "Watch that event"]]],
            ["Anywhere", [["Super Alt K", "Search"], ["Super Alt I", "Show this panel for six seconds"]]]
        ]
        delegate: Column {
            id: part
            required property var modelData
            width: root.width - 2 * root.pad
            spacing: Theme.s(3)

            Text {
                text: part.modelData[0]
                color: Theme.faint
                font.family: Theme.face
                font.pixelSize: Theme.small
                bottomPadding: Theme.s(2)
            }
            Repeater {
                model: part.modelData[1]
                delegate: Row {
                    id: line
                    required property var modelData
                    Text {
                        width: Theme.s(130)
                        text: line.modelData[0]
                        color: Theme.sun
                        font.family: Theme.face
                        font.pixelSize: Theme.body
                    }
                    Text {
                        width: root.width - 2 * root.pad - Theme.s(130)
                        text: line.modelData[1]
                        color: Theme.ink
                        font.family: Theme.face
                        font.pixelSize: Theme.body
                        wrapMode: Text.WordWrap
                    }
                }
            }
        }
    }
    Text {
        readonly property var perf: root.st.perf || ({})
        visible: Fmt.isNum(perf.fps)
        text: "Drawing " + Fmt.num(perf.fps, 0) + " pictures a second; the last full one took the GPU " + Fmt.num(perf.gpu_ms, 1) + " ms."
        color: Theme.faint
        font.family: Theme.face
        font.pixelSize: Theme.small
    }
}
