import QtQuick
import "Fmt.js" as Fmt

// Top right: the view and its lens, the time mode, how fresh the data are
// and what the renderer costs.
Card {
    id: root

    required property var client
    property var st: ({})
    readonly property var cam: st.camera || ({})
    readonly property var tm: st.time || ({})
    readonly property var dataInfo: st.data || ({})
    readonly property var perf: st.perf || ({})
    // The Earth's weather feeds: shown only while the Earth is drawn.
    readonly property bool onEarth: !st.body || st.body === "earth"
    readonly property bool maxRealism: dataInfo.cloud_look === "unreal"

    implicitWidth: Theme.s(290)
    gap: Theme.s(10)

    function dotFor(state) {
        return state === "good" ? Theme.good : (state === "warn" ? Theme.warn : (state === "bad" ? Theme.bad : Theme.faint));
    }
    function modeColor() {
        return tm.mode === "live" ? Theme.good : (tm.mode === "paused" ? Theme.warn : Theme.accent);
    }

    Item {
        width: parent.width
        height: Math.max(viewText.implicitHeight, modeChip.implicitHeight)

        Text {
            id: viewText
            anchors.left: parent.left
            anchors.verticalCenter: parent.verticalCenter
            text: root.st.view === "iss" ? "ISS" : (root.st.view === "pov" ? "Free camera" : Fmt.capitalise(root.st.view))
            color: Theme.ink
            font.family: Theme.sans
            font.pixelSize: Theme.fontLarge
            font.weight: Font.DemiBold
        }
        Chip {
            id: modeChip
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            filled: true
            tone: root.modeColor()
            dot: root.modeColor()
            value: Fmt.modeLabel(root.tm.mode, root.tm.rate).toUpperCase()
        }
    }
    Row {
        width: parent.width
        spacing: Theme.s(12)

        Stat {
            width: (parent.width - 2 * parent.spacing) / 3
            label: "Altitude"
            value: Fmt.num(root.cam.alt_km, 0)
            unit: "km"
        }
        Stat {
            width: (parent.width - 2 * parent.spacing) / 3
            label: "Lens"
            value: Fmt.num(root.cam.fov, 1) + "°"
        }
        Stat {
            width: (parent.width - 2 * parent.spacing) / 3
            label: "Pitch"
            value: Fmt.num(root.cam.pitch, 0) + "°"
            unit: "down"
        }
    }
    Rectangle {
        visible: root.onEarth
        width: parent.width
        height: 1
        color: Theme.hairline
    }
    Item {
        visible: root.onEarth
        width: parent.width
        height: lookGroup.implicitHeight

        Text {
            anchors.left: parent.left
            anchors.verticalCenter: parent.verticalCenter
            text: "Clouds & sky"
            color: Theme.dim
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
            font.weight: Font.Medium
        }
        Group {
            id: lookGroup
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter

            Pill {
                label: "Live"
                flat: true
                active: !root.maxRealism
                activeColor: Theme.good
                onClicked: root.client.send("clouds", {"look": "live"}, null)
            }
            Pill {
                label: "Max"
                flat: true
                active: root.maxRealism
                activeColor: Theme.accent
                onClicked: root.client.send("clouds", {"look": "unreal"}, null)
            }
        }
    }
    Row {
        visible: root.onEarth
        width: parent.width
        spacing: Theme.s(12)

        Stat {
            width: (parent.width - 2 * parent.spacing) / 3
            label: "Clouds"
            value: root.maxRealism ? "80K" : Fmt.ageSince(root.st.unix, root.dataInfo.clouds_unix)
            unit: root.maxRealism ? "UE" : (root.dataInfo.clouds && root.dataInfo.clouds !== "live" ? root.dataInfo.clouds : "")
            dot: root.maxRealism ? Theme.good : root.dotFor(Fmt.freshness(root.st.unix, root.dataInfo.clouds_unix, 7200, 21600))
        }
        Stat {
            width: (parent.width - 2 * parent.spacing) / 3
            label: "Forecast"
            value: root.maxRealism ? "Offline" : Fmt.ageSince(root.st.unix, root.dataInfo.gfs_unix)
            dot: root.maxRealism ? Theme.faint : root.dotFor(Fmt.freshness(root.st.unix, root.dataInfo.gfs_unix, 43200, 108000))
        }
        Stat {
            width: (parent.width - 2 * parent.spacing) / 3
            label: "Aurora"
            value: root.maxRealism ? "Volumetric" : Fmt.ageSince(root.st.unix, root.dataInfo.aurora_unix)
            dot: root.maxRealism ? Theme.good : root.dotFor(Fmt.freshness(root.st.unix, root.dataInfo.aurora_unix, 3600, 21600))
        }
    }
    Rectangle {
        width: parent.width
        height: 1
        color: Theme.hairline
    }
    Text {
        width: parent.width
        text: root.client.hasState
            ? Fmt.num(root.perf.fps, 0) + " fps   ·   " + Fmt.num(root.perf.gpu_ms, 1) + " ms   ·   EV " + Fmt.num(root.perf.exposure_ev, 1)
            : "No renderer data"
        color: Theme.faint
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
        font.features: Theme.tabular
        elide: Text.ElideRight
    }
}
