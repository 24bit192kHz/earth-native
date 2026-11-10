pragma Singleton

import QtQuick

QtObject {
    // Everything on the panel is sized from this one number.
    readonly property real scale: 1.5
    function s(v) {
        return Math.round(v * scale);
    }

    readonly property color cardBg: "#dd0b1018"
    readonly property color cardBorder: "#30ffffff"
    readonly property color inset: "#16ffffff"
    readonly property color hover: "#22ffffff"
    readonly property color ink: "#eef2f8"
    readonly property color dim: "#a4b1c4"
    readonly property color accent: "#6cb2ff"
    readonly property color warn: "#e8b04a"
    readonly property color bad: "#ff6b63"
    readonly property color good: "#57d38c"
    readonly property color day: "#f3bd62"
    readonly property color night: "#8fb1e8"

    readonly property string sans: "Inter"
    readonly property string mono: "JetBrainsMono Nerd Font"

    readonly property int radius: s(8)
    readonly property int pad: s(12)
    readonly property int gutter: s(16)
    readonly property int fontSmall: s(11)
    readonly property int fontBody: s(13)
    readonly property int fontLarge: s(18)
}
