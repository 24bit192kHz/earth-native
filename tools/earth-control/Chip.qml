import QtQuick

// A small rounded tag: a state dot, a name and what it says.
Rectangle {
    id: root

    property string label: ""
    property string value: ""
    property color dot: "transparent"
    property color tone: Theme.ink
    // Filled: the tag itself carries the colour (the time mode).
    property bool filled: false

    implicitWidth: row.implicitWidth + Theme.s(16)
    implicitHeight: Theme.s(22)
    radius: height / 2
    color: filled ? Qt.rgba(tone.r, tone.g, tone.b, 0.16) : Theme.inset
    border.width: filled ? 1 : 0
    border.color: Qt.rgba(tone.r, tone.g, tone.b, 0.45)

    Row {
        id: row
        anchors.centerIn: parent
        spacing: Theme.s(6)

        Rectangle {
            visible: root.dot.a > 0
            anchors.verticalCenter: parent.verticalCenter
            width: Theme.s(6)
            height: width
            radius: width / 2
            color: root.dot
        }
        Text {
            visible: root.label !== ""
            anchors.verticalCenter: parent.verticalCenter
            text: root.label
            color: Theme.dim
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
        }
        Text {
            visible: root.value !== ""
            anchors.verticalCenter: parent.verticalCenter
            text: root.value
            color: root.tone
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
            font.weight: Font.DemiBold
            font.features: Theme.tabular
        }
    }
}
