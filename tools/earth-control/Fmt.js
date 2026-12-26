.pragma library

// Formatting helpers for the earth-control panel. Every function accepts
// missing or null input and returns "--" instead of throwing or printing NaN.

function isNum(v) {
    return typeof v === "number" && isFinite(v);
}

function pad2(n) {
    return (n < 10 ? "0" : "") + n;
}

function num(v, digits) {
    if (!isNum(v))
        return "--";
    return v.toFixed(digits === undefined ? 0 : digits);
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

var DAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
var MONTH_NAMES = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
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

// ----- what the captions say

// 12400 as "12,400"; small numbers with the digits asked for.
function grouped(v, digits) {
    if (!isNum(v))
        return "--";
    var text = v.toFixed(Math.abs(v) >= 1000 ? 0 : (digits || 0));
    return text.replace(/\B(?=(\d{3})+(?!\d))/g, ",");
}

// A world's name inside a sentence.
function inText(display) {
    return display === "Moon" || display === "Sun" ? "the " + display : display;
}

function isClose(view) {
    return view === "orbit" || view === "pov";
}

function placeTitle(here, body, view) {
    if (here.body && here.feature && isClose(view))
        return (here.feature.inside ? "" : "Near ") + here.feature.name;
    if (here.body === "moon" || here.body === "sun")
        return "The " + here.display;
    if (here.place)
        return here.place;
    if (here.kind !== "sea" && here.near)
        return "Near " + here.near;
    return here.region || (body ? capitalise(body) : "Earth");
}

// "07:24 there, with the Sun 3° up. 76 % cloud, tops at 1.3 km." `still`:
// the sky drawn is not the observed one, so nothing is said about cloud.
function placeSentence(here, still) {
    if (!isNum(here.lat))
        return "";
    var out = [];
    if (here.region && placeTitle(here, "") !== here.region)
        out.push(here.region + ".");
    if (isNum(here.sun_elev)) {
        var h = Math.round(Math.abs(here.sun_elev));
        out.push((here.local_time ? here.local_time + " there, with" : "There") + " the Sun "
            + (h === 0 ? "on the horizon." : h + "° " + (here.sun_elev > 0 ? "up." : "below the horizon.")));
    }
    var cloud = here.cloud || {};
    if (!still && isNum(cloud.cover))
        out.push(cloud.cover < 0.05 ? "Clear sky." : Math.round(cloud.cover * 100) + " % cloud"
            + (isNum(cloud.top_km) ? ", tops at " + num(cloud.top_km, 1) + " km." : "."));
    if (here.under_camera)
        out.push("This is below the camera; the view's middle is sky.");
    return out.join(" ");
}

// Down at a world: what the place is and its light. Seen whole: the world.
function worldSentence(here, view) {
    if (here.shadow_of)
        return "In " + here.shadow_of + "'s shadow: the Sun is hidden for now.";
    if (isClose(view))
        return groundSentence(here);
    if (!isNum(here.sun_au))
        return "";
    var out = capitalise(here.description || "World") + (isNum(here.radius_km) ? ", " + grouped(2 * here.radius_km) + " km across" : "")
        + (here.sun_au > 0.01 ? ", " + num(here.sun_au, here.sun_au < 10 ? 2 : 1) + " AU from the Sun." : ".");
    if (here.body !== "sun" && isNum(here.sunlight) && isNum(here.light_hours)) {
        var share = here.sunlight >= 0.995 ? grouped(here.sunlight, 1) + " times Earth's"
            : (here.sunlight >= 0.1 ? Math.round(here.sunlight * 100) + " % of Earth's" : "1/" + grouped(1 / here.sunlight) + " of Earth's");
        out += " Sunlight there is " + share + " and takes "
            + (here.light_hours >= 1 ? num(here.light_hours, 1) + " hours" : num(here.light_hours * 60, 0) + " minutes") + " to arrive.";
    }
    if (isNum(here.sun_drift_deg_h) && Math.abs(here.sun_drift_deg_h) > 0.01) {
        var hours = 360 / Math.abs(here.sun_drift_deg_h);
        out += " A day lasts " + (hours < 48 ? num(hours, 1) + " hours." : grouped(hours / 24, hours < 240 ? 1 : 0) + " days.");
    }
    return out;
}

// "Crater on the Moon. The Sun is 41° up; it sets in 9 hours."
function groundSentence(here) {
    var out = [];
    var f = here.feature;
    out.push(f && f.inside ? capitalise(f.kind) + " on " + inText(here.display) + "."
        : (f ? grouped(f.away_km) + " km away, on " + inText(here.display) + "." : "On " + inText(here.display) + "."));
    if (isNum(here.sun_elev)) {
        var h = Math.round(Math.abs(here.sun_elev));
        var up = here.sun_elev > 0;
        var left = sunCrossing(here);
        out.push("The Sun is " + (h === 0 ? "on the horizon" : h + "° " + (up ? "up" : "below the horizon"))
            + (left > 0 ? "; it " + (up ? "sets" : "rises") + " in " + span(left) + "." : "."));
    }
    if (here.under_camera)
        out.push("This is below the camera; the view's middle is sky.");
    return out.join(" ");
}

// Seconds until the Sun crosses the horizon of a place on another world, or
// 0 when it does not within the next day of that world.
function sunCrossing(here) {
    if (!isNum(here.sun_drift_deg_h) || Math.abs(here.sun_drift_deg_h) < 0.001)
        return 0;
    var day = 360 / Math.abs(here.sun_drift_deg_h) * 3600;
    for (var i = 1; i <= 180; i++)
        if ((lightHeight(here, i / 180 * day, 0) > 0) !== (here.sun_elev > 0))
            return i / 180 * day;
    return 0;
}

function compass(heading) {
    return ["north", "north-east", "east", "south-east", "south", "south-west", "west", "north-west"][Math.round(heading / 45) % 8];
}

// "From the ISS, 418 km up, looking south-east through a 78° lens."
function cameraSentence(st) {
    var cam = st.camera;
    if (!cam || !isNum(cam.alt_km))
        return "";
    var up = grouped(cam.alt_km) + " km up";
    if (st.moving && st.world && st.moving === st.world.name && cam.alt_km > 100 * (st.here && st.here.radius_km || 6378))
        return "On the way.";
    if (st.view !== "iss" && st.view !== "orbit" && st.view !== "pov")
        return st.view === "artemis" ? "From Orion, " + up + "." : "Seen from " + up + ".";
    var orbit = st.view === "orbit" && st.world ? st.world.orbit : null;
    return (st.view === "iss" ? "From the ISS, " + up : (orbit ? "In low orbit, " + up + " at " + num(orbit.speed_km_s, orbit.speed_km_s < 10 ? 2 : 0)
        + " km/s, once round in " + span(orbit.minutes * 60) : "From " + up))
        + (isNum(cam.heading) ? ", looking " + compass(((cam.heading % 360) + 360) % 360) : "")
        + (isNum(cam.fov) ? " through a " + Math.round(cam.fov) + "° lens." : ".");
}

// Said only when the live clouds are not what they should be.
function feedTrouble(st) {
    var data = st.data || {};
    if (data.cloud_look === "unreal")
        return "";
    if (data.clouds === "static")
        return "No cloud data yet: a still map stands in.";
    if (data.clouds === "typical")
        return "Clouds of a typical day for this date.";
    var hours = (st.unix - data.clouds_unix) / 3600;
    return data.clouds === "live" && hours > 6 ? "The clouds were seen " + Math.round(hours) + " hours ago." : "";
}

// Seconds this desk's clock is ahead of UTC at that moment.
function zoneSeconds(unix) {
    return -new Date(unix * 1000).getTimezoneOffset() * 60;
}

function clockHM(unix) {
    return localHM(unix, zoneSeconds(unix) / 3600);
}

function localDay(unix) {
    var d = new Date(unix * 1000);
    return DAYS[d.getDay()] + " " + d.getDate();
}

function span(seconds) {
    var s = Math.abs(seconds);
    var say = function (n, unit) { return n + " " + unit + (n === 1 ? "" : "s"); };
    if (s < 5400)
        return say(Math.max(1, Math.round(s / 60)), "minute");
    if (s < 129600)
        return say(Math.round(s / 3600), "hour");
    if (s < 63072000)
        return say(Math.round(s / 86400), "day");
    return say(Math.round(s / 31557600), "year");
}

// "Saturday 26 December, live", "Monday 2 August 2027, in 219 days".
function daySentence(unix, now, live, paused) {
    if (!isNum(unix) || unix === 0)
        return "";
    var d = new Date(unix * 1000);
    var day = DAYS[d.getDay()] + " " + d.getDate() + " " + MONTH_NAMES[d.getMonth()];
    if (d.getFullYear() !== new Date(now * 1000).getFullYear())
        day += " " + d.getFullYear();
    if (live)
        return day + ", live";
    var off = unix - now;
    return day + (Math.abs(off) < 30 ? "" : (off > 0 ? ", in " + span(off) : ", " + span(off) + " ago")) + (paused ? ", paused" : "");
}

function nextEvent(st) {
    var e = st.next_event;
    if (!e)
        return "";
    var title = e.title || String(e.kind).replace(/_/g, " ");
    var d = new Date(e.unix * 1000);
    var year = d.getFullYear() !== new Date(st.unix * 1000).getFullYear() ? " " + d.getFullYear() : "";
    return title + " on " + d.getDate() + " " + MONTH_NAMES[d.getMonth()] + year + ", in " + span(e.unix - st.unix);
}

// "Saturday 26, 18:40 (15:40 UTC), the Sun 12° up": the moment under the
// pointer. `now` is the moment `here` was described at.
function momentSentence(unix, here, now) {
    var text = localDay(unix) + ", " + clockHM(unix) + " (" + localHM(unix, 0) + " UTC)";
    if (!here)
        return text;
    var h = Math.round(lightHeight(here, unix, now));
    return text + ", the Sun " + (h === 0 ? "on the horizon" : Math.abs(h) + "° " + (h > 0 ? "up" : "down"));
}

// ----- the Sun over a place

// Its height in degrees (to about 0.02°: the Astronomical Almanac's
// low-precision formula).
function sunHeight(unix, lat, lon) {
    var r = Math.PI / 180;
    var n = unix / 86400 - 10957.5;
    var g = (357.528 + 0.9856003 * n) * r;
    var along = (280.460 + 0.9856474 * n + 1.915 * Math.sin(g) + 0.020 * Math.sin(2 * g)) * r;
    var tilt = 23.439 * r;
    var dec = Math.asin(Math.sin(tilt) * Math.sin(along));
    var ra = Math.atan2(Math.cos(tilt) * Math.sin(along), Math.cos(along));
    var hour = (18.697374558 + 24.06570982441908 * n) * 15 * r + lon * r - ra;
    return Math.asin(Math.sin(lat * r) * Math.sin(dec) + Math.cos(lat * r) * Math.cos(dec) * Math.cos(hour)) / r;
}

// The Sun's height over the place in view, on any world: elsewhere from where
// the Sun stood over that world at `now` and how fast it wanders.
function lightHeight(here, unix, now) {
    if (!here.body)
        return sunHeight(unix, here.lat, here.lon);
    var r = Math.PI / 180;
    var turn = here.lon - here.sun_lon - here.sun_drift_deg_h * (unix - now) / 3600;
    return Math.asin(Math.max(-1, Math.min(1, Math.sin(here.lat * r) * Math.sin(here.sun_lat * r)
        + Math.cos(here.lat * r) * Math.cos(here.sun_lat * r) * Math.cos(turn * r)))) / r;
}

// The colour of the light by the Sun's height: night, the three twilights,
// the gold of a low Sun, day.
var SKY = [[-18, 13, 19, 40], [-12, 27, 38, 78], [-6, 92, 74, 112], [-2.5, 206, 116, 84], [0.5, 226, 152, 88],
    [6, 214, 186, 136], [15, 158, 178, 198], [50, 184, 202, 218]];

function skyColour(height) {
    var k = 1;
    while (k < SKY.length - 1 && height > SKY[k][0])
        k++;
    var a = SKY[k - 1], b = SKY[k];
    var t = Math.max(0, Math.min(1, (height - a[0]) / (b[0] - a[0])));
    var c = function (i) { return Math.round(a[i] + (b[i] - a[i]) * t); };
    return "rgb(" + c(1) + "," + c(2) + "," + c(3) + ")";
}
