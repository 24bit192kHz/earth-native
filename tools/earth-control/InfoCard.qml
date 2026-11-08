import QtQuick
import "Fmt.js" as Fmt

// Top left: what is under the camera and the local conditions there.
Card {
    id: root

    property var st: ({})
    readonly property var here: st.here || ({})
    readonly property var cam: st.camera || ({})
    readonly property var cloud: here.cloud || ({})

    implicitWidth: 300

    Text {
        width: parent.width
        text: root.here.place || root.here.region || "--"
        color: Theme.ink
        font.family: Theme.mono
        font.pixelSize: Theme.fontLarge
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: [root.here.region, root.here.country, root.here.kind].filter(s => !!s).join(" · ") || "--"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Text {
        visible: !root.here.body
        width: parent.width
        text: Fmt.coord(root.here.lat, root.here.lon)
            + (Fmt.isNum(root.here.place_km) && root.here.place ? "  " + Fmt.num(root.here.place_km, 0) + " km from " + root.here.place : "")
        color: Theme.ink
        font.family: Theme.mono
        font.pixelSize: Theme.fontBody
        elide: Text.ElideRight
    }
    Text {
        visible: !root.here.body
        width: parent.width
        text: "local " + (root.here.local_time || "--") + "  " + Fmt.utcOffset(root.here.utc_offset_h)
        color: Theme.ink
        font.family: Theme.mono
        font.pixelSize: Theme.fontBody
        elide: Text.ElideRight
    }
    Text {
        visible: !root.here.body
        width: parent.width
        text: "sun " + Fmt.sunText(root.here.sun_elev)
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Text {
        visible: !root.here.body
        width: parent.width
        text: "cloud " + Fmt.pct(root.cloud.cover) + "  top " + Fmt.num(root.cloud.top_km, 1)
            + " km  ice " + Fmt.num(root.cloud.ice, 1)
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: root.here.body
            ? "alt " + Fmt.num(root.cam.alt_km, 0) + " km"
            : "cam " + Fmt.coord(root.cam.lat, root.cam.lon) + "  " + Fmt.num(root.cam.alt_km, 0)
                + " km  hdg " + Fmt.num(root.cam.heading, 0) + "°"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
}
