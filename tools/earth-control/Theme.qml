pragma Singleton

import QtQuick

QtObject {
    readonly property color cardBg: "#cc0d1117"
    readonly property color cardBorder: "#33ffffff"
    readonly property color ink: "#e6edf3"
    readonly property color dim: "#8b949e"
    readonly property color accent: "#58a6ff"
    readonly property color warn: "#d29922"
    readonly property color bad: "#f85149"
    readonly property color good: "#3fb950"

    readonly property string mono: "monospace"
    readonly property int radius: 8
    readonly property int pad: 10
    readonly property int gutter: 16
    readonly property int fontSmall: 11
    readonly property int fontBody: 13
    readonly property int fontLarge: 18
}
