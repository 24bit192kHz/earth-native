import QtQuick
import Quickshell
import Quickshell.Wayland

// One full-output surface on the controlled monitor. No exclusive zone.
// The input mask covers only what can be pressed, so clicks elsewhere reach
// the wallpaper. The captions belong to the wallpaper: they sit just above it
// and under every window. What is summoned by key (search, keys, peek) comes on
// top; search needs that too, since a Bottom surface can't take the keyboard.
PanelWindow {
    id: win

    required property var client
    required property var ui
    required property var targetScreen
    readonly property var st: client.snapshot
    readonly property bool summoned: ui.paletteOpen || ui.helpOpen || ui.pickerOpen

    screen: targetScreen
    anchors.top: true
    anchors.bottom: true
    anchors.left: true
    anchors.right: true
    exclusiveZone: 0
    color: "transparent"

    Binding {
        target: Theme
        property: "screenHeight"
        value: win.targetScreen.height
    }

    WlrLayershell.namespace: "earth-control"
    WlrLayershell.layer: (win.summoned || win.ui.peeking) ? WlrLayer.Overlay : WlrLayer.Bottom
    WlrLayershell.keyboardFocus: win.summoned ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None

    mask: Region {
        Region { item: ribbon }
        Region { item: clock }
        Region { item: worlds }
        Region { item: palette.visible ? palette : emptyItem }
        Region { item: keyHelp.visible ? keyHelp : emptyItem }
        Region { item: picker.visible ? picker : emptyItem }
    }

    Item {
        id: emptyItem
        width: 0
        height: 0
    }

    // The picture darkens toward its lower edge, enough to read on cloud.
    Rectangle {
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        height: Theme.s(300)
        gradient: Gradient {
            GradientStop { position: 0.0; color: "#0005080f" }
            GradientStop { position: 0.3; color: "#3005080f" }
            GradientStop { position: 0.62; color: "#9005080f" }
            GradientStop { position: 1.0; color: "#d805080f" }
        }
    }

    // Side by side while there is room for all three, else the clock above.
    readonly property bool wide: width > clock.width + 2 * Theme.s(430) + 2 * Theme.margin

    Caption {
        id: caption
        anchors.left: parent.left
        anchors.leftMargin: Theme.margin
        anchors.bottom: ribbon.top
        anchors.bottomMargin: Theme.s(20)
        width: Math.min(Theme.s(460), win.wide ? (win.width - clock.width) / 2 - 2 * Theme.margin : win.width / 2 - 2 * Theme.margin)
        st: win.st
    }
    Clock {
        id: clock
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: win.wide ? ribbon.top : (caption.height > worlds.height ? caption.top : worlds.top)
        anchors.bottomMargin: Theme.s(16)
        // Above the others it stands where a sheet opens on a small screen.
        visible: win.wide || !win.summoned
        client: win.client
        ui: win.ui
        st: win.st
        shownUnix: ribbon.shownUnix
        dragging: ribbon.dragging
    }
    Worlds {
        id: worlds
        anchors.right: parent.right
        anchors.rightMargin: Theme.margin - Theme.s(7)
        anchors.bottom: ribbon.top
        anchors.bottomMargin: Theme.s(14)
        client: win.client
        ui: win.ui
        st: win.st
    }
    DayRibbon {
        id: ribbon
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.bottom: parent.bottom
        anchors.leftMargin: Theme.margin
        anchors.rightMargin: Theme.margin
        anchors.bottomMargin: Theme.s(14)
        client: win.client
        st: win.st
    }

    SearchPalette {
        id: palette
        anchors.horizontalCenter: parent.horizontalCenter
        y: Math.max(Theme.margin, (win.height - height) / 2 - Theme.s(70))
        client: win.client
        ui: win.ui
        st: win.st
    }
    DatePicker {
        id: picker
        anchors.horizontalCenter: parent.horizontalCenter
        y: Math.max(Theme.margin, (win.height - height) / 2 - Theme.s(70))
        client: win.client
        ui: win.ui
        st: win.st
    }
    KeyHelp {
        id: keyHelp
        anchors.horizontalCenter: parent.horizontalCenter
        y: Math.max(Theme.margin, (win.height - height) / 2 - Theme.s(70))
        ui: win.ui
        st: win.st
    }
}
