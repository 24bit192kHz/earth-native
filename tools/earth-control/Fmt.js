.pragma library

// Formatting helpers for the earth-control panel. Every function accepts
// missing or null input and returns "--" instead of throwing or printing NaN.

function isNum(v) {
    return typeof v === "number" && isFinite(v);
}

function has(v) {
    return v !== undefined && v !== null;
}

function pad2(n) {
    return (n < 10 ? "0" : "") + n;
}

function num(v, digits) {
    if (!isNum(v))
        return "--";
    return v.toFixed(digits === undefined ? 0 : digits);
}

function pct(fraction) {
    return isNum(fraction) ? Math.round(fraction * 100) + "%" : "--";
}

function coord(lat, lon) {
    if (!isNum(lat) || !isNum(lon))
        return "--";
    return Math.abs(lat).toFixed(2) + (lat >= 0 ? "N" : "S") + " "
        + Math.abs(lon).toFixed(2) + (lon >= 0 ? "E" : "W");
}

function utcStamp(unix) {
    if (!isNum(unix))
        return "--";
    var d = new Date(unix * 1000);
    return d.getUTCFullYear() + "-" + pad2(d.getUTCMonth() + 1) + "-" + pad2(d.getUTCDate())
        + " " + pad2(d.getUTCHours()) + ":" + pad2(d.getUTCMinutes()) + " UTC";
}

function localHM(unix, offsetH) {
    if (!isNum(unix))
        return "--";
    var off = isNum(offsetH) ? offsetH : 0;
    var d = new Date((unix + off * 3600) * 1000);
    return pad2(d.getUTCHours()) + ":" + pad2(d.getUTCMinutes());
}

function utcOffset(h) {
    if (!isNum(h))
        return "";
    return "UTC" + (h >= 0 ? "+" : "-") + Math.abs(h);
}

function sunText(elev) {
    if (!isNum(elev))
        return "--";
    return num(elev, 0) + "° " + (elev >= 0 ? "day" : "night");
}

function age(sec) {
    if (!isNum(sec))
        return "--";
    sec = Math.max(0, Math.round(sec));
    if (sec < 60)
        return sec + "s";
    if (sec < 3600)
        return Math.round(sec / 60) + "m";
    if (sec < 86400)
        return Math.round(sec / 3600) + "h";
    return Math.round(sec / 86400) + "d";
}

function ageSince(nowUnix, thenUnix) {
    if (!isNum(nowUnix) || !isNum(thenUnix))
        return "--";
    return age(nowUnix - thenUnix);
}

// Renderer time mode and rate as live | paused | xN (negative rates: -xN).
function rateText(mode, rate) {
    if (mode === "live")
        return "live";
    if (mode === "paused" || !isNum(rate) || rate === 0)
        return "paused";
    var a = Math.abs(rate);
    var body = Math.abs(a - Math.round(a)) < 0.001 ? String(Math.round(a)) : a.toFixed(1);
    return (rate < 0 ? "-x" : "x") + body;
}

// Step labels such as +1h, -1d, +30m.
function signedStep(sec) {
    if (!isNum(sec))
        return "--";
    var sign = sec < 0 ? "-" : "+";
    var a = Math.abs(sec);
    if (a % 86400 === 0)
        return sign + (a / 86400) + "d";
    if (a % 3600 === 0)
        return sign + (a / 3600) + "h";
    return sign + Math.round(a / 60) + "m";
}
