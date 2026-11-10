import QtQuick
import "Fmt.js" as Fmt

// Top left: what is under the camera and the local conditions there.
Card {
    id: root

    property var st: ({})
    readonly property var here: st.here || ({})
    readonly property var cam: st.camera || ({})
    readonly property var cloud: here.cloud || ({})
    readonly property bool sunUp: Fmt.isNum(here.sun_elev) && here.sun_elev >= 0
    readonly property bool onLand: here.kind !== "sea"
    // The place under the view, or on land the city that best describes it.
    readonly property string title: here.place || (onLand && here.near ? "Near " + here.near : (here.region || "--"))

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
        text: root.title === root.here.region ? (root.onLand ? "Land" : "Open water") : (root.here.region || "")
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
        visible: !root.here.body
        label: "Position"
        value: Fmt.coord(root.here.lat, root.here.lon)
    }
    Fact {
        visible: !root.here.body
        label: "Local time"
        value: (root.here.local_time || "--") + "  " + Fmt.utcOffset(root.here.utc_offset_h)
    }
    Fact {
        visible: !root.here.body
        label: "Sun"
        value: Fmt.sunText(root.here.sun_elev)
        tone: root.sunUp ? Theme.day : Theme.night
    }
    Fact {
        visible: !root.here.body
        label: "Cloud"
        value: Fmt.pct(root.cloud.cover) + "  top " + Fmt.num(root.cloud.top_km, 1) + " km"
    }
    Fact {
        visible: !root.here.body && ((Fmt.isNum(root.here.place_km) && !!root.here.place) || !!root.here.near)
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
