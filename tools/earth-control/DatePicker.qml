import QtQuick
import "Fmt.js" as Fmt

// Pick a date and time on a calendar, or click an eclipse to watch it.
Card {
    id: root

    required property var client
    required property var ui
    property var st: ({})

    implicitWidth: Theme.s(600)
    visible: ui.pickerOpen
    focus: visible
    gap: Theme.s(10)

    readonly property int minYear: 1900
    readonly property int maxYear: 2100
    property double selUnix: 0
    property int viewYear: 2026
    property int viewMonth: 0
    property bool useLocal: false
    property var eclipses: []

    function shift(u) {
        return useLocal ? -new Date(u * 1000).getTimezoneOffset() * 60 : 0;
    }
    function shown(u) {
        return new Date((u + shift(u)) * 1000);
    }
    readonly property var sel: shown(selUnix)
    readonly property var today: shown(st.unix || Date.now() / 1000)

    function follow() {
        viewYear = sel.getUTCFullYear();
        viewMonth = sel.getUTCMonth();
    }
    function clampUnix(u) {
        return Math.max(Date.UTC(minYear, 0, 1) / 1000, Math.min(Date.UTC(maxYear, 11, 31, 23, 59) / 1000, u));
    }
    function setParts(y, m, d, h, mi) {
        var u = Date.UTC(y, m, d, h, mi) / 1000;
        selUnix = clampUnix(u - shift(u));
        follow();
    }
    function pickDay(day) {
        setParts(viewYear, viewMonth, day, sel.getUTCHours(), sel.getUTCMinutes());
    }
    function step(seconds) {
        selUnix = clampUnix(selUnix + seconds);
        follow();
    }
    function moveMonth(delta) {
        var total = viewYear * 12 + viewMonth + delta;
        var y = Math.floor(total / 12);
        if (y < minYear || y > maxYear)
            return;
        viewYear = y;
        viewMonth = total - y * 12;
    }
    function close() {
        root.ui.pickerOpen = false;
    }
    function go() {
        root.client.send("time", {"at": selUnix}, null);
        close();
    }
    function backToLive() {
        root.client.send("time", {"mode": "live"}, null);
        close();
    }
    function watch(eclipse) {
        root.client.send("watch", {"event": eclipse}, null);
        close();
    }

    readonly property var cells: {
        var first = new Date(Date.UTC(viewYear, viewMonth, 1)).getUTCDay();
        var days = new Date(Date.UTC(viewYear, viewMonth + 1, 0)).getUTCDate();
        var out = [];
        for (var i = 0; i < 42; i++) {
            var d = i - first + 1;
            out.push(d >= 1 && d <= days ? d : 0);
        }
        return out;
    }
    // The days of the shown month that have an eclipse.
    readonly property var eclipseDays: {
        var out = {};
        for (var i = 0; i < eclipses.length; i++) {
            var d = shown(eclipses[i].unix);
            if (d.getUTCFullYear() === viewYear && d.getUTCMonth() === viewMonth)
                out[d.getUTCDate()] = true;
        }
        return out;
    }

    onVisibleChanged: {
        if (!visible)
            return;
        selUnix = Math.floor((st.unix || Date.now() / 1000) / 60) * 60;
        follow();
        var from = st.unix || Date.now() / 1000;
        client.send("events", {"from": from, "count": 8, "kinds": ["solar_eclipse", "lunar_eclipse"]}, function (msg) {
            if (msg.ok)
                root.eclipses = msg.events || [];
        });
        forceActiveFocus();
    }

    Keys.onEscapePressed: close()
    Keys.onReturnPressed: go()
    Keys.onEnterPressed: go()
    Keys.onLeftPressed: step(-86400)
    Keys.onRightPressed: step(86400)
    Keys.onUpPressed: step(-7 * 86400)
    Keys.onDownPressed: step(7 * 86400)

    Text {
        text: "Go to a date and time"
        color: Theme.ink
        font.family: Theme.sans
        font.pixelSize: Theme.fontLarge
        font.weight: Font.DemiBold
    }

    Row {
        width: parent.width
        spacing: Theme.s(16)

        // The calendar and the clock.
        Column {
            id: calendar
            width: Theme.s(322)
            spacing: Theme.s(8)

            Item {
                width: parent.width
                height: Theme.s(24)
                Row {
                    anchors.left: parent.left
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: Theme.s(4)
                    Pill {
                        label: "− 1 y"
                        onClicked: root.moveMonth(-12)
                    }
                    Pill {
                        label: "‹"
                        onClicked: root.moveMonth(-1)
                    }
                }
                Text {
                    anchors.centerIn: parent
                    text: Fmt.MONTHS[root.viewMonth] + " " + root.viewYear
                    color: Theme.ink
                    font.family: Theme.sans
                    font.pixelSize: Theme.fontBody
                    font.weight: Font.DemiBold
                }
                Row {
                    anchors.right: parent.right
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: Theme.s(4)
                    Pill {
                        label: "›"
                        onClicked: root.moveMonth(1)
                    }
                    Pill {
                        label: "+ 1 y"
                        onClicked: root.moveMonth(12)
                    }
                }
            }

            Grid {
                columns: 7
                spacing: Theme.s(2)

                Repeater {
                    model: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
                    delegate: Text {
                        required property string modelData
                        width: Theme.s(44)
                        horizontalAlignment: Text.AlignHCenter
                        text: modelData.toUpperCase()
                        color: Theme.faint
                        font.family: Theme.sans
                        font.pixelSize: Theme.fontTiny
                        font.weight: Font.Medium
                        font.letterSpacing: Theme.s(0.7)
                    }
                }
                Repeater {
                    model: root.cells
                    delegate: Rectangle {
                        id: cell
                        required property int modelData
                        readonly property bool chosen: modelData > 0 && root.sel.getUTCFullYear() === root.viewYear
                            && root.sel.getUTCMonth() === root.viewMonth && root.sel.getUTCDate() === modelData
                        readonly property bool isToday: modelData > 0 && root.today.getUTCFullYear() === root.viewYear
                            && root.today.getUTCMonth() === root.viewMonth && root.today.getUTCDate() === modelData
                        width: Theme.s(44)
                        height: Theme.s(28)
                        radius: Theme.s(7)
                        color: chosen ? Theme.accent : (dayArea.containsMouse && modelData > 0 ? Theme.hover : "transparent")
                        border.color: isToday && !chosen ? Theme.faint : "transparent"
                        border.width: 1

                        Text {
                            anchors.centerIn: parent
                            visible: cell.modelData > 0
                            text: cell.modelData
                            color: cell.chosen ? Theme.onFill : Theme.ink
                            font.family: Theme.sans
                            font.pixelSize: Theme.fontBody
                            font.weight: cell.chosen ? Font.DemiBold : Font.Normal
                            font.features: Theme.tabular
                        }
                        Rectangle {
                            visible: cell.modelData > 0 && !!root.eclipseDays[cell.modelData]
                            anchors.horizontalCenter: parent.horizontalCenter
                            anchors.bottom: parent.bottom
                            anchors.bottomMargin: Theme.s(2)
                            width: Theme.s(5)
                            height: width
                            radius: width / 2
                            color: cell.chosen ? Theme.onFill : Theme.warn
                        }
                        MouseArea {
                            id: dayArea
                            anchors.fill: parent
                            enabled: cell.modelData > 0
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.pickDay(cell.modelData)
                        }
                    }
                }
            }

            // Hours and minutes: click to step, or scroll for fine control.
            Item {
                width: parent.width
                height: Theme.s(30)

                Row {
                    anchors.left: parent.left
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: Theme.s(4)

                    Pill {
                        anchors.verticalCenter: parent.verticalCenter
                        label: "−"
                        onClicked: root.step(-3600)
                    }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        width: Theme.s(32)
                        horizontalAlignment: Text.AlignHCenter
                        text: Fmt.pad2(root.sel.getUTCHours())
                        color: Theme.ink
                        font.family: Theme.sans
                        font.pixelSize: Theme.fontLarge
                        font.weight: Font.DemiBold
                        font.features: Theme.tabular
                        MouseArea {
                            anchors.fill: parent
                            onWheel: wheel => root.step(wheel.angleDelta.y > 0 ? 3600 : -3600)
                        }
                    }
                    Pill {
                        anchors.verticalCenter: parent.verticalCenter
                        label: "+"
                        onClicked: root.step(3600)
                    }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        text: ":"
                        color: Theme.faint
                        font.family: Theme.sans
                        font.pixelSize: Theme.fontLarge
                    }
                    Pill {
                        anchors.verticalCenter: parent.verticalCenter
                        label: "−"
                        onClicked: root.step(-300)
                    }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        width: Theme.s(32)
                        horizontalAlignment: Text.AlignHCenter
                        text: Fmt.pad2(root.sel.getUTCMinutes())
                        color: Theme.ink
                        font.family: Theme.sans
                        font.pixelSize: Theme.fontLarge
                        font.weight: Font.DemiBold
                        font.features: Theme.tabular
                        MouseArea {
                            anchors.fill: parent
                            onWheel: wheel => root.step(wheel.angleDelta.y > 0 ? 60 : -60)
                        }
                    }
                    Pill {
                        anchors.verticalCenter: parent.verticalCenter
                        label: "+"
                        onClicked: root.step(300)
                    }
                }
                Row {
                    anchors.right: parent.right
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: Theme.s(4)
                    Pill {
                        label: "UTC"
                        active: !root.useLocal
                        onClicked: {
                            root.useLocal = false;
                            root.follow();
                        }
                    }
                    Pill {
                        label: "Local"
                        active: root.useLocal
                        onClicked: {
                            root.useLocal = true;
                            root.follow();
                        }
                    }
                }
            }
        }

        // Eclipses: one click to watch.
        Column {
            width: parent.width - calendar.width - Theme.s(16)
            spacing: Theme.s(4)

            Text {
                text: "ECLIPSES · CLICK TO WATCH"
                color: Theme.faint
                font.family: Theme.sans
                font.pixelSize: Theme.fontTiny
                font.weight: Font.Medium
                font.letterSpacing: Theme.s(0.7)
            }
            Repeater {
                model: root.eclipses
                delegate: Rectangle {
                    id: eclipseRow
                    required property var modelData
                    width: parent.width
                    height: Theme.s(38)
                    radius: Theme.s(7)
                    color: rowArea.containsMouse ? Theme.hover : "transparent"

                    Column {
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.margins: Theme.s(6)
                        anchors.verticalCenter: parent.verticalCenter
                        Text {
                            width: parent.width
                            text: eclipseRow.modelData.title || eclipseRow.modelData.kind
                            elide: Text.ElideRight
                            color: Theme.ink
                            font.family: Theme.sans
                            font.pixelSize: Theme.fontSmall
                        }
                        Text {
                            width: parent.width
                            text: Fmt.utcStamp(eclipseRow.modelData.unix)
                            color: Theme.faint
                            font.family: Theme.sans
                            font.pixelSize: Theme.s(10)
                            font.features: Theme.tabular
                        }
                    }
                    MouseArea {
                        id: rowArea
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: root.watch(eclipseRow.modelData)
                    }
                }
            }
        }
    }

    Item {
        width: parent.width
        height: Theme.s(28)

        Text {
            anchors.left: parent.left
            anchors.verticalCenter: parent.verticalCenter
            text: Fmt.dateLabel(root.selUnix) + "   " + Fmt.localHM(root.selUnix, -new Date(root.selUnix * 1000).getTimezoneOffset() / 60) + " your time"
            color: Theme.dim
            font.family: Theme.sans
            font.pixelSize: Theme.fontSmall
            font.features: Theme.tabular
        }
        Row {
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            spacing: Theme.s(5)
            Pill {
                label: "Back to live"
                onClicked: root.backToLive()
            }
            Pill {
                label: "Cancel"
                onClicked: root.close()
            }
            Pill {
                label: "Go"
                active: true
                onClicked: root.go()
            }
        }
    }
}
