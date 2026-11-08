import QtQuick
import "Fmt.js" as Fmt

// Centre search palette: places (search), events (events) and a static command list.
// Keyboard focus is held by the overlay only while this is open.
Card {
    id: root

    required property var client
    required property var ui
    property var st: ({})

    implicitWidth: 520
    visible: ui.paletteOpen

    property var places: []
    property var bodies: []
    property var events: []
    property var rows: []
    property int seq: 0

    readonly property var commands: [
        {"key": "iss", "label": "ISS view", "text": "camera live"},
        {"key": "globe", "label": "Globe view", "text": "camera globe"},
        {"key": "moon", "label": "Moon view (Artemis II far side)", "text": "camera moon"},
        {"key": "artemis", "label": "Artemis II: aboard Orion at Earthset", "text": "camera artemis"},
        {"key": "earthset", "label": "Artemis II: Earthset, 400 mm", "text": "camera artemis earth 0 0 5.2"},
        {"key": "earth", "label": "Body: Earth", "text": "body earth"},
        {"key": "mars", "label": "Body: Mars", "text": "body mars"},
        {"key": "jupiter", "label": "Body: Jupiter", "text": "body jupiter"},
        {"key": "saturn", "label": "Body: Saturn", "text": "body saturn"},
        {"key": "mercury", "label": "Body: Mercury", "text": "body mercury"},
        {"key": "venus", "label": "Body: Venus", "text": "body venus"},
        {"key": "uranus", "label": "Body: Uranus", "text": "body uranus"},
        {"key": "neptune", "label": "Body: Neptune", "text": "body neptune"},
        {"key": "moon body", "label": "Body: the Moon", "text": "body moon"},
        {"key": "sun", "label": "Body: the Sun", "text": "body sun"},
        {"key": "pluto", "label": "Body: Pluto", "text": "body pluto"},
        {"key": "zoom in", "label": "Zoom in", "text": "camera zoom in"},
        {"key": "zoom out", "label": "Zoom out", "text": "camera zoom out"},
        {"key": "reset", "label": "Reset camera", "text": "camera reset"},
        {"key": "1x", "label": "Speed 1x", "cmd": "time", "args": {"rate": 1}},
        {"key": "60x", "label": "Speed 60x", "cmd": "time", "args": {"rate": 60}},
        {"key": "600x", "label": "Speed 600x", "cmd": "time", "args": {"rate": 600}},
        {"key": "3600x", "label": "Speed 3600x", "cmd": "time", "args": {"rate": 3600}},
        {"key": "pause", "label": "Pause time", "cmd": "time", "args": {"mode": "pause"}},
        {"key": "now", "label": "Now (live time)", "cmd": "time", "args": {"mode": "live"}},
        {"key": "+1h", "label": "Step +1 hour", "cmd": "time", "args": {"step": 3600}},
        {"key": "-1h", "label": "Step -1 hour", "cmd": "time", "args": {"step": -3600}},
        {"key": "+1d", "label": "Step +1 day", "cmd": "time", "args": {"step": 86400}},
        {"key": "-1d", "label": "Step -1 day", "cmd": "time", "args": {"step": -86400}},
        {"key": "save 1", "label": "Bookmark save slot 1", "cmd": "bookmark", "args": {"op": "save", "name": "Bookmark 1", "slot": 1}},
        {"key": "load 1", "label": "Bookmark load slot 1", "cmd": "bookmark", "args": {"op": "load", "slot": 1}},
        {"key": "save 2", "label": "Bookmark save slot 2", "cmd": "bookmark", "args": {"op": "save", "name": "Bookmark 2", "slot": 2}},
        {"key": "load 2", "label": "Bookmark load slot 2", "cmd": "bookmark", "args": {"op": "load", "slot": 2}}
    ]

    onVisibleChanged: {
        if (visible) {
            input.text = "";
            fetchEvents();
            focusTimer.restart();
        }
    }

    Timer {
        id: focusTimer
        interval: 80
        onTriggered: input.forceActiveFocus()
    }

    Timer {
        id: searchTimer
        interval: 180
        onTriggered: root.runSearch()
    }

    function fetchEvents() {
        var from = root.st.unix || (Date.now() / 1000);
        root.client.send("events", {"from": from, "count": 8}, function (msg) {
            if (msg.ok) {
                root.events = msg.events || [];
                root.rebuild();
            }
        });
    }

    function runSearch() {
        var q = input.text.trim();
        root.seq += 1;
        var mine = root.seq;
        if (q.length < 2) {
            root.places = [];
            root.bodies = [];
            root.rebuild();
            return;
        }
        root.client.send("search", {"q": q, "limit": 8}, function (msg) {
            if (mine !== root.seq)
                return;
            if (msg.ok) {
                root.places = msg.results || [];
                root.bodies = msg.bodies || [];
            }
            root.rebuild();
        });
    }

    function rebuild() {
        var q = input.text.trim().toLowerCase();
        var out = [];
        for (var i = 0; i < root.commands.length; i++) {
            var c = root.commands[i];
            if (q === "" || c.key.indexOf(q) >= 0 || c.label.toLowerCase().indexOf(q) >= 0)
                out.push({"group": "cmd", "label": c.label, "detail": "command", "item": c});
        }
        for (var j = 0; j < root.events.length; j++) {
            var e = root.events[j];
            var title = e.title || e.kind || "";
            if (q === "" || title.toLowerCase().indexOf(q) >= 0)
                out.push({"group": "event", "label": title, "detail": Fmt.utcStamp(e.unix), "item": e});
        }
        for (var b = 0; b < root.bodies.length; b++) {
            var body = root.bodies[b];
            out.push({"group": "body", "label": "Fly to " + body.display, "detail": body.kind, "item": body});
        }
        for (var k = 0; k < root.places.length; k++) {
            var p = root.places[k];
            out.push({"group": "place", "label": p.name, "detail": (p.kind || "") + " " + (p.cc || ""), "item": p});
        }
        root.rows = out;
        list.currentIndex = 0;
    }

    function activate() {
        var row = root.rows[list.currentIndex];
        if (!row)
            return;
        if (row.group === "cmd") {
            if (row.item.text)
                root.client.send("text", {"line": row.item.text}, null);
            else
                root.client.send(row.item.cmd, row.item.args, null);
        } else if (row.group === "event") {
            root.client.send("watch", {"event": row.item}, null);
        } else if (row.group === "body") {
            root.client.send("text", {"line": "body " + row.item.name}, null);
        } else if (row.group === "place") {
            var p = row.item;
            root.client.send("goto", {"lat": p.lat, "lon": p.lon, "alt_km": p.view_alt_km || 420, "fly_s": 2.5}, null);
        }
        root.ui.paletteOpen = false;
    }

    TextInput {
        id: input
        width: parent.width
        color: Theme.ink
        selectionColor: Theme.accent
        font.family: Theme.mono
        font.pixelSize: Theme.fontBody + 2
        onTextChanged: {
            searchTimer.restart();
            root.rebuild();
        }
        Keys.onEscapePressed: root.ui.paletteOpen = false
        Keys.onUpPressed: list.currentIndex = Math.max(0, list.currentIndex - 1)
        Keys.onDownPressed: list.currentIndex = Math.min(list.count - 1, list.currentIndex + 1)
        Keys.onReturnPressed: root.activate()
        Keys.onEnterPressed: root.activate()
    }

    Text {
        width: parent.width
        text: "Enter runs  Esc closes  Up/Down selects"
        color: Theme.dim
        font.family: Theme.mono
        font.pixelSize: Theme.fontSmall
    }

    ListView {
        id: list
        width: parent.width
        height: Math.min(contentHeight, 320)
        clip: true
        model: root.rows
        currentIndex: 0

        delegate: Rectangle {
            required property var modelData
            required property int index
            width: list.width
            height: 24
            color: index === list.currentIndex ? Qt.rgba(1, 1, 1, 0.08) : "transparent"

            Text {
                anchors.left: parent.left
                anchors.leftMargin: 6
                anchors.verticalCenter: parent.verticalCenter
                width: parent.width - 170
                text: modelData.label
                elide: Text.ElideRight
                color: Theme.ink
                font.family: Theme.mono
                font.pixelSize: Theme.fontBody
            }
            Text {
                anchors.right: parent.right
                anchors.rightMargin: 6
                anchors.verticalCenter: parent.verticalCenter
                width: 160
                horizontalAlignment: Text.AlignRight
                text: modelData.detail
                elide: Text.ElideRight
                color: Theme.dim
                font.family: Theme.mono
                font.pixelSize: Theme.fontSmall
            }
            MouseArea {
                anchors.fill: parent
                onClicked: {
                    list.currentIndex = index;
                    root.activate();
                }
            }
        }
    }
}
