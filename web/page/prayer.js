// Prayer times from the Sun's place, and the Hijri date. As the program waqt
// works them out: the Sun is looked up again at each prayer's own time.
'use strict';

const PRAYER_NAMES = ['fajr', 'sunrise', 'dhuhr', 'asr', 'maghrib', 'isha'];

/** Degrees below the horizon for Fajr and Isha, or the minutes Isha comes after Maghrib, and minutes added at noon. */
const PRAYER_METHODS = {
  ummalqura: { fajr: 18.5, after: 90, ramadan: 120, noon: 1 },
  mwl: { fajr: 18, isha: 17 },
  egypt: { fajr: 19.5, isha: 17.5 },
  karachi: { fajr: 18, isha: 18 },
  isna: { fajr: 15, isha: 15 },
  diyanet: { fajr: 18, isha: 17 },
  kemenag: { fajr: 20, isha: 18 },
  kuwait: { fajr: 18, isha: 17.5 },
  qatar: { fajr: 18, after: 90 },
  gulf: { fajr: 18.2, isha: 18.2 },
  tehran: { fajr: 17.7, isha: 14 },
  france: { fajr: 12, isha: 12 },
};
const METHOD_OF_COUNTRY = {
  SA: 'ummalqura', EG: 'egypt', SY: 'egypt', LB: 'egypt', IQ: 'egypt', SD: 'egypt', LY: 'egypt', PK: 'karachi', IN: 'karachi', BD: 'karachi', AF: 'karachi',
  US: 'isna', CA: 'isna', TR: 'diyanet', ID: 'kemenag', MY: 'kemenag', SG: 'kemenag', BN: 'kemenag', KW: 'kuwait', QA: 'qatar', AE: 'gulf', OM: 'gulf',
  IR: 'tehran', FR: 'france',
};
const HANAFI_COUNTRIES = ['PK', 'IN', 'BD', 'AF'];

const Prayer = (() => {
  const turn = Math.PI / 180;
  const wrap = (x, m) => ((x % m) + m) % m;

  /** The Sun on a Julian day: its declination (radians) and the equation of time (hours). */
  function sun(day) {
    const d = day - 2451545;
    const g = wrap(357.529 + 0.98560028 * d, 360) * turn;
    const q = wrap(280.459 + 0.98564736 * d, 360);
    const l = wrap(q + 1.915 * Math.sin(g) + 0.02 * Math.sin(2 * g), 360) * turn;
    const e = (23.439 - 0.00000036 * d) * turn;
    const rise = Math.atan2(Math.cos(e) * Math.sin(l), Math.cos(l)) / turn / 15;
    return { height: Math.asin(Math.sin(e) * Math.sin(l)), equation: q / 15 - wrap(rise, 24) };
  }

  /** The six times of a day as minutes since 1970, UTC (null where the Sun never gets there). `day`: days since 1970. */
  function times(day, { lat, lon }, method, { hanafi = false, ramadan = false, shifts = [] } = {}) {
    const start = day + 2440587.5 - lon / 360;
    const noon = t => wrap(12 - sun(start + t / 24).equation, 24);
    const reach = (below, t, side) => {
      const { height } = sun(start + t / 24);
      const x = (-Math.sin(below * turn) - Math.sin(height) * Math.sin(lat * turn)) / (Math.cos(height) * Math.cos(lat * turn));
      return Math.abs(x) <= 1 ? noon(t) + (side * Math.acos(x)) / turn / 15 : null;
    };
    const asr = t => {
      const { height } = sun(start + t / 24);
      return reach(-Math.atan(1 / ((hanafi ? 2 : 1) + Math.tan(Math.abs(lat * turn - height)))) / turn, t, 1);
    };
    const at = [5, 6, 12, 13, 18, 19];
    let found;
    for (let pass = 0; pass < 2; pass++) {
      found = [reach(method.fajr, at[0], -1), reach(0.833, at[1], -1), noon(at[2]), asr(at[3]), reach(0.833, at[4], 1), method.isha ? reach(method.isha, at[5], 1) : null];
      found.forEach((time, i) => { at[i] = time ?? at[i]; });
    }
    const [, sunrise, , , maghrib] = found;
    if (sunrise !== null && maghrib !== null) {
      // Where it does not get dark enough, a share of the night.
      const night = 24 - maghrib + sunrise;
      found[0] ??= sunrise - (night * method.fajr) / 60;
      found[5] = method.after ? maghrib + ((ramadan && method.ramadan) || method.after) / 60 : found[5] ?? maghrib + (night * method.isha) / 60;
    }
    return found.map((time, i) => (time === null ? null
      : Math.round(day * 1440 + (time - lon / 15) * 60 + (shifts[i] ?? 0) + (i === 2 ? method.noon ?? 0 : 0))));
  }

  const umalqura = new Intl.DateTimeFormat('en-u-ca-islamic-umalqura-nu-latn', { day: 'numeric', month: 'numeric', year: 'numeric', timeZone: 'UTC' });

  /** The Umm al-Qura date of a day (days since 1970). */
  function hijri(day) {
    const parts = Object.fromEntries(umalqura.formatToParts(day * 86400e3).map(({ type, value }) => [type, parseInt(value, 10)]));
    return { day: parts.day, month: parts.month, year: parts.year };
  }

  /** What to show at `now` (ms): the times of the day at the place, and which comes next. `east`: the clock's hours ahead of UTC. */
  function around(now, place, east, options) {
    // The place's own day: by the clock here, or by the Sun when the place is far from here.
    const hours = Math.abs(east - place.lon / 15) <= 4 ? east : Math.round(place.lon / 15);
    const today = Math.floor(now / 86400e3 + hours / 24);
    const country = place.country ?? '';
    const method = PRAYER_METHODS[options.method] ?? PRAYER_METHODS[METHOD_OF_COUNTRY[country] ?? 'mwl'];
    const hanafi = options.asr === 'hanafi' || (options.asr !== 'standard' && HANAFI_COUNTRIES.includes(country));
    const of = day => times(day, place, method, { hanafi, shifts: options.shifts, ramadan: hijri(day + (options.hijriShift ?? 0)).month === 9 });
    const list = of(today);
    const minutes = now / 60000;
    let next = [0, 2, 3, 4, 5].find(i => list[i] !== null && list[i] > minutes);
    let at = list[next];
    if (next === undefined) [next, at] = [0, of(today + 1)[0]];
    return { list, next: at === null ? null : { which: next, at, left: Math.ceil(at - minutes) } };
  }

  return { times, hijri, around };
})();
