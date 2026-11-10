import QtQuick
import "Fmt.js" as Fmt

// Bottom bar: a +/-1 day ruler centred on the scene time. Drag scrubs (time at),
// wheel steps one hour, a click on an event tick watches it.
Card {
    id: root

    required property var client
    required property var ui
    property var st: ({})

    readonly property double halfSpan: 86400
    property var events: []
    property double fetchCenter: 0
    property double lastFetchMs: 0
    property bool dragging: false
    property double dragUnix: 0
    readonly property double shownUnix: dragging ? dragUnix : (st.unix || 0)
    readonly property var tm: st.time || ({})
    readonly property bool isLive: tm.mode === "live"
    readonly property var eventsInWindow: {
        var out = [];
        var lo = shownUnix - halfSpan;
        var hi = shownUnix + halfSpan;
        for (var i = 0; i < events.length; i++) {
            var e = events[i];
            if (e.unix >= lo && e.unix <= hi)
                out.push(e);
        }
        return out;
    }

    implicitWidth: Theme.s(900)
    gap: Theme.s(6)

    // Hovering the ruler names the event under the pointer, or the time there.
    property real hoverX: -1
    readonly property var hoverEvent: hoverX >= 0 ? nearestEvent(hoverX) : null
    readonly property var hourTicks: {
        var out = [];
        var step = 21600;
        var lo = shownUnix - halfSpan;
        for (var t = Math.ceil(lo / step) * step; t <= shownUnix + halfSpan; t += step)
            out.push(t);
        return out;
    }

    function xFor(unix) {
        return track.width / 2 + (unix - shownUnix) / (2 * halfSpan) * track.width;
    }

    function unixAt(x) {
        return shownUnix + (x - track.width / 2) / track.width * 2 * halfSpan;
    }

    function kindColor(kind) {
        if (kind === "solar_eclipse" || kind === "lunar_eclipse")
            return Theme.warn;
        if (kind && kind.indexOf("iss") === 0)
            return Theme.good;
        if (kind === "season" || kind === "transit")
            return Theme.accent;
        return Theme.dim;
    }

    function sendAt(unix) {
        client.send("time", {"at": unix}, null);
    }

    function nearestEvent(x) {
        var best = null;
        var bestD = Theme.s(10);
        for (var i = 0; i < eventsInWindow.length; i++) {
            var d = Math.abs(xFor(eventsInWindow[i].unix) - x);
            if (d < bestD) {
                bestD = d;
                best = eventsInWindow[i];
            }
        }
        return best;
    }

    function fetchEvents() {
        var c = st.unix || 0;
        if (!c)
            return;
        fetchCenter = c;
        lastFetchMs = Date.now();
        client.send("events", {"from": c - halfSpan, "to": c + halfSpan}, function (msg) {
            if (msg.ok)
                root.events = msg.events || [];
        });
    }

    function maybeFetch() {
        if (!root.client.hasState)
            return;
        var c = st.unix || 0;
        if (fetchCenter === 0 || Math.abs(c - fetchCenter) > 21600 || Date.now() - lastFetchMs > 30000)
            fetchEvents();
    }

    Timer {
        interval: 1000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: root.maybeFetch()
    }

    Timer {
        id: scrubTimer
        interval: 120
        repeat: true
        running: root.dragging
        onTriggered: root.sendAt(root.dragUnix)
    }

    Item {
        width: parent.width
        height: Theme.s(24)

        Row {
            anchors.left: parent.left
            anchors.verticalCenter: parent.verticalCenter
            spacing: Theme.s(10)

            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: Fmt.utcStamp(root.shownUnix)
                color: Theme.ink
                font.family: Theme.mono
                font.pixelSize: Theme.fontBody
            }
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: Fmt.modeLabel(root.tm.mode, root.tm.rate)
                color: root.isLive ? Theme.good : (root.tm.mode === "paused" ? Theme.warn : Theme.accent)
                font.family: Theme.sans
                font.pixelSize: Theme.fontBody
                font.weight: Font.DemiBold
            }
        }

        Row {
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            spacing: Theme.s(5)

            Pill {
                label: "Go to date"
                onClicked: {
                    root.ui.paletteOpen = false;
                    root.ui.pickerOpen = true;
                }
            }
            Item {
                width: Theme.s(8)
                height: 1
            }
            Pill {
                label: "-1h"
                onClicked: root.client.send("time", {"step": -3600}, null)
            }
            Pill {
                label: "+1h"
                onClicked: root.client.send("time", {"step": 3600}, null)
            }
            Item {
                width: Theme.s(8)
                height: 1
            }
            Repeater {
                model: [1, 60, 600, 3600]
                delegate: Pill {
                    required property int modelData
                    label: modelData + "x"
                    active: !root.isLive && root.tm.mode !== "paused" && root.tm.rate === modelData
                    onClicked: root.client.send("time", {"rate": modelData}, null)
                }
            }
            Item {
                width: Theme.s(8)
                height: 1
            }
            Pill {
                label: "Pause"
                active: root.tm.mode === "paused"
                activeColor: Theme.warn
                onClicked: root.client.send("time", {"mode": "pause"}, null)
            }
            Pill {
                label: "Live"
                active: root.isLive
                activeColor: Theme.good
                onClicked: root.client.send("time", {"mode": "live"}, null)
            }
        }
    }

    Item {
        id: track
        width: parent.width
        height: Theme.s(44)
        readonly property int rulerTop: Theme.s(6)
        readonly property int rulerHeight: Theme.s(22)

        Rectangle {
            y: track.rulerTop + track.rulerHeight / 2
            width: parent.width
            height: 1
            color: Theme.dim
            opacity: 0.5
        }

        // Every six hours: a mark and its UTC time, the date at midnight.
        Repeater {
            model: root.hourTicks
            delegate: Item {
                required property double modelData
                readonly property bool midnight: modelData % 86400 === 0
                x: root.xFor(modelData)
                visible: x >= 0 && x <= track.width
                Rectangle {
                    x: -width / 2
                    y: track.rulerTop + (parent.midnight ? 0 : Theme.s(6))
                    width: 1
                    height: track.rulerHeight - (parent.midnight ? 0 : Theme.s(12))
                    color: Theme.dim
                    opacity: parent.midnight ? 0.9 : 0.55
                }
                Text {
                    x: -implicitWidth / 2
                    y: track.rulerTop + track.rulerHeight + Theme.s(1)
                    text: parent.midnight ? Fmt.utcDay(parent.modelData) : Fmt.utcHM(parent.modelData)
                    color: parent.midnight ? Theme.ink : Theme.dim
                    font.family: Theme.mono
                    font.pixelSize: Theme.s(9)
                }
            }
        }

        Repeater {
            model: root.eventsInWindow
            delegate: Rectangle {
                required property var modelData
                x: root.xFor(modelData.unix) - width / 2
                y: track.rulerTop
                width: Theme.s(3)
                height: track.rulerHeight
                radius: width / 2
                color: root.kindColor(modelData.kind)
            }
        }

        Rectangle {
            x: track.width / 2 - width / 2
            y: 0
            width: Theme.s(2)
            height: track.rulerTop + track.rulerHeight + Theme.s(3)
            color: root.dragging ? Theme.warn : Theme.accent
        }

        MouseArea {
            id: area
            anchors.fill: parent
            acceptedButtons: Qt.LeftButton
            hoverEnabled: true
            cursorShape: root.dragging ? Qt.ClosedHandCursor : (root.hoverEvent ? Qt.PointingHandCursor : Qt.OpenHandCursor)
            onExited: root.hoverX = -1
            property real startX: 0
            property double startUnix: 0

            onPressed: mouse => {
                startX = mouse.x;
                startUnix = root.shownUnix;
                root.dragUnix = startUnix;
                root.dragging = true;
            }
            onPositionChanged: mouse => {
                root.hoverX = mouse.x;
                if (pressed)
                    root.dragUnix = startUnix - (mouse.x - startX) / track.width * 2 * root.halfSpan;
            }
            onReleased: mouse => {
                root.dragging = false;
                if (Math.abs(mouse.x - startX) < 4) {
                    var ev = root.nearestEvent(mouse.x);
                    if (ev)
                        root.client.send("watch", {"event": ev}, null);
                    else
                        root.sendAt(root.unixAt(mouse.x));
                } else {
                    root.sendAt(root.dragUnix);
                }
            }
            onWheel: wheel => {
                root.client.send("time", {"step": wheel.angleDelta.y > 0 ? 3600 : -3600}, null);
                wheel.accepted = true;
            }
        }
    }

    Text {
        width: parent.width
        text: root.st.next_event
            ? "Next: " + (root.st.next_event.title || root.st.next_event.kind) + "   "
                + Fmt.utcStamp(root.st.next_event.unix) + "   " + Fmt.until(root.st.unix, root.st.next_event.unix)
            : "No upcoming event"
        color: Theme.dim
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }

    // Floats over the header row, inside the card (the input mask stops there).
    Rectangle {
        parent: root
        visible: root.hoverX >= 0 && !root.dragging
        z: 10
        x: Math.max(Theme.s(6), Math.min(root.width - width - Theme.s(6), root.pad + root.hoverX - width / 2))
        y: Theme.s(6)
        width: bubble.implicitWidth + Theme.s(14)
        height: bubble.implicitHeight + Theme.s(8)
        radius: Theme.s(4)
        color: "#f40b1018"
        border.color: Theme.accent
        border.width: 1
        Text {
            id: bubble
            anchors.centerIn: parent
            text: root.hoverEvent
                ? (root.hoverEvent.title || root.hoverEvent.kind) + "   " + Fmt.utcStamp(root.hoverEvent.unix)
                : Fmt.utcStamp(root.unixAt(root.hoverX))
            color: Theme.ink
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
        }
    }
}
