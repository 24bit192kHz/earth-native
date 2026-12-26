import QtQuick
import "Fmt.js" as Fmt

// Where: the place in view and what it is like there, as a picture's caption.
Column {
    id: root

    property var st: ({})
    readonly property var here: st.here || ({})
    readonly property bool elsewhere: !!here.body
    readonly property bool still: !!st.data && st.data.cloud_look === "unreal"

    spacing: Theme.s(7)

    Text {
        width: parent.width
        text: Fmt.placeTitle(root.here, root.st.body, root.st.view)
        color: Theme.ink
        font.family: Theme.face
        font.bold: true
        font.pixelSize: Theme.title
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: root.elsewhere ? Fmt.worldSentence(root.here, root.st.view) : Fmt.placeSentence(root.here, root.still)
        visible: text !== ""
        color: Theme.ink
        font.family: Theme.face
        font.pixelSize: Theme.body
        lineHeight: 1.25
        wrapMode: Text.WordWrap
    }
    Text {
        width: parent.width
        text: Fmt.cameraSentence(root.st)
        visible: text !== ""
        color: Theme.dim
        font.family: Theme.face
        font.pixelSize: Theme.body
        lineHeight: 1.25
        wrapMode: Text.WordWrap
    }
    Text {
        width: parent.width
        readonly property string trouble: root.elsewhere ? "" : Fmt.feedTrouble(root.st)
        text: trouble
        visible: trouble !== ""
        color: Theme.warn
        font.family: Theme.face
        font.pixelSize: Theme.body
        wrapMode: Text.WordWrap
    }
}
