import QtQuick
import "Fmt.js" as Fmt

// Two days of light at the place in view, on any world: its nights, dawns, days and dusks,
// from the Sun's height there. The moment shown is in the middle. Drag to
// move through time, roll the wheel for an hour, click a moment or an event.
Item {
    id: root

    required property var client
    property var st: ({})
    readonly property double halfSpan: 86400
    readonly property var here: st.here || ({})
    readonly property bool placed: Fmt.isNum(here.lat) && (!here.body || (Fmt.isNum(here.sun_drift_deg_h) && here.body !== "sun"))
    property var events: []
    property double fetchCenter: 0
    property double lastFetchMs: 0
    property bool dragging: false
    property double dragUnix: 0
    readonly property double shownUnix: dragging ? dragUnix : (st.unix || 0)
    property real hoverX: -1
    readonly property var hoverEvent: hoverX >= 0 ? nearestEvent(hoverX) : null
    readonly property int bandHeight: Theme.s(12)

    implicitHeight: bandHeight + Theme.s(26)

    function xFor(unix) {
        return width / 2 + (unix - shownUnix) / (2 * halfSpan) * width;
    }
    function unixAt(x) {
        return shownUnix + (x - width / 2) / width * 2 * halfSpan;
    }
    function sendAt(unix) {
        client.send("time", {"at": unix}, null);
    }
    readonly property var eventsInWindow: events.filter(e => Math.abs(e.unix - shownUnix) <= halfSpan)
    function nearestEvent(x) {
        var best = null;
        var bestD = Theme.s(8);
        for (var i = 0; i < eventsInWindow.length; i++) {
            var d = Math.abs(xFor(eventsInWindow[i].unix) - x);
            if (d < bestD) {
                bestD = d;
                best = eventsInWindow[i];
            }
        }
        return best;
    }
    readonly property var ticks: {
        var out = [];
        var shift = Fmt.zoneSeconds(shownUnix);
        for (var t = Math.ceil((shownUnix - halfSpan + shift) / 21600) * 21600 - shift; t <= shownUnix + halfSpan; t += 21600)
            out.push({"unix": t, "midnight": Math.round(t + shift) % 86400 === 0});
        return out;
    }

    Timer {
        interval: 1000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: {
            var c = root.st.unix || 0;
            if (!root.client.hasState || !c)
                return;
            if (root.fetchCenter !== 0 && Math.abs(c - root.fetchCenter) < 21600 && Date.now() - root.lastFetchMs < 60000)
                return;
            root.fetchCenter = c;
            root.lastFetchMs = Date.now();
            root.client.send("events", {"from": c - root.halfSpan, "to": c + root.halfSpan}, function (msg) {
                if (msg.ok)
                    root.events = msg.events || [];
            });
        }
    }
    Timer {
        interval: 120
        repeat: true
        running: root.dragging
        onTriggered: root.sendAt(root.dragUnix)
    }

    // The light, drawn again when the picture's time or place has moved by
    // about a pixel.
    Canvas {
        id: band
        anchors.left: parent.left
        anchors.right: parent.right
        height: root.bandHeight
        readonly property string key: [Math.round(root.shownUnix / Math.max(1, 2 * root.halfSpan / Math.max(root.width, 1))), width,
            root.here.body || "", root.placed ? Math.round(root.here.lat) : "", root.placed ? Math.round(root.here.lon) : ""].join(" ")
        onKeyChanged: requestPaint()
        onPaint: {
            var ctx = getContext("2d");
            ctx.clearRect(0, 0, width, height);
            var fill = ctx.createLinearGradient(0, 0, width, 0);
            var steps = root.placed ? 240 : 1;
            for (var i = 0; i <= steps; i++) {
                var t = root.shownUnix + (i / steps * 2 - 1) * root.halfSpan;
                fill.addColorStop(i / steps, root.placed ? Fmt.skyColour(Fmt.lightHeight(root.here, t, root.st.unix)) : "rgba(120,130,150,0.45)");
            }
            ctx.fillStyle = fill;
            ctx.fillRect(0, 0, width, height);
        }
    }

    // Every six hours by the clock on this desk, the day's name at midnight.
    Repeater {
        model: root.ticks
        delegate: Item {
            id: tick
            required property var modelData
            x: root.xFor(modelData.unix)
            Rectangle {
                x: -width / 2
                y: root.bandHeight
                width: 1
                height: Theme.s(tick.modelData.midnight ? 8 : 4)
                color: Theme.dim
            }
            Text {
                x: tick.modelData.midnight ? Theme.s(5) : -implicitWidth / 2
                y: root.bandHeight + Theme.s(6)
                visible: tick.x + x > 0 && tick.x + x + width < root.width
                text: tick.modelData.midnight ? Fmt.localDay(tick.modelData.unix) : Fmt.clockHM(tick.modelData.unix)
                color: tick.modelData.midnight ? Theme.ink : Theme.dim
                font.family: Theme.face
                font.pixelSize: Theme.small
            }
        }
    }

    // Eclipses, moon phases, sunrises from the ISS: notches in the band.
    Repeater {
        model: root.eventsInWindow
        delegate: Rectangle {
            required property var modelData
            readonly property bool eclipse: modelData.kind === "solar_eclipse" || modelData.kind === "lunar_eclipse"
            x: root.xFor(modelData.unix) - width / 2
            y: eclipse ? -Theme.s(4) : root.bandHeight / 2 - height / 2
            width: eclipse ? Theme.s(3) : Theme.s(6)
            height: eclipse ? root.bandHeight + Theme.s(8) : width
            radius: eclipse ? 0 : width / 2
            color: eclipse ? Theme.sun : Theme.ink
            border.width: 1
            border.color: Theme.shade
        }
    }

    // The moment shown.
    Rectangle {
        x: Math.round(root.width / 2 - width / 2)
        y: -Theme.s(7)
        width: Math.max(2, Theme.s(2))
        height: root.bandHeight + Theme.s(11)
        color: Theme.ink
        border.width: 0
        Rectangle {
            anchors.fill: parent
            anchors.margins: -1
            z: -1
            color: Theme.shade
            opacity: 0.6
        }
    }

    // What is under the pointer.
    Rectangle {
        visible: root.hoverX >= 0 && !root.dragging
        x: Math.max(0, Math.min(root.width - width, root.hoverX - width / 2))
        y: -height - Theme.s(5)
        width: said.implicitWidth + Theme.s(16)
        height: said.implicitHeight + Theme.s(10)
        radius: Theme.s(4)
        color: Theme.sheet
        Text {
            id: said
            anchors.centerIn: parent
            text: root.hoverEvent ? (root.hoverEvent.title || root.hoverEvent.kind) + ", " + Fmt.clockHM(root.hoverEvent.unix)
                : Fmt.momentSentence(root.unixAt(root.hoverX), root.placed ? root.here : null, root.st.unix)
            color: Theme.ink
            font.family: Theme.face
            font.pixelSize: Theme.small
        }
    }

    MouseArea {
        id: area
        anchors.fill: parent
        anchors.topMargin: -Theme.s(6)
        hoverEnabled: true
        cursorShape: root.dragging ? Qt.ClosedHandCursor : (root.hoverEvent ? Qt.PointingHandCursor : Qt.OpenHandCursor)
        property real startX: 0
        property double startUnix: 0

        onExited: root.hoverX = -1
        onPressed: mouse => {
            startX = mouse.x;
            startUnix = root.shownUnix;
            root.dragUnix = startUnix;
            root.dragging = true;
        }
        onPositionChanged: mouse => {
            root.hoverX = mouse.x;
            if (pressed)
                root.dragUnix = startUnix - (mouse.x - startX) / root.width * 2 * root.halfSpan;
        }
        onReleased: mouse => {
            root.dragging = false;
            if (Math.abs(mouse.x - startX) >= 4) {
                root.sendAt(root.dragUnix);
                return;
            }
            var event = root.nearestEvent(mouse.x);
            if (event)
                root.client.send("watch", {"event": event}, null);
            else
                root.sendAt(root.unixAt(mouse.x));
        }
        onWheel: wheel => {
            root.client.send("time", {"step": wheel.angleDelta.y > 0 ? 3600 : -3600}, null);
            wheel.accepted = true;
        }
    }
}
