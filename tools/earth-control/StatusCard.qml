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

    implicitWidth: Theme.s(240)

    function dotFor(state) {
        return state === "good" ? Theme.good : (state === "warn" ? Theme.warn : (state === "bad" ? Theme.bad : "transparent"));
    }
    function modeColor() {
        return tm.mode === "live" ? Theme.good : (tm.mode === "paused" ? Theme.warn : Theme.accent);
    }

    Item {
        width: parent.width
        height: Math.max(viewText.implicitHeight, modeText.implicitHeight)
        Text {
            id: viewText
            anchors.left: parent.left
            anchors.verticalCenter: parent.verticalCenter
            text: Fmt.capitalise(root.st.view === "iss" ? "ISS" : root.st.view)
            color: Theme.ink
            font.family: Theme.sans
            font.pixelSize: Theme.fontLarge
            font.weight: Font.DemiBold
        }
        Text {
            id: modeText
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            text: Fmt.modeLabel(root.tm.mode, root.tm.rate)
            color: root.modeColor()
            font.family: Theme.sans
            font.pixelSize: Theme.fontBody
            font.weight: Font.DemiBold
        }
    }
    Item {
        width: parent.width
        height: Theme.s(3)
    }
    Fact {
        label: "Altitude"
        value: Fmt.num(root.cam.alt_km, 0) + " km"
    }
    Fact {
        label: "Lens"
        value: Fmt.num(root.cam.fov, 1) + "°  pitch " + Fmt.num(root.cam.pitch, 0) + "°"
    }
    Rectangle {
        width: parent.width
        height: 1
        color: Theme.cardBorder
    }
    Fact {
        label: "Clouds"
        value: Fmt.capitalise(root.dataInfo.clouds) + "  " + Fmt.ageSince(root.st.unix, root.dataInfo.clouds_unix)
        dot: root.dotFor(Fmt.freshness(root.st.unix, root.dataInfo.clouds_unix, 7200, 21600))
    }
    Fact {
        label: "Forecast"
        value: Fmt.ageSince(root.st.unix, root.dataInfo.gfs_unix)
        dot: root.dotFor(Fmt.freshness(root.st.unix, root.dataInfo.gfs_unix, 43200, 108000))
    }
    Fact {
        label: "Aurora"
        value: Fmt.ageSince(root.st.unix, root.dataInfo.aurora_unix)
            + (Fmt.isNum(root.dataInfo.kp) ? "  Kp " + Fmt.num(root.dataInfo.kp, 1) : "")
        dot: root.dotFor(Fmt.freshness(root.st.unix, root.dataInfo.aurora_unix, 3600, 21600))
    }
    Rectangle {
        width: parent.width
        height: 1
        color: Theme.cardBorder
    }
    Text {
        width: parent.width
        text: root.client.hasState
            ? Fmt.num(root.perf.fps, 0) + " fps   " + Fmt.num(root.perf.gpu_ms, 1) + " ms   EV " + Fmt.num(root.perf.exposure_ev, 1)
            : "No renderer data"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
}
