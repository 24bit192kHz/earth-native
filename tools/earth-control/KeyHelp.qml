import QtQuick

// Key help card, toggled by ? (IPC: earth help / earth toggle is separate).
Card {
    id: root

    required property var ui

    implicitWidth: Theme.s(420)
    gap: Theme.s(7)
    visible: ui.helpOpen
    focus: visible

    onVisibleChanged: {
        if (visible)
            forceActiveFocus();
    }

    Keys.onEscapePressed: root.ui.helpOpen = false
    Keys.onPressed: event => {
        if (event.text === "?") {
            root.ui.helpOpen = false;
            event.accepted = true;
        }
    }

    Text {
        text: "Keys and gestures"
        color: Theme.ink
        font.family: Theme.sans
        font.pixelSize: Theme.fontLarge
        font.weight: Font.DemiBold
    }
    Rectangle {
        width: parent.width
        height: 1
        color: Theme.hairline
    }
    Repeater {
        model: [
            ["?", "Show or hide this help"],
            ["/", "Search, while the panel has focus"],
            ["Ctrl K", "The same"],
            ["Super Alt K", "Open search from anywhere"],
            ["Super Alt I", "Show the panel for 6 seconds"],
            ["Esc", "Close search, help or the calendar"],
            ["Enter", "Run the selected item"],
            ["\u2191  \u2193", "Move the selection"],
            ["Go to date", "Pick on a calendar, or type a date in search"],
            ["Drag timeline", "Scrub time"],
            ["Wheel on timeline", "Step one hour"],
            ["Click a bead", "Watch that event"],
            ["Live / Max", "Switch between realtime clouds and 80K max realism"]
        ]
        delegate: Item {
            id: line
            required property var modelData
            width: root.width - 2 * root.pad
            height: Theme.s(24)

            // The key, as a key cap.
            Rectangle {
                anchors.left: parent.left
                anchors.verticalCenter: parent.verticalCenter
                width: cap.implicitWidth + Theme.s(14)
                height: Theme.s(21)
                radius: Theme.s(6)
                color: Theme.inset
                border.width: 1
                border.color: Theme.hairline

                Text {
                    id: cap
                    anchors.centerIn: parent
                    text: line.modelData[0]
                    color: Theme.ink
                    font.family: Theme.sans
                    font.pixelSize: Theme.fontSmall
                    font.weight: Font.Medium
                }
            }
            Text {
                anchors.left: parent.left
                anchors.leftMargin: Theme.s(142)
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                text: line.modelData[1]
                color: Theme.dim
                font.family: Theme.sans
                font.pixelSize: Theme.fontSmall
                elide: Text.ElideRight
            }
        }
    }
}
