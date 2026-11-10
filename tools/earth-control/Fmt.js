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
    // A forecast valid a little ahead (the aurora's) reads "in 20m", not "0s".
    if (thenUnix - nowUnix >= 60)
        return "in " + age(thenUnix - nowUnix);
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

// Short time mode for a badge: Live, Paused, 60x, -60x.
function modeLabel(mode, rate) {
    var t = rateText(mode, rate);
    if (t === "live")
        return "Live";
    if (t === "paused")
        return "Paused";
    return t.replace("x", "") + "\u00d7";
}

// "23.32° S  96.67° E".
function coordPretty(lat, lon) {
    if (!isNum(lat) || !isNum(lon))
        return "--";
    return Math.abs(lat).toFixed(2) + "° " + (lat >= 0 ? "N" : "S") + "   "
        + Math.abs(lon).toFixed(2) + "° " + (lon >= 0 ? "E" : "W");
}

// "Tue 10 Nov 2026" from a UTC time.
function utcDateLong(unix) {
    if (!isNum(unix))
        return "--";
    var d = new Date(unix * 1000);
    return ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][d.getUTCDay()] + " " + d.getUTCDate() + " "
        + ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][d.getUTCMonth()]
        + " " + d.getUTCFullYear();
}

// Time of day of the UTC clock as HH:MM.
function utcHM(unix) {
    return localHM(unix, 0);
}

// "Nov 9" from a UTC time.
function utcDay(unix) {
    if (!isNum(unix))
        return "--";
    var d = new Date(unix * 1000);
    return ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][d.getUTCMonth()] + " " + d.getUTCDate();
}

// "in 3d 4h", "in 2h 10m", or "--".
function until(nowUnix, thenUnix) {
    if (!isNum(nowUnix) || !isNum(thenUnix))
        return "--";
    var sec = Math.round(thenUnix - nowUnix);
    if (sec <= 0)
        return "now";
    var d = Math.floor(sec / 86400);
    var h = Math.floor(sec % 86400 / 3600);
    var m = Math.floor(sec % 3600 / 60);
    return d > 0 ? "in " + d + "d " + h + "h" : (h > 0 ? "in " + h + "h " + m + "m" : "in " + m + "m");
}

// How fresh a data source is: "good", "warn", "bad" or "none".
function freshness(nowUnix, thenUnix, goodSec, warnSec) {
    if (!isNum(nowUnix) || !isNum(thenUnix))
        return "none";
    var a = nowUnix - thenUnix;
    return a <= goodSec ? "good" : (a <= warnSec ? "warn" : "bad");
}

function capitalise(s) {
    return s ? s.charAt(0).toUpperCase() + s.slice(1) : "--";
}

// "2 Aug 2027, 10:25 UTC".
function dateLabel(unix) {
    if (!isNum(unix))
        return "--";
    var d = new Date(unix * 1000);
    return d.getUTCDate() + " " + MONTHS[d.getUTCMonth()] + " " + d.getUTCFullYear()
        + ", " + pad2(d.getUTCHours()) + ":" + pad2(d.getUTCMinutes()) + " UTC";
}

var MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

// A date inside free text: 2027-08-02, 2027/8/2 10:25, 2 aug 2027, august 2027.
// Returns {unix, used: [tokens it took]} (noon UTC without a time), or null.
function parseDate(text) {
    var tokens = String(text).toLowerCase().split(/[\s,]+/).filter(function (t) { return t.length > 0; });
    var used = [];
    var year = NaN, month = NaN, day = NaN, hour = 12, minute = 0;
    for (var i = 0; i < tokens.length; i++) {
        var t = tokens[i];
        var iso = /^(\d{4})[-\/.](\d{1,2})(?:[-\/.](\d{1,2}))?$/.exec(t);
        var clock = /^(\d{1,2}):(\d{2})$/.exec(t);
        var name = /^[a-z]{3,9}$/.test(t) ? monthIndex(t) : -1;
        if (iso) {
            year = +iso[1];
            month = +iso[2] - 1;
            day = iso[3] ? +iso[3] : 1;
            used.push(t);
        } else if (clock) {
            hour = +clock[1];
            minute = +clock[2];
            used.push(t);
        } else if (name >= 0) {
            month = name;
            used.push(t);
        } else if (/^\d{1,2}(st|nd|rd|th)?$/.test(t)) {
            day = parseInt(t, 10);
            used.push(t);
        } else if (/^\d{4}$/.test(t)) {
            year = +t;
            used.push(t);
        } else if (t === "utc" || t === "gmt") {
            used.push(t);
        }
    }
    if (!isNum(year) || !isNum(month))
        return null;
    if (!isNum(day))
        day = 1;
    if (year < 1900 || year > 2100 || hour > 23 || minute > 59)
        return null;
    var ms = Date.UTC(year, month, day, hour, minute);
    var check = new Date(ms);
    if (check.getUTCMonth() !== month || check.getUTCDate() !== day)
        return null;
    return {"unix": ms / 1000, "used": used};
}

function monthIndex(word) {
    var names = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
    for (var i = 0; i < 12; i++)
        if (names[i] === word || names[i].slice(0, 3) === word)
            return i;
    return -1;
}
