import QtQuick
import Quickshell
import Quickshell.Wayland

// One full-output surface on the controlled monitor. No exclusive zone.
// The input mask covers only the widgets, so clicks elsewhere reach the wallpaper.
// The cards belong to the wallpaper: they sit just above it and under every
// window. What is summoned by key (search, key help, peek) comes on top; search
// needs that too, since a Bottom surface can't take the keyboard.
PanelWindow {
    id: win

    required property var client
    required property var ui
    required property var targetScreen

    screen: targetScreen
    anchors.top: true
    anchors.bottom: true
    anchors.left: true
    anchors.right: true
    exclusiveZone: 0
    color: "transparent"

    WlrLayershell.namespace: "earth-control"
    WlrLayershell.layer: (win.ui.paletteOpen || win.ui.helpOpen || win.ui.pickerOpen || win.ui.peeking)
        ? WlrLayer.Overlay
        : WlrLayer.Bottom
    WlrLayershell.keyboardFocus: (win.ui.paletteOpen || win.ui.helpOpen || win.ui.pickerOpen)
        ? WlrKeyboardFocus.Exclusive
        : WlrKeyboardFocus.None

    mask: Region {
        Region { item: infoCard }
        Region { item: statusCard }
        Region { item: timeline }
        Region { item: palette.visible ? palette : emptyItem }
        Region { item: keyHelp.visible ? keyHelp : emptyItem }
        Region { item: picker.visible ? picker : emptyItem }
    }

    Item {
        id: emptyItem
        width: 0
        height: 0
    }

    InfoCard {
        id: infoCard
        anchors.top: parent.top
        anchors.left: parent.left
        anchors.margins: Theme.gutter
        st: win.client.snapshot
    }

    StatusCard {
        id: statusCard
        anchors.top: parent.top
        anchors.right: parent.right
        anchors.margins: Theme.gutter
        client: win.client
        st: win.client.snapshot
    }

    Timeline {
        id: timeline
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: Theme.s(20)
        width: Math.min(parent.width - 2 * Theme.gutter, Theme.s(960))
        client: win.client
        ui: win.ui
        st: win.client.snapshot
    }

    SearchPalette {
        id: palette
        anchors.centerIn: parent
        client: win.client
        ui: win.ui
        st: win.client.snapshot
    }

    DatePicker {
        id: picker
        anchors.centerIn: parent
        client: win.client
        ui: win.ui
        st: win.client.snapshot
    }

    KeyHelp {
        id: keyHelp
        anchors.centerIn: parent
        ui: win.ui
    }
}
