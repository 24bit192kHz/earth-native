import QtQuick
import "Fmt.js" as Fmt

// Top right: view, lens, time mode, data freshness and renderer performance.
Card {
    id: root

    required property var client
    property var st: ({})
    readonly property var cam: st.camera || ({})
    readonly property var tm: st.time || ({})
    readonly property var dataInfo: st.data || ({})
    readonly property var perf: st.perf || ({})

    implicitWidth: 260

    Text {
        width: parent.width
        text: (root.st.view || "--") + "  alt " + Fmt.num(root.cam.alt_km, 0) + " km"
        color: Theme.ink
        font.family: Theme.mono
        font.pixelSize: Theme.fontBody
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: "fov " + Fmt.num(root.cam.fov, 1) + "°  pitch " + Fmt.num(root.cam.pitch, 0) + "°"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: Fmt.rateText(root.tm.mode, root.tm.rate)
        color: root.tm.mode === "live" ? Theme.good : (root.tm.mode === "paused" ? Theme.warn : Theme.accent)
        font.family: Theme.mono
        font.pixelSize: Theme.fontLarge
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: "clouds " + (root.dataInfo.clouds || "--") + " "
            + Fmt.ageSince(root.st.unix, root.dataInfo.clouds_unix) + " old"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: "gfs " + Fmt.ageSince(root.st.unix, root.dataInfo.gfs_unix)
            + "  aurora " + Fmt.ageSince(root.st.unix, root.dataInfo.aurora_unix)
            + "  kp " + Fmt.num(root.dataInfo.kp, 1)
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
    Text {
        width: parent.width
        text: root.client.hasState
            ? Fmt.num(root.perf.fps, 0) + " fps  gpu " + Fmt.num(root.perf.gpu_ms, 1)
                + " ms  EV " + Fmt.num(root.perf.exposure_ev, 1)
            : "no renderer data"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
}
