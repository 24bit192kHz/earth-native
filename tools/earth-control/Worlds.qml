import QtQuick
import "Fmt.js" as Fmt

// Where else: the worlds in their order from the Sun, each in the colour its
// sunlight was measured to have, the moons of the one in view, then the view
// and the sky.
Column {
    id: root

    required property var client
    required property var ui
    property var st: ({})
    readonly property bool onEarth: !st.body || st.body === "earth"
    readonly property bool maxLook: !!st.data && st.data.cloud_look === "unreal"
    readonly property var worlds: [
        {"name": "sun", "label": "The Sun", "size": 17, "tone": "#ffffff"},
        {"name": "mercury", "label": "Mercury", "size": 6, "tone": "#a09684"},
        {"name": "venus", "label": "Venus", "size": 9, "tone": "#f3eee2"},
        {"name": "earth", "label": "Earth", "size": 9, "tone": "#8fa9d6"},
        {"name": "moon", "label": "The Moon", "size": 5, "tone": "#a0988d"},
        {"name": "mars", "label": "Mars", "size": 7, "tone": "#c08a5e"},
        {"name": "jupiter", "label": "Jupiter", "size": 15, "tone": "#e1decc"},
        {"name": "saturn", "label": "Saturn", "size": 13, "tone": "#e1d1b1"},
        {"name": "uranus", "label": "Uranus", "size": 11, "tone": "#b7dee1"},
        {"name": "neptune", "label": "Neptune", "size": 11, "tone": "#9ac1da"},
        {"name": "pluto", "label": "Pluto", "size": 5, "tone": "#daceb8"}
    ]
    readonly property var world: st.world || ({"name": st.body || "earth", "display": "Earth", "family": []})
    readonly property string planet: world.parent ? world.parent.name : world.name
    // The planet and its moons; the Earth's Moon stands among the worlds.
    readonly property var family: planet === "earth" ? [] : (world.family || [])
    property string pointed: ""

    spacing: Theme.s(4)

    function go(line) {
        client.send("text", {"line": line}, null);
    }

    Row {
        anchors.right: parent.right
        spacing: Theme.s(8)

        Text {
            anchors.verticalCenter: parent.verticalCenter
            text: root.pointed !== "" ? "Fly to " + root.pointed.replace("The ", "the ") : ""
            color: Theme.ink
            font.family: Theme.face
            font.pixelSize: Theme.body
        }
        Repeater {
            model: root.worlds
            delegate: Item {
                id: world
                required property var modelData
                readonly property bool here: root.world.name === modelData.name
                    || (root.planet === modelData.name && modelData.name !== "earth")
                width: Math.max(Theme.s(modelData.size + (modelData.name === "saturn" ? 14 : 0)), Theme.s(17))
                height: Theme.s(34)

                Rectangle {
                    anchors.centerIn: parent
                    width: Theme.s(world.modelData.size)
                    height: width
                    radius: width / 2
                    color: world.modelData.tone
                    antialiasing: true
                    scale: spot.containsMouse ? 1.25 : 1
                    Behavior on scale { NumberAnimation { duration: 120 } }
                }
                // Saturn's rings.
                Rectangle {
                    visible: world.modelData.name === "saturn"
                    anchors.centerIn: parent
                    width: Theme.s(27)
                    height: Math.max(1, Theme.s(1.6))
                    radius: height / 2
                    color: world.modelData.tone
                    rotation: -14
                    antialiasing: true
                }
                Rectangle {
                    visible: world.here
                    anchors.horizontalCenter: parent.horizontalCenter
                    anchors.bottom: parent.bottom
                    width: Theme.s(14)
                    height: Math.max(1, Theme.s(1.5))
                    color: Theme.sun
                }
                MouseArea {
                    id: spot
                    anchors.fill: parent
                    anchors.margins: -Theme.s(4)
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onContainsMouseChanged: {
                        if (containsMouse)
                            root.pointed = world.modelData.label;
                        else if (root.pointed === world.modelData.label)
                            root.pointed = "";
                    }
                    onClicked: root.go("body " + world.modelData.name)
                }
            }
        }
    }
    Row {
        anchors.right: parent.right
        visible: root.family.length > 0

        Repeater {
            model: root.family
            delegate: Word {
                required property var modelData
                label: modelData.display
                quiet: true
                active: root.world.name === modelData.name
                onClicked: root.go("body " + modelData.name)
            }
        }
    }
    Row {
        anchors.right: parent.right

        Word {
            visible: root.world.name !== "sun"
            label: root.onEarth ? "From the ISS" : "From low orbit"
            active: root.st.view === "iss" || root.st.view === "orbit"
            onClicked: root.go("camera orbit")
        }
        Word {
            label: "Whole " + (root.world.display || "Earth")
            active: root.st.view === "globe" || root.st.view === "fixed"
            onClicked: root.go("camera globe")
        }
        Item { width: Theme.s(18); height: 1 }
        Row {
            visible: root.onEarth
            Word {
                label: "Live clouds"
                active: !root.maxLook
                onClicked: root.client.send("clouds", {"look": "live"}, null)
            }
            Word {
                label: "Max realism"
                active: root.maxLook
                onClicked: root.client.send("clouds", {"look": "unreal"}, null)
            }
            Item { width: Theme.s(18); height: 1 }
        }
        Word {
            label: "Search"
            onClicked: root.ui.summon("palette")
        }
        Word {
            label: "Keys"
            onClicked: root.ui.summon("help")
        }
    }
    Row {
        anchors.right: parent.right
        visible: !!root.st.next_event

        Text {
            anchors.verticalCenter: parent.verticalCenter
            text: Fmt.nextEvent(root.st)
            color: Theme.dim
            font.family: Theme.face
            font.pixelSize: Theme.body
        }
        Word {
            label: "Watch"
            onClicked: root.client.send("watch", {"event": root.st.next_event}, null)
        }
    }
}
