import QtQuick
import "Fmt.js" as Fmt

// Bottom bar: a +/-1 day ruler centred on the scene time. Drag scrubs (time at),
// wheel steps one hour, a click on an event tick watches it.
Card {
    id: root

    required property var client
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
    readonly property string nextLabel: st.next_event
        ? ("next: " + (st.next_event.title || st.next_event.kind) + "  " + Fmt.utcStamp(st.next_event.unix))
        : "no upcoming event"

    implicitWidth: 900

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
        var bestD = 9;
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

    Row {
        width: parent.width
        spacing: 8

        Text {
            text: Fmt.utcStamp(root.shownUnix)
            color: Theme.ink
            font.family: Theme.mono
            font.pixelSize: Theme.fontBody
        }
        Text {
            text: Fmt.rateText(root.tm.mode, root.tm.rate)
            color: root.isLive ? Theme.good : (root.tm.mode === "paused" ? Theme.warn : Theme.accent)
            font.family: Theme.mono
            font.pixelSize: Theme.fontBody
        }
        Rectangle {
            width: liveTxt.implicitWidth + 16
            height: 22
            radius: 4
            color: root.isLive ? Theme.accent : "transparent"
            border.color: Theme.dim
            border.width: 1
            Text {
                id: liveTxt
                anchors.centerIn: parent
                text: "Live"
                color: root.isLive ? Theme.cardBg : Theme.ink
                font.family: Theme.mono
                font.pixelSize: Theme.fontSmall
            }
            MouseArea {
                anchors.fill: parent
                onClicked: root.client.send("time", {"mode": "live"}, null)
            }
        }
        Rectangle {
            width: pauseTxt.implicitWidth + 16
            height: 22
            radius: 4
            color: root.tm.mode === "paused" ? Theme.warn : "transparent"
            border.color: Theme.dim
            border.width: 1
            Text {
                id: pauseTxt
                anchors.centerIn: parent
                text: "Pause"
                color: root.tm.mode === "paused" ? Theme.cardBg : Theme.ink
                font.family: Theme.mono
                font.pixelSize: Theme.fontSmall
            }
            MouseArea {
                anchors.fill: parent
                onClicked: root.client.send("time", {"mode": "pause"}, null)
            }
        }
    }

    Item {
        id: track
        width: parent.width
        height: 34

        Rectangle {
            anchors.verticalCenter: parent.verticalCenter
            width: parent.width
            height: 1
            color: Theme.dim
            opacity: 0.5
        }

        Repeater {
            model: root.eventsInWindow
            delegate: Rectangle {
                required property var modelData
                x: root.xFor(modelData.unix) - 1
                y: 6
                width: 2
                height: track.height - 12
                color: root.kindColor(modelData.kind)
            }
        }

        Rectangle {
            x: track.width / 2 - 1
            width: 2
            height: track.height
            color: root.dragging ? Theme.warn : Theme.accent
        }

        MouseArea {
            id: area
            anchors.fill: parent
            acceptedButtons: Qt.LeftButton
            property real startX: 0
            property double startUnix: 0

            onPressed: mouse => {
                startX = mouse.x;
                startUnix = root.shownUnix;
                root.dragUnix = startUnix;
                root.dragging = true;
            }
            onPositionChanged: mouse => {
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
        text: root.nextLabel
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
        elide: Text.ElideRight
    }
}
