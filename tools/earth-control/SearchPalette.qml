import QtQuick
import "Fmt.js" as Fmt

// Centre search palette: places (search), events (events) and a static command list.
// Keyboard focus is held by the overlay only while this is open.
Card {
    id: root

    required property var client
    required property var ui
    property var st: ({})

    implicitWidth: Theme.s(520)
    gap: Theme.s(6)
    visible: ui.paletteOpen

    property var places: []
    property var bodies: []
    property var events: []
    property var eclipses: []
    property var rows: []
    property int seq: 0

    readonly property var commands: [
        {"cat": "Views", "key": "iss", "label": "ISS view", "text": "camera live"},
        {"cat": "Views", "key": "globe", "label": "Globe view", "text": "camera globe"},
        {"cat": "Views", "key": "moon", "label": "Moon, Artemis II far side", "text": "camera moon"},
        {"cat": "Views", "key": "artemis", "label": "Aboard Orion at Earthset", "text": "camera artemis"},
        {"cat": "Views", "key": "earthset", "label": "Earthset, 400 mm", "text": "camera artemis earth 0 0 5.2"},
        {"cat": "Worlds", "key": "earth", "label": "Earth", "text": "body earth"},
        {"cat": "Worlds", "key": "moon body", "label": "The Moon", "text": "body moon"},
        {"cat": "Worlds", "key": "sun", "label": "The Sun", "text": "body sun"},
        {"cat": "Worlds", "key": "mercury", "label": "Mercury", "text": "body mercury"},
        {"cat": "Worlds", "key": "venus", "label": "Venus", "text": "body venus"},
        {"cat": "Worlds", "key": "mars", "label": "Mars", "text": "body mars"},
        {"cat": "Worlds", "key": "jupiter", "label": "Jupiter", "text": "body jupiter"},
        {"cat": "Worlds", "key": "saturn", "label": "Saturn", "text": "body saturn"},
        {"cat": "Worlds", "key": "uranus", "label": "Uranus", "text": "body uranus"},
        {"cat": "Worlds", "key": "neptune", "label": "Neptune", "text": "body neptune"},
        {"cat": "Worlds", "key": "pluto", "label": "Pluto", "text": "body pluto"},
        {"cat": "Camera", "key": "zoom in", "label": "Zoom in", "text": "camera zoom in"},
        {"cat": "Camera", "key": "zoom out", "label": "Zoom out", "text": "camera zoom out"},
        {"cat": "Camera", "key": "reset", "label": "Reset camera", "text": "camera reset"},
        {"cat": "Time", "key": "date calendar pick", "label": "Pick a date and time", "picker": true},
        {"cat": "Time", "key": "now", "label": "Live time", "cmd": "time", "args": {"mode": "live"}},
        {"cat": "Time", "key": "pause", "label": "Pause", "cmd": "time", "args": {"mode": "pause"}},
        {"cat": "Time", "key": "1x", "label": "Speed 1x", "cmd": "time", "args": {"rate": 1}},
        {"cat": "Time", "key": "60x", "label": "Speed 60x", "cmd": "time", "args": {"rate": 60}},
        {"cat": "Time", "key": "600x", "label": "Speed 600x", "cmd": "time", "args": {"rate": 600}},
        {"cat": "Time", "key": "3600x", "label": "Speed 3600x", "cmd": "time", "args": {"rate": 3600}},
        {"cat": "Time", "key": "+1h", "label": "Step forward 1 hour", "cmd": "time", "args": {"step": 3600}},
        {"cat": "Time", "key": "-1h", "label": "Step back 1 hour", "cmd": "time", "args": {"step": -3600}},
        {"cat": "Time", "key": "+1d", "label": "Step forward 1 day", "cmd": "time", "args": {"step": 86400}},
        {"cat": "Time", "key": "-1d", "label": "Step back 1 day", "cmd": "time", "args": {"step": -86400}},
        {"cat": "Bookmarks", "key": "save 1", "label": "Save to slot 1", "cmd": "bookmark", "args": {"op": "save", "name": "Bookmark 1", "slot": 1}},
        {"cat": "Bookmarks", "key": "load 1", "label": "Open slot 1", "cmd": "bookmark", "args": {"op": "load", "slot": 1}},
        {"cat": "Bookmarks", "key": "save 2", "label": "Save to slot 2", "cmd": "bookmark", "args": {"op": "save", "name": "Bookmark 2", "slot": 2}},
        {"cat": "Bookmarks", "key": "load 2", "label": "Open slot 2", "cmd": "bookmark", "args": {"op": "load", "slot": 2}}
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
        root.client.send("events", {"from": from, "count": 30, "kinds": ["solar_eclipse", "lunar_eclipse"]}, function (msg) {
            if (msg.ok) {
                root.eclipses = msg.events || [];
                root.rebuild();
            }
        });
    }

    // Splits what was typed: a date, words about eclipses, years, and the rest
    // (a place), so "2027 eclipse saudi arabia" finds both.
    function queryParts() {
        var q = input.text.trim().toLowerCase();
        var date = Fmt.parseDate(q);
        var words = q.split(/[\s,]+/).filter(w => w.length > 0);
        var eclipseWords = [];
        var years = [];
        var rest = [];
        for (var i = 0; i < words.length; i++) {
            var w = words[i];
            if (["eclipse", "eclipses", "solar", "lunar", "total", "annular", "partial", "penumbral"].indexOf(w) >= 0)
                eclipseWords.push(w);
            else if (/^\d{4}$/.test(w))
                years.push(w);
            else if (!date || date.used.indexOf(w) < 0)
                rest.push(w);
        }
        var plain = !date && eclipseWords.length === 0;
        return {"q": q, "date": date, "eclipseWords": eclipseWords, "years": years, "placeQuery": plain ? q : rest.join(" ")};
    }

    function runSearch() {
        var q = queryParts().placeQuery;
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

    function degreesApart(a, b) {
        var r = Math.PI / 180;
        var c = Math.sin(a.lat * r) * Math.sin(b.lat * r) + Math.cos(a.lat * r) * Math.cos(b.lat * r) * Math.cos((a.lon - b.lon) * r);
        return Math.acos(Math.max(-1, Math.min(1, c))) / r;
    }

    function addGroup(out, title, items) {
        if (!items.length)
            return;
        out.push({"header": true, "label": title});
        for (var i = 0; i < items.length; i++)
            out.push(items[i]);
    }

    function rebuild() {
        var parts = queryParts();
        var q = parts.q;
        var byCat = {};
        var cats = [];
        for (var i = 0; i < root.commands.length; i++) {
            var c = root.commands[i];
            if (q !== "" && c.key.indexOf(q) < 0 && c.label.toLowerCase().indexOf(q) < 0 && c.cat.toLowerCase().indexOf(q) < 0)
                continue;
            if (!byCat[c.cat]) {
                byCat[c.cat] = [];
                cats.push(c.cat);
            }
            byCat[c.cat].push({"group": "cmd", "label": c.label, "detail": "", "item": c});
        }
        var evs = [];
        for (var j = 0; j < root.events.length; j++) {
            var e = root.events[j];
            var title = e.title || e.kind || "";
            if (q === "" || title.toLowerCase().indexOf(q) >= 0)
                evs.push({"group": "event", "label": title, "detail": Fmt.utcStamp(e.unix), "item": e});
        }
        var bodies = [];
        for (var b = 0; b < root.bodies.length; b++) {
            var body = root.bodies[b];
            bodies.push({"group": "body", "label": body.display, "detail": body.kind, "item": body});
        }
        var places = [];
        for (var k = 0; k < root.places.length; k++) {
            var p = root.places[k];
            places.push({"group": "place", "label": p.name, "detail": ((p.kind || "") + " " + (p.cc || "")).trim(), "item": p});
        }
        // With a place named too, an eclipse is watched from over that place.
        var from = parts.eclipseWords.length > 0 && root.places.length > 0 ? root.places[0] : null;
        var eclipses = [];
        for (var x = 0; x < root.eclipses.length; x++) {
            var ec = root.eclipses[x];
            var name = (ec.title || "").toLowerCase();
            var stamp = Fmt.utcStamp(ec.unix);
            var wanted = parts.eclipseWords.every(w => name.indexOf(w.replace("eclipses", "eclipse")) >= 0)
                && parts.years.every(y => stamp.indexOf(y) === 0);
            if (q !== "" && parts.eclipseWords.length === 0 && parts.years.length === 0)
                wanted = false;
            if (!wanted || (q === "" && eclipses.length >= 4))
                continue;
            var solar = ec.kind === "solar_eclipse";
            var item = solar && from ? Object.assign({}, ec, {"lat": from.lat, "lon": from.lon}) : ec;
            eclipses.push({"group": "event", "label": (ec.title || ec.kind) + (solar && from ? ", from " + from.name : ""), "detail": stamp, "item": item,
                "away": solar && from ? root.degreesApart(ec, from) : 999});
        }
        // A place named: the solar eclipse whose peak is nearest it comes first.
        if (from)
            eclipses.sort((p1, p2) => p1.away - p2.away);
        var out = [];
        if (parts.date)
            addGroup(out, "Date", [{"group": "date", "label": "Go to " + Fmt.dateLabel(parts.date.unix), "detail": "", "item": parts.date}]);
        if (q !== "")
            addGroup(out, "Eclipses", eclipses);
        addGroup(out, "Places", places);
        addGroup(out, "Fly to", bodies);
        for (var n = 0; n < cats.length; n++) {
            addGroup(out, cats[n], byCat[cats[n]]);
            if (q === "" && cats[n] === "Views")
                addGroup(out, "Eclipses", eclipses);
        }
        addGroup(out, q === "" ? "Coming up" : "Events", evs);
        root.rows = out;
        list.currentIndex = out.length > 1 ? 1 : 0;
        list.positionViewAtBeginning();
    }

    // Move the selection, stepping over the group titles.
    function move(step) {
        var i = list.currentIndex + step;
        while (i >= 0 && i < root.rows.length && root.rows[i].header)
            i += step;
        if (i < 0 || i >= root.rows.length)
            return;
        list.currentIndex = i;
        list.positionViewAtIndex(i <= 1 ? 0 : i, ListView.Contain);
    }

    function activate() {
        var row = root.rows[list.currentIndex];
        if (!row || row.header)
            return;
        if (row.group === "cmd") {
            if (row.item.picker)
                root.ui.pickerOpen = true;
            else if (row.item.text)
                root.client.send("text", {"line": row.item.text}, null);
            else
                root.client.send(row.item.cmd, row.item.args, null);
        } else if (row.group === "date") {
            root.client.send("time", {"at": row.item.unix}, null);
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

    Rectangle {
        width: parent.width
        height: Theme.s(40)
        radius: Theme.s(10)
        color: Theme.inset
        border.color: input.activeFocus ? Qt.rgba(Theme.accent.r, Theme.accent.g, Theme.accent.b, 0.7) : Theme.hairline
        border.width: 1

        Text {
            anchors.left: input.left
            anchors.verticalCenter: parent.verticalCenter
            visible: input.text === ""
            text: "Search places, worlds, eclipses, or a date like 2027-08-02"
            color: Theme.faint
            font.family: Theme.sans
            font.pixelSize: Theme.fontBody
        }
        TextInput {
            id: input
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: Theme.s(13)
            anchors.verticalCenter: parent.verticalCenter
            color: Theme.ink
            selectionColor: Theme.accent
            selectedTextColor: Theme.onFill
            font.family: Theme.sans
            font.pixelSize: Theme.fontBody
            clip: true
            onTextChanged: {
                searchTimer.restart();
                root.rebuild();
            }
            Keys.onEscapePressed: root.ui.paletteOpen = false
            Keys.onUpPressed: root.move(-1)
            Keys.onDownPressed: root.move(1)
            Keys.onReturnPressed: root.activate()
            Keys.onEnterPressed: root.activate()
        }
    }

    ListView {
        id: list
        width: parent.width
        height: Math.min(contentHeight, Theme.s(400))
        clip: true
        model: root.rows
        currentIndex: 0
        boundsBehavior: Flickable.StopAtBounds

        delegate: Rectangle {
            required property var modelData
            required property int index
            readonly property bool isHeader: !!modelData.header
            readonly property bool selected: index === list.currentIndex && !isHeader
            width: list.width
            height: isHeader ? Theme.s(26) : Theme.s(30)
            radius: Theme.s(7)
            color: selected ? Theme.hover : "transparent"

            Rectangle {
                visible: parent.selected
                x: 0
                y: Theme.s(6)
                width: Theme.s(3)
                height: parent.height - Theme.s(12)
                radius: width / 2
                color: Theme.accent
            }
            Text {
                anchors.left: parent.left
                anchors.leftMargin: parent.isHeader ? Theme.s(4) : Theme.s(12)
                anchors.verticalCenter: parent.verticalCenter
                anchors.verticalCenterOffset: parent.isHeader ? Theme.s(4) : 0
                width: parent.width - Theme.s(170)
                text: parent.isHeader ? parent.modelData.label.toUpperCase() : parent.modelData.label
                elide: Text.ElideRight
                color: parent.isHeader ? Theme.faint : Theme.ink
                font.family: Theme.sans
                font.pixelSize: parent.isHeader ? Theme.fontTiny : Theme.fontBody
                font.weight: parent.isHeader ? Font.Medium : Font.Normal
                font.letterSpacing: parent.isHeader ? Theme.s(0.7) : 0
            }
            Text {
                visible: !parent.isHeader
                anchors.right: parent.right
                anchors.rightMargin: Theme.s(8)
                anchors.verticalCenter: parent.verticalCenter
                width: Theme.s(160)
                horizontalAlignment: Text.AlignRight
                text: parent.modelData.detail || ""
                elide: Text.ElideRight
                color: Theme.faint
                font.family: Theme.sans
                font.pixelSize: Theme.fontSmall
                font.features: Theme.tabular
            }
            MouseArea {
                anchors.fill: parent
                enabled: !parent.isHeader
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                // A real pointer move only: rows scrolling under a still pointer must not steal the keyboard's selection.
                onPositionChanged: list.currentIndex = parent.index
                onClicked: {
                    list.currentIndex = parent.index;
                    root.activate();
                }
            }
        }
    }

    Text {
        visible: root.rows.length === 0
        width: parent.width
        text: "No matches"
        color: Theme.dim
        font.family: Theme.sans
        font.pixelSize: Theme.fontBody
        horizontalAlignment: Text.AlignHCenter
    }

    Rectangle {
        width: parent.width
        height: 1
        color: Theme.hairline
    }
    Text {
        width: parent.width
        text: "↑ ↓  select     ↵  run     esc  close"
        color: Theme.faint
        font.family: Theme.sans
        font.pixelSize: Theme.fontSmall
    }
}
