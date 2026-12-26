import QtQuick

// What is summoned (search, the calendar, the keys): a dark sheet with a
// heading, over the picture's middle.
Rectangle {
    id: sheet

    default property alias content: holder.data
    property string heading: ""
    property int pad: Theme.s(22)
    property int gap: Theme.s(12)

    implicitWidth: Theme.s(480)
    implicitHeight: holder.implicitHeight + 2 * pad
    width: implicitWidth
    height: implicitHeight
    radius: Theme.s(6)
    color: Theme.sheet

    // A press on the sheet is not a press beside it.
    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.AllButtons
    }

    Column {
        id: holder
        x: sheet.pad
        y: sheet.pad
        width: sheet.width - 2 * sheet.pad
        spacing: sheet.gap

        Text {
            visible: sheet.heading !== ""
            text: sheet.heading
            color: Theme.ink
            font.family: Theme.face
            font.bold: true
            font.pixelSize: Theme.s(17)
        }
    }
}
