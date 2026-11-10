import QtQuick

// A pane of dark glass. Children are stacked in a padded column.
Rectangle {
    id: card

    default property alias content: holder.data
    property int pad: Theme.pad
    property int gap: Theme.s(6)

    implicitWidth: Theme.s(260)
    implicitHeight: holder.implicitHeight + 2 * pad
    width: implicitWidth
    height: implicitHeight
    radius: Theme.radius
    border.color: Theme.cardBorder
    border.width: 1
    gradient: Gradient {
        GradientStop { position: 0.0; color: Theme.glassTop }
        GradientStop { position: 1.0; color: Theme.glassBottom }
    }

    Column {
        id: holder
        x: card.pad
        y: card.pad
        width: card.width - 2 * card.pad
        spacing: card.gap
    }
}
