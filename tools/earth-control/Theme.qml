pragma Singleton

import QtQuick

QtObject {
    // Everything on the panel is sized from this one number.
    readonly property real scale: 1.5
    function s(v) {
        return Math.round(v * scale);
    }

    // Glass over the picture: dark enough to read on a sunlit cloud deck,
    // clear enough that the Earth still shows through it.
    readonly property color glassTop: "#d6111826"
    readonly property color glassBottom: "#cc0a0f19"
    readonly property color cardBg: "#d20d131e"
    readonly property color cardBorder: "#2affffff"
    readonly property color hairline: "#1effffff"
    readonly property color inset: "#14ffffff"
    readonly property color hover: "#26ffffff"
    readonly property color ink: "#f2f5fa"
    readonly property color dim: "#b3bfd1"
    readonly property color faint: "#8492a8"
    readonly property color accent: "#7fc1ff"
    readonly property color warn: "#f2b758"
    readonly property color bad: "#ff776b"
    readonly property color good: "#62dea0"
    readonly property color day: "#f7c672"
    readonly property color night: "#a1bcf0"
    // Text on a filled control.
    readonly property color onFill: "#0a0f19"

    readonly property string sans: "Inter"
    readonly property string mono: "JetBrainsMono Nerd Font"
    // Digits of one width, so numbers do not jitter as they change.
    readonly property var tabular: ({ "tnum": 1 })

    readonly property int radius: s(12)
    readonly property int pad: s(14)
    readonly property int gutter: s(16)
    readonly property int fontTiny: s(9)
    readonly property int fontSmall: s(11)
    readonly property int fontBody: s(13)
    readonly property int fontLarge: s(19)
    readonly property int fontHuge: s(24)
}
