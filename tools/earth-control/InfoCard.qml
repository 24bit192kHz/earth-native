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
    readonly property string away: !placed ? ""
        : (here.place && Fmt.isNum(here.place_km) ? Fmt.num(here.place_km, 0) + " km away"
            : (here.near && !onLand ? here.near + " " + Fmt.num(here.near_km, 0) + " km" : ""))

    implicitWidth: Theme.s(300)
    gap: Theme.s(10)

    Column {
        width: parent.width
        spacing: Theme.s(2)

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
            text: [root.below ? "Under the camera" : "", root.where, root.away].filter(function (part) { return part !== ""; }).join("  ·  ")
            visible: text !== ""
            color: Theme.dim
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
            wrapMode: Text.WordWrap
            maximumLineCount: 2
            elide: Text.ElideRight
        }
    }
    Rectangle {
        visible: root.placed
        width: parent.width
        height: 1
        color: Theme.hairline
    }
    Grid {
        visible: root.placed
        width: parent.width
        columns: 2
        columnSpacing: Theme.s(12)
        rowSpacing: Theme.s(10)

        Stat {
            width: (parent.width - parent.columnSpacing) / 2
            label: "Local time"
            value: root.here.local_time || "--"
            unit: Fmt.utcOffset(root.here.utc_offset_h)
        }
        Stat {
            width: (parent.width - parent.columnSpacing) / 2
            label: "Sun"
            value: Fmt.isNum(root.here.sun_elev) ? Fmt.num(Math.abs(root.here.sun_elev), 0) + "°" : "--"
            unit: Fmt.isNum(root.here.sun_elev) ? (root.sunUp ? "up" : "below horizon") : ""
            tone: root.sunUp ? Theme.day : Theme.night
            dot: root.sunUp ? Theme.day : Theme.night
        }
        Stat {
            width: (parent.width - parent.columnSpacing) / 2
            label: "Cloud"
            value: Fmt.pct(root.cloud.cover)
            unit: Fmt.isNum(root.cloud.cover) && root.cloud.cover >= 0.005 ? "tops " + Fmt.num(root.cloud.top_km, 1) + " km" : ""
        }
        Stat {
            width: (parent.width - parent.columnSpacing) / 2
            label: "Position"
            value: Fmt.coordPretty(root.here.lat, root.here.lon)
        }
    }
    Rectangle {
        width: parent.width
        height: 1
        color: Theme.hairline
    }
    Text {
        width: parent.width
        text: "Camera  " + Fmt.num(root.cam.alt_km, 0) + " km up"
            + (root.here.body ? "" : "  ·  heading " + Fmt.num(root.cam.heading, 0) + "°")
        color: Theme.faint
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
        font.features: Theme.tabular
        elide: Text.ElideRight
    }
}
