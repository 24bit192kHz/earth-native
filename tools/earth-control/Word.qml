import QtQuick

// A button that is a word on the picture. Chosen: in sunlight, underlined.
Item {
    id: root

    property string label: ""
    property bool active: false
    property bool quiet: false
    property int size: Theme.body
    signal clicked()

    implicitWidth: caption.implicitWidth + Theme.s(14)
    implicitHeight: Theme.s(28)

    Rectangle {
        anchors.fill: parent
        radius: Theme.s(4)
        color: Theme.hover
        visible: area.containsMouse
    }
    Text {
        id: caption
        anchors.centerIn: parent
        text: root.label
        color: root.active ? Theme.sun : (area.containsMouse || !root.quiet ? Theme.ink : Theme.dim)
        font.family: Theme.face
        font.pixelSize: root.size
    }
    Rectangle {
        visible: root.active
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.top: caption.bottom
        anchors.topMargin: Theme.s(2)
        width: caption.implicitWidth
        height: Math.max(1, Theme.s(1.5))
        color: Theme.sun
    }
    MouseArea {
        id: area
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: root.clicked()
    }
}
