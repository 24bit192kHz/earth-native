import QtQuick

// A small button: hover, press and an optional "on" state in its own colour.
// `flat` (inside a group that draws the frame): no fill of its own at rest.
Rectangle {
    id: root

    property string label: ""
    property bool active: false
    property bool flat: false
    property color activeColor: Theme.accent
    signal clicked()

    implicitWidth: Math.max(caption.implicitWidth + Theme.s(18), Theme.s(34))
    implicitHeight: Theme.s(26)
    radius: Theme.s(7)
    color: active ? activeColor
        : (area.pressed ? Theme.hover : (area.containsMouse ? Theme.hover : (flat ? "transparent" : Theme.inset)))
    border.width: 0

    Behavior on color {
        ColorAnimation { duration: 90 }
    }

    Text {
        id: caption
        anchors.centerIn: parent
        text: root.label
        color: root.active ? Theme.onFill : Theme.ink
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
        font.weight: root.active ? Font.DemiBold : Font.Medium
        font.features: Theme.tabular
    }
    MouseArea {
        id: area
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: root.clicked()
    }
}
