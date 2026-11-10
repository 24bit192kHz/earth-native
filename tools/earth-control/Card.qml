import QtQuick

// Translucent dark card. Children are stacked in a padded column.
Rectangle {
    id: card

    default property alias content: holder.data
    property int pad: Theme.pad
    property int gap: Theme.s(5)

    implicitWidth: Theme.s(260)
    implicitHeight: holder.implicitHeight + 2 * pad
    width: implicitWidth
    height: implicitHeight
    color: Theme.cardBg
    border.color: Theme.cardBorder
    border.width: 1
    radius: Theme.radius

    Column {
        id: holder
        x: card.pad
        y: card.pad
        width: card.width - 2 * card.pad
        spacing: card.gap
    }
}
