import QtQuick

// A small button: hover, press and an optional "on" state in its own colour.
Rectangle {
    id: root

    property string label: ""
    property bool active: false
    property color activeColor: Theme.accent
    signal clicked()

    implicitWidth: caption.implicitWidth + Theme.s(16)
    implicitHeight: Theme.s(24)
    radius: Theme.s(5)
    color: active ? activeColor : (area.pressed ? Theme.hover : (area.containsMouse ? Theme.inset : "transparent"))
    border.color: active ? activeColor : (area.containsMouse ? Theme.dim : Theme.cardBorder)
    border.width: 1

    Text {
        id: caption
        anchors.centerIn: parent
        text: root.label
        color: root.active ? "#0b1018" : Theme.ink
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
        font.weight: root.active ? Font.DemiBold : Font.Normal
    }
    MouseArea {
        id: area
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: root.clicked()
    }
}
