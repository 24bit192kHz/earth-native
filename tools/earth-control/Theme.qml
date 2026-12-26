pragma Singleton

import QtQuick

QtObject {
    id: theme

    // Everything is sized from the monitor's height: 1.5 on a 1440-line one,
    // 1.125 on 1080 lines. OverlayPanel sets it.
    property real screenHeight: 1440
    readonly property real scale: Math.max(1, Math.min(2.6, screenHeight / 960))
    function s(v) {
        return Math.round(v * scale);
    }

    readonly property color ink: "#f4f1ea"
    readonly property color dim: "#c3c8d2"
    readonly property color faint: "#8f97a6"
    // The one warm tone: sunlight. Marks what is chosen, and the moment shown.
    readonly property color sun: "#ffd48a"
    // Something is wrong or old.
    readonly property color warn: "#ff9d6b"
    // Under text that sits on the picture, and behind the sheets.
    readonly property color shade: "#05080f"
    readonly property color sheet: "#f00b101b"
    readonly property color hover: "#1fffffff"
    readonly property color line: "#33ffffff"

    // B612: drawn for Airbus cockpit displays, to be read at a glance over
    // anything (and named after an asteroid). Shipped in fonts/, OFL 1.1.
    readonly property FontLoader regular: FontLoader { source: Qt.resolvedUrl("fonts/B612-Regular.ttf") }
    readonly property FontLoader bold: FontLoader { source: Qt.resolvedUrl("fonts/B612-Bold.ttf") }
    readonly property string face: regular.name

    readonly property int margin: s(28)
    readonly property int small: s(10.5)
    readonly property int body: s(12.5)
    readonly property int title: s(25)
    readonly property int clock: s(25)
}
