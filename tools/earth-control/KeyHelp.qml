import QtQuick

// Key help card, toggled by ? (IPC: earth help / earth toggle is separate).
Card {
    id: root

    required property var ui

    implicitWidth: Theme.s(380)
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
    Item {
        width: parent.width
        height: Theme.s(3)
    }
    Repeater {
        model: [
            ["?", "Show or hide this help"],
            ["/  or  Ctrl+K", "Search, while the panel has focus"],
            ["Super+Alt+K", "Open search from anywhere"],
            ["Super+Alt+I", "Show the panel for 6 seconds"],
            ["Esc", "Close search, help or the calendar"],
            ["Enter", "Run the selected item"],
            ["Up / Down", "Move the selection"],
            ["Go to date", "Pick on a calendar, or type a date in search"],
            ["Drag timeline", "Scrub time"],
            ["Wheel on timeline", "Step one hour"],
            ["Click a tick", "Watch that event"]
        ]
        delegate: Fact {
            required property var modelData
            width: root.width - 2 * root.pad
            label: modelData[1]
            value: modelData[0]
            tone: Theme.accent
        }
    }
}
