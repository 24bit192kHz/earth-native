import QtQuick
import "Fmt.js" as Fmt

// Top left: what is at the centre of the view and the local conditions
// there; when the view's centre is sky, the place under the camera.
Card {
    id: root

    property var st: ({})
    readonly property var here: st.here || ({})
    readonly property var cam: st.camera || ({})
    readonly property var cloud: here.cloud || ({})
    readonly property bool sunUp: Fmt.isNum(here.sun_elev) && here.sun_elev >= 0
    readonly property bool onLand: here.kind !== "sea"
    // The renderer knows a place (not: no state yet, or another body's card).
    readonly property bool placed: Fmt.isNum(here.lat) && !here.body
    // The view's centre is sky: the place is the one under the camera.
    readonly property bool below: !!here.under_camera
    // The place under the view, or on land the city that best describes it.
    readonly property string title: here.place || (onLand && here.near ? "Near " + here.near
        : (here.region || (st.body ? Fmt.capitalise(st.body) : "Earth")))
    readonly property string where: title === here.region ? (onLand ? "Land" : "Open water") : (here.region || "")

    implicitWidth: Theme.s(290)

    Text {
        width: parent.width
        text: root.title
        color: Theme.ink
        font.family: Theme.sans
        font.pixelSize: Theme.fontLarge
        font.weight: Font.DemiBold
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: root.below ? "Under the camera" + (root.where ? "  ·  " + root.where : "") : root.where
        visible: text !== ""
        color: Theme.dim
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Item {
        width: parent.width
        height: Theme.s(3)
    }
    Fact {
        visible: root.placed
        label: "Position"
        value: Fmt.coord(root.here.lat, root.here.lon)
    }
    Fact {
        visible: root.placed
        label: "Local time"
        value: (root.here.local_time || "--") + "  " + Fmt.utcOffset(root.here.utc_offset_h)
    }
    Fact {
        visible: root.placed
        label: "Sun"
        value: Fmt.sunText(root.here.sun_elev)
        tone: root.sunUp ? Theme.day : Theme.night
    }
    Fact {
        visible: root.placed && Fmt.isNum(root.cloud.cover)
        label: "Cloud"
        value: Fmt.pct(root.cloud.cover) + (root.cloud.cover >= 0.005 ? "  top " + Fmt.num(root.cloud.top_km, 1) + " km" : "")
    }
    Fact {
        visible: root.placed && ((Fmt.isNum(root.here.place_km) && !!root.here.place) || !!root.here.near)
        label: root.here.place || root.onLand ? "Distance" : "Nearest"
        value: root.here.place
            ? Fmt.num(root.here.place_km, 0) + " km away"
            : (root.onLand ? "" : root.here.near + ", ") + Fmt.num(root.here.near_km, 0) + " km away"
    }
    Rectangle {
        width: parent.width
        height: 1
        color: Theme.cardBorder
    }
    Fact {
        label: "Camera"
        value: root.here.body
            ? Fmt.num(root.cam.alt_km, 0) + " km"
            : Fmt.num(root.cam.alt_km, 0) + " km  heading " + Fmt.num(root.cam.heading, 0) + "°"
    }
}
