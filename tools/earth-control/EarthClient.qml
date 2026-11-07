import QtQuick
import Quickshell
import Quickshell.Io

// Client for the renderer socket $XDG_RUNTIME_DIR/earth-native.sock.
// Subscribes at 10 Hz, keeps the latest state snapshot, and matches JSON replies
// to requests by id. Lines that do not start with "{" belong to the text grammar
// and are ignored here. Root is an Item so the Socket and Timer children have a
// default property to live in; it is never shown.
Item {
    id: client

    visible: false
    width: 0
    height: 0

    readonly property string runtimeDir: Quickshell.env("XDG_RUNTIME_DIR") || ""
    readonly property string socketPath: runtimeDir !== "" ? runtimeDir + "/earth-native.sock" : ""
    readonly property bool connected: sock.connected

    // Latest "state" message from the renderer. Named snapshot, not state,
    // because Item already has a state property.
    property var snapshot: ({})
    property bool hasState: false
    property double lastStateMs: 0
    readonly property bool controlOn: hasState && !!snapshot.control && snapshot.control !== "none"

    property var pending: ({})
    property int nextId: 0

    Socket {
        id: sock
        path: client.socketPath
        connected: client.socketPath !== ""

        parser: SplitParser {
            splitMarker: "\n"
            onRead: data => client.handleLine(data)
        }

        onConnectionStateChanged: {
            if (connected)
                client.onConnected();
            else
                client.onDisconnected();
        }

        onError: client.onDisconnected()
    }

    Timer {
        id: reconnect
        interval: 2000
        repeat: true
        running: client.socketPath !== "" && !sock.connected
        onTriggered: sock.connected = true
    }

    Timer {
        id: pruneTimer
        interval: 1000
        repeat: true
        running: true
        triggeredOnStart: true
        onTriggered: client.prune()
    }

    function onConnected() {
        client.sendRaw({"cmd": "subscribe", "hz": 10});
    }

    function onDisconnected() {
        client.hasState = false;
        client.snapshot = ({});
        var ids = Object.keys(client.pending);
        for (var i = 0; i < ids.length; i++) {
            var entry = client.pending[ids[i]];
            delete client.pending[ids[i]];
            if (entry && entry.cb)
                entry.cb({"ok": false, "error": "renderer disconnected"});
        }
    }

    function handleLine(line) {
        if (!line || line.charAt(0) !== "{")
            return;
        var msg = null;
        try {
            msg = JSON.parse(line);
        } catch (e) {
            return;
        }
        if (msg.type === "state") {
            client.snapshot = msg;
            client.hasState = true;
            client.lastStateMs = Date.now();
            return;
        }
        if (msg.id !== undefined && client.pending[msg.id] !== undefined) {
            var entry = client.pending[msg.id];
            delete client.pending[msg.id];
            if (entry.cb)
                entry.cb(msg);
        }
    }

    // cb(reply) runs once with the matching reply, or with ok:false on error.
    function send(cmd, args, cb) {
        if (!client.connected) {
            if (cb)
                cb({"ok": false, "error": "renderer not connected"});
            return;
        }
        client.nextId += 1;
        var id = client.nextId;
        client.pending[id] = {"cb": cb, "t": Date.now()};
        var req = {"cmd": cmd, "id": id};
        var extra = args || {};
        for (var k in extra)
            req[k] = extra[k];
        client.sendRaw(req);
    }

    function sendRaw(obj) {
        if (!sock.connected)
            return;
        sock.write(JSON.stringify(obj) + "\n");
        sock.flush();
    }

    function prune() {
        var now = Date.now();
        var ids = Object.keys(client.pending);
        for (var i = 0; i < ids.length; i++) {
            var entry = client.pending[ids[i]];
            if (now - entry.t > 15000) {
                delete client.pending[ids[i]];
                if (entry.cb)
                    entry.cb({"ok": false, "error": "timeout"});
            }
        }
    }
}
