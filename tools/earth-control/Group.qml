import QtQuick

// Buttons that belong together, in one frame (flat Pills inside).
Rectangle {
    id: root

    default property alias content: row.data

    implicitWidth: row.implicitWidth + Theme.s(6)
    implicitHeight: Theme.s(32)
    radius: Theme.s(10)
    color: Theme.inset

    Row {
        id: row
        anchors.centerIn: parent
        spacing: Theme.s(2)
    }
}
