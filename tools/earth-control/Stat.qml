import QtQuick

// A reading: its name in small capitals over the value, the unit beside it.
Column {
    id: root

    property string label: ""
    property string value: "--"
    property string unit: ""
    property color tone: Theme.ink
    property color dot: "transparent"

    spacing: Theme.s(3)

    Text {
        text: root.label.toUpperCase()
        color: Theme.faint
        font.family: Theme.sans
        font.pixelSize: Theme.fontTiny
        font.weight: Font.Medium
        font.letterSpacing: Theme.s(0.7)
    }
    Row {
        spacing: Theme.s(5)

        Rectangle {
            visible: root.dot.a > 0
            anchors.verticalCenter: parent.verticalCenter
            width: Theme.s(6)
            height: width
            radius: width / 2
            color: root.dot
        }
        Text {
            id: valueText
            text: root.value
            color: root.tone
            font.family: Theme.sans
            font.pixelSize: Theme.fontBody
            font.weight: Font.Medium
            font.features: Theme.tabular
        }
        Text {
            visible: root.unit !== ""
            anchors.baseline: valueText.baseline
            // Never past the reading's own column.
            width: root.width > 0 ? Math.min(implicitWidth, Math.max(0, root.width - x)) : implicitWidth
            elide: Text.ElideRight
            text: root.unit
            color: Theme.dim
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
            font.features: Theme.tabular
        }
    }
}
