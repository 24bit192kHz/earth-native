import QtQuick

// Key help card, toggled by ? (IPC: earth help / earth toggle is separate).
Card {
    id: root

    required property var ui

    implicitWidth: 380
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
        width: parent.width
        text: "earth-control keys"
        color: Theme.ink
        font.family: Theme.mono
        font.pixelSize: Theme.fontBody
        font.bold: true
    }

    Repeater {
        model: [
            "?              toggle this help",
            "/  or  Ctrl+K  search (panel must hold focus)",
            "Super+Alt+K    open search from Hyprland",
            "Super+Alt+I    peek panel for 6 s",
            "Esc            close search or help",
            "Enter          run selected item",
            "Up / Down      move selection",
            "drag bottom    scrub time",
            "wheel bottom   step 1 hour",
            "click tick     watch event"
        ]
        delegate: Text {
            required property string modelData
            width: root.width - 2 * root.pad
            text: modelData
            color: Theme.dim
            font.family: Theme.mono
            font.pixelSize: Theme.fontSmall
            elide: Text.ElideRight
        }
    }
}
