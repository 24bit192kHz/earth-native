import QtQuick
import "Fmt.js" as Fmt

// Centre search palette: the world one is at first (its views, its places, its
// moons), then the other worlds, the clock, and what the Earth has to offer.
// Keyboard focus is held by the overlay only while this is open.
Sheet {
    id: root

    required property var client
    required property var ui
    property var st: ({})

    implicitWidth: Theme.s(520)
    visible: ui.paletteOpen

    property var places: []
    property var bodies: []
    property var events: []
    property var eclipses: []
    property var rows: []
    property int seq: 0

    readonly property var world: st.world || ({"name": "earth", "display": "Earth", "family": []})
    readonly property string worldName: world.name
    readonly property bool away: worldName !== "earth"
    property var known: []

    // Arrived at another world with the search open: its places, not the last one's.
    onWorldNameChanged: if (visible) {
        root.known = [];
        rebuild();
        fetchKnown();
        searchTimer.restart();
    }

    readonly property var views: away ? [
        {"cat": "At " + Fmt.inText(world.display), "key": "iss orbit", "label": "From low orbit, as the ISS sees the Earth", "text": "camera orbit", "not": "sun"},
        {"cat": "At " + Fmt.inText(world.display), "key": "globe", "label": "Whole " + world.display, "text": "camera globe"}
    ] : []
    readonly property var commands: [
        {"cat": "Views", "key": "iss home", "label": "From the ISS", "text": "camera live"},
        {"cat": "Views", "key": "globe", "label": "Whole Earth", "text": "camera globe", "only": "earth"},
        {"cat": "Views", "key": "moon", "label": "Moon, Artemis II far side", "text": "camera moon"},
        {"cat": "Views", "key": "artemis", "label": "Aboard Orion at Earthset", "text": "camera artemis"},
        {"cat": "Views", "key": "earthset", "label": "Earthset, 400 mm", "text": "camera artemis earth 0 0 5.2"},
        {"cat": "Fly to", "key": "earth", "label": "Earth", "text": "body earth"},
        {"cat": "Fly to", "key": "moon body", "label": "The Moon", "text": "body moon"},
        {"cat": "Fly to", "key": "sun", "label": "The Sun", "text": "body sun"},
        {"cat": "Fly to", "key": "mercury", "label": "Mercury", "text": "body mercury"},
        {"cat": "Fly to", "key": "venus", "label": "Venus", "text": "body venus"},
        {"cat": "Fly to", "key": "mars", "label": "Mars", "text": "body mars"},
        {"cat": "Fly to", "key": "jupiter", "label": "Jupiter", "text": "body jupiter"},
        {"cat": "Fly to", "key": "saturn", "label": "Saturn", "text": "body saturn"},
        {"cat": "Fly to", "key": "uranus", "label": "Uranus", "text": "body uranus"},
        {"cat": "Fly to", "key": "neptune", "label": "Neptune", "text": "body neptune"},
        {"cat": "Fly to", "key": "pluto", "label": "Pluto", "text": "body pluto"},
        {"cat": "Camera", "key": "zoom in", "label": "Zoom in", "text": "camera zoom in"},
        {"cat": "Camera", "key": "zoom out", "label": "Zoom out", "text": "camera zoom out"},
        {"cat": "Camera", "key": "reset", "label": "Reset camera", "text": "camera reset"},
        {"cat": "Time", "key": "date calendar pick", "label": "Pick a date and time", "picker": true},
        {"cat": "Time", "key": "now", "label": "Back to now", "cmd": "time", "args": {"mode": "live"}},
        {"cat": "Time", "key": "pause", "label": "Pause", "cmd": "time", "args": {"mode": "pause"}},
        {"cat": "Time", "key": "1x", "label": "Normal speed", "cmd": "time", "args": {"rate": 1}},
        {"cat": "Time", "key": "60x", "label": "60 times faster", "cmd": "time", "args": {"rate": 60}},
        {"cat": "Time", "key": "600x", "label": "600 times faster", "cmd": "time", "args": {"rate": 600}},
        {"cat": "Time", "key": "3600x", "label": "An hour every second", "cmd": "time", "args": {"rate": 3600}},
        {"cat": "Time", "key": "+1h", "label": "One hour ahead", "cmd": "time", "args": {"step": 3600}},
        {"cat": "Time", "key": "-1h", "label": "One hour back", "cmd": "time", "args": {"step": -3600}},
        {"cat": "Time", "key": "+1d", "label": "One day ahead", "cmd": "time", "args": {"step": 86400}},
        {"cat": "Time", "key": "-1d", "label": "One day back", "cmd": "time", "args": {"step": -86400}},
        {"cat": "Bookmarks", "key": "save 1", "label": "Save to slot 1", "cmd": "bookmark", "args": {"op": "save", "name": "Bookmark 1", "slot": 1}},
        {"cat": "Bookmarks", "key": "load 1", "label": "Open slot 1", "cmd": "bookmark", "args": {"op": "load", "slot": 1}},
        {"cat": "Bookmarks", "key": "save 2", "label": "Save to slot 2", "cmd": "bookmark", "args": {"op": "save", "name": "Bookmark 2", "slot": 2}},
        {"cat": "Bookmarks", "key": "load 2", "label": "Open slot 2", "cmd": "bookmark", "args": {"op": "load", "slot": 2}}
    ]

    // Opened by key while the panel was hidden, the sheet is made visible: no
    // change of visibility tells it so.
    Component.onCompleted: if (visible) opened()
    onVisibleChanged: if (visible) opened()

    function opened() {
        input.text = "";
        root.known = [];
        rebuild();
        fetchKnown();
        fetchEvents();
        focusTimer.restart();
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

    // What there is to see at this world. (The Earth's places are for typing.)
    function fetchKnown() {
        if (!root.away)
            return;
        var body = root.world.name;
        root.client.send("places", {"body": body, "limit": 6}, function (msg) {
            if (msg.ok && msg.body === body) {
                root.known = msg.results || [];
                root.rebuild();
            }
        });
    }

    function placeRow(p) {
        var detail = p.kind === "admin1" ? "region" : (p.kind || "");
        if (p.body && p.body !== "earth")
            detail += (p.body !== root.world.name ? " on " + Fmt.inText(p.on) : "") + (Fmt.isNum(p.sun_elev) && p.sun_elev < 0 ? ", dark now" : "");
        else
            detail += " " + (p.cc || "") + (root.away ? " on Earth" : "");
        return {"group": "place", "label": p.name, "detail": detail.trim(), "item": p};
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
        root.client.send("search", {"q": q, "limit": 8, "body": root.world.name}, function (msg) {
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
        var commands = root.views.concat(root.commands);
        for (var i = 0; i < commands.length; i++) {
            var c = commands[i];
            if ((c.only && c.only !== root.world.name) || c.not === root.world.name || c.text === "body " + root.world.name)
                continue;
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
            places.push(root.placeRow(root.places[k]));
        }
        // With a place named too, an eclipse is watched from over that place.
        var ground = root.places.filter(p => !p.body || p.body === "earth");
        var from = parts.eclipseWords.length > 0 && ground.length > 0 ? ground[0] : null;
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
            // Away from the Earth its views are the way home, after the rest.
            var home = root.away && cats[n] === "Views";
            if (!home)
                addGroup(out, cats[n], byCat[cats[n]]);
            if (q === "" && n === 0 && root.away) {
                addGroup(out, "Places on " + Fmt.inText(root.world.display), root.known.map(root.placeRow));
                var family = root.world.family || [];
                if (family.length > 1)
                    addGroup(out, Fmt.capitalise(Fmt.inText(family[0].display)) + (family.length > 2 ? " and its moons" : " and its moon"),
                        family.filter(f => f.name !== root.world.name).map(f => ({"group": "body", "label": f.display, "detail": "", "item": f})));
            }
            if (q === "" && !root.away && cats[n] === "Views")
                addGroup(out, "Eclipses", eclipses);
        }
        if (root.away && byCat["Views"])
            addGroup(out, "Back at the Earth", byCat["Views"]);
        if (q === "" && root.away)
            addGroup(out, "Eclipses on the Earth", eclipses);
        addGroup(out, q === "" ? "Coming up" + (root.away ? " at the Earth" : "") : "Events", evs);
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
            if (row.item.picker) {
                root.ui.summon("date");
                return;
            }
            if (row.item.text)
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
            root.client.send("goto", {"body": p.body || "earth", "lat": p.lat, "lon": p.lon, "alt_km": p.view_alt_km || 420, "fly_s": 2.5}, null);
        }
        root.ui.paletteOpen = false;
    }

    Item {
        width: parent.width
        height: Theme.s(34)

        Text {
            anchors.left: input.left
            anchors.verticalCenter: input.verticalCenter
            visible: input.text === ""
            text: root.away ? "A place on " + Fmt.inText(root.world.display) + ", a world, an eclipse, or a date" : "A place, a world, an eclipse, or a date"
            color: Theme.faint
            font.family: Theme.face
            font.pixelSize: Theme.s(16)
        }
        TextInput {
            id: input
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            color: Theme.ink
            selectionColor: Theme.sun
            selectedTextColor: Theme.shade
            font.family: Theme.face
            font.pixelSize: Theme.s(16)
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
        Rectangle {
            anchors.bottom: parent.bottom
            width: parent.width
            height: Math.max(1, Theme.s(1.5))
            color: Theme.sun
        }
    }

    ListView {
        id: list
        x: -Theme.s(10)
        width: parent.width + Theme.s(20)
        height: Math.min(contentHeight, Theme.s(430))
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
            height: isHeader ? Theme.s(index === 0 ? 24 : 34) : Theme.s(27)
            radius: Theme.s(4)
            color: selected ? Theme.sun : "transparent"

            Text {
                anchors.left: parent.left
                anchors.leftMargin: Theme.s(10)
                anchors.bottom: parent.bottom
                anchors.bottomMargin: Theme.s(6)
                width: parent.width - Theme.s(190)
                text: parent.modelData.label
                elide: Text.ElideRight
                color: parent.isHeader ? Theme.faint : (parent.selected ? Theme.shade : Theme.ink)
                font.family: Theme.face
                font.pixelSize: parent.isHeader ? Theme.small : Theme.body
            }
            Text {
                visible: !parent.isHeader
                anchors.right: parent.right
                anchors.rightMargin: Theme.s(10)
                anchors.bottom: parent.bottom
                anchors.bottomMargin: Theme.s(6)
                width: Theme.s(170)
                horizontalAlignment: Text.AlignRight
                text: parent.modelData.detail || ""
                elide: Text.ElideRight
                color: parent.selected ? Theme.shade : Theme.faint
                font.family: Theme.face
                font.pixelSize: Theme.small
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
        text: "Nothing by that name. Try a city, a moon, or a year with \u201ceclipse\u201d."
        color: Theme.dim
        font.family: Theme.face
        font.pixelSize: Theme.body
        wrapMode: Text.WordWrap
    }
}
