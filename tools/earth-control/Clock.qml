import QtQuick
import "Fmt.js" as Fmt

// When: the moment shown, over the ribbon's marker, and how time runs.
Column {
    id: root

    required property var client
    required property var ui
    property var st: ({})
    property double shownUnix: 0
    property bool dragging: false
    readonly property var tm: st.time || ({})
    readonly property bool live: tm.mode === "live" && !dragging
    readonly property bool paused: tm.mode === "paused"
    readonly property double nowUnix: st.unix && tm.mode === "live" ? st.unix : wall.now

    spacing: Theme.s(4)

    Timer {
        id: wall
        property double now: Date.now() / 1000
        interval: 1000
        repeat: true
        running: true
        onTriggered: now = Date.now() / 1000
    }

    Row {
        anchors.horizontalCenter: parent.horizontalCenter
        spacing: Theme.s(14)

        Row {
            anchors.verticalCenter: parent.verticalCenter
            layoutDirection: Qt.RightToLeft
            width: Theme.s(250)
            Word {
                label: "1 h back"
                quiet: true
                onClicked: root.client.send("time", {"step": -3600}, null)
            }
            Word {
                label: "Pick a date"
                quiet: true
                onClicked: {
                    root.ui.paletteOpen = false;
                    root.ui.pickerOpen = true;
                }
            }
        }
        Text {
            anchors.verticalCenter: parent.verticalCenter
            width: Theme.s(96)
            horizontalAlignment: Text.AlignHCenter
            text: Fmt.clockHM(root.shownUnix)
            color: root.live ? Theme.ink : Theme.sun
            font.family: Theme.face
            font.bold: true
            font.pixelSize: Theme.clock
        }
        Row {
            anchors.verticalCenter: parent.verticalCenter
            width: Theme.s(250)
            Word {
                label: "1 h ahead"
                quiet: true
                onClicked: root.client.send("time", {"step": 3600}, null)
            }
            Word {
                label: root.paused ? "Run" : "Pause"
                quiet: true
                onClicked: root.client.send("time", {"mode": root.paused ? "play" : "pause"}, null)
            }
            Repeater {
                model: [60, 600, 3600]
                delegate: Word {
                    required property int modelData
                    label: modelData + "×"
                    quiet: true
                    active: root.tm.mode === "running" && Math.abs(root.tm.rate - modelData) < 0.5
                    // Pressed again it goes back to the normal pace.
                    onClicked: root.client.send("time", {"rate": active ? 1 : modelData}, null)
                }
            }
        }
    }
    Row {
        anchors.horizontalCenter: parent.horizontalCenter
        height: Theme.s(24)
        spacing: Theme.s(4)

        Text {
            anchors.verticalCenter: parent.verticalCenter
            text: Fmt.daySentence(root.shownUnix, root.nowUnix, root.live, root.paused)
            color: Theme.dim
            font.family: Theme.face
            font.pixelSize: Theme.body
        }
        Word {
            visible: !root.live
            anchors.verticalCenter: parent.verticalCenter
            implicitHeight: Theme.s(24)
            label: "Back to now"
            onClicked: root.client.send("time", {"mode": "live"}, null)
        }
    }
}
