import QtQuick

// One label and value row. A dot, when given a colour, marks the value's state.
Item {
    id: root

    property string label: ""
    property string value: "--"
    property color tone: Theme.ink
    property color dot: "transparent"

    width: parent ? parent.width : Theme.s(200)
    implicitHeight: Math.max(labelText.implicitHeight, valueText.implicitHeight)
    height: implicitHeight

    Text {
        id: labelText
        anchors.left: parent.left
        anchors.verticalCenter: parent.verticalCenter
        text: root.label
        color: Theme.dim
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
    }
    Rectangle {
        visible: root.dot.a > 0
        anchors.right: valueText.left
        anchors.rightMargin: Theme.s(6)
        anchors.verticalCenter: parent.verticalCenter
        width: Theme.s(7)
        height: width
        radius: width / 2
        color: root.dot
    }
    Text {
        id: valueText
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        width: Math.min(implicitWidth, root.width - labelText.implicitWidth - Theme.s(24))
        horizontalAlignment: Text.AlignRight
        text: root.value
        color: root.tone
        elide: Text.ElideRight
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
    }
}
