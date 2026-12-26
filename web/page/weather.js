// The weather where the clock is: in Saudi Arabia from its National Center for
// Meteorology (ncm.gov.sa), with its early warnings; elsewhere, or when that
// does not answer, from Open-Meteo. Where that is: a town chosen in the
// settings, a name looked up, or the town of the computer's time zone.
'use strict';

const NCM = 'https://www.ncm.gov.sa';
const SAUDI_TIME = 3;
const MINUTE = 60e3;

/** The names the settings have for towns that go by another one in English than the Center's. */
const TOWNS = {
  riyadh: ['Riyadh', 'Ar Riyadh'], jeddah: ['Jeddah', 'Jeddah'], makkah: ['Makkah', 'Makkah Al Mukarramah'], madinah: ['Madinah', 'Al Madinah Al Munawwarah'],
  dammam: ['Dammam', 'Ad Dammam'], khobar: ['Khobar', 'Al Khubar'], dhahran: ['Dhahran', 'Ad Dhahran'], ahsa: ['Al Ahsa', 'Al Ahsa'], jubail: ['Jubail', 'Al Jubayl'],
  qatif: ['Qatif', 'Al Qatif'], taif: ['Taif', 'Al Taif'], buraydah: ['Buraydah', 'Buraydah'], unaizah: ['Unaizah', 'Unayzah'], tabuk: ['Tabuk', 'Tabuk'],
  hail: ['Hail', 'Hail'], abha: ['Abha', 'Abha'], khamis: ['Khamis Mushait', 'Khamis Mushayt'], jazan: ['Jazan', 'Jazan'], najran: ['Najran', 'Najran'],
  bahah: ['Al Bahah', 'Al Bahah'], arar: ['Arar', 'Arar'], sakaka: ['Sakaka', 'Sakaka'], yanbu: ['Yanbu', 'Yanbu'], kharj: ['Al Kharj', 'Al Kharj'],
  hafar: ['Hafar Al-Batin', 'Hafar Al Batin'],
};

const Place = (() => {
  const turn = Math.PI / 180;

  function km(a, b) {
    const half = x => Math.sin(((x * turn) / 2)) ** 2;
    return 12742 * Math.asin(Math.sqrt(half(b.lat - a.lat) + Math.cos(a.lat * turn) * Math.cos(b.lat * turn) * half(b.lon - a.lon)));
  }

  /** A name as people may type it: without the article, accents and the letters written in several ways. */
  function plain(name) {
    return name.normalize('NFKD').toLowerCase().replace(/[\u0300-\u036f\u064b-\u0655\u0640]/g, '').replace(/[أإآٱ]/g, 'ا').replace(/ة/g, 'ه').replace(/ى/g, 'ي')
      .replace(/^(al|ar|as|ash|ad|adh|at|ath|az|an)[ -](?=.{3})/, '').replace(/(^| )ال(?=..)/g, '$1').replace(/[^\p{L}\p{N}]/gu, '');
  }

  const saudi = (town, name) => ({ ...town, name: { en: name ?? town.en, ar: town.ar }, slug: town.en.replace(/ /g, '-'), country: 'SA' });

  function town(key) {
    const [name, theirs] = TOWNS[key];
    return saudi(SAUDI_TOWNS.find(({ en }) => en === theirs), name);
  }

  /** A Saudi town of that name, in English or Arabic. */
  function named(text) {
    const asked = plain(text);
    if (!asked) return null;
    const key = Object.keys(TOWNS).find(one => plain(TOWNS[one][0]) === asked);
    if (key) return town(key);
    const found = SAUDI_TOWNS.find(({ en, ar }) => plain(en) === asked || plain(ar) === asked);
    return found ? saudi(found) : null;
  }

  /** The place for coordinates: the nearest Saudi town lends its name and its reports. */
  function at(lat, lon) {
    const near = SAUDI_TOWNS.map(one => ({ one, far: km({ lat, lon }, one) })).sort((a, b) => a.far - b.far)[0];
    return near.far < 25 ? { ...saudi(near.one), lat, lon } : { lat, lon, name: null };
  }

  /** The town of the computer's time zone. */
  function zone(name = Intl.DateTimeFormat().resolvedOptions().timeZone) {
    if (name === 'Asia/Riyadh') return town('riyadh');
    const found = ZONES.find(([one]) => one === name);
    if (!found) return null;
    const own = found[0].split('/').pop().replace(/_/g, ' ');
    return { lat: +found[2], lon: +found[3], country: found[1], name: { en: own } };
  }

  /** "24.7, 46.7" */
  function coordinates(text) {
    const found = text.trim().match(/^(-?\d+(?:\.\d+)?)\s*[,;\s]\s*(-?\d+(?:\.\d+)?)$/);
    return found && Math.abs(found[1]) <= 90 && Math.abs(found[2]) <= 180 ? at(+found[1], +found[2]) : null;
  }

  return { km, plain, town, named, at, zone, coordinates };
})();

const Weather = (() => {
  const number = value => {
    const found = parseFloat(String(value ?? '').replace('−', '-'));
    return Number.isFinite(found) ? found : null;
  };
  /** Text from outside, made safe to show: one line, without controls, not long. */
  const clean = text => String(text ?? '').replace(/[\p{Cc}\u202a-\u202e\u2066-\u2069]/gu, ' ').replace(/\s+/g, ' ').trim().slice(0, 120);

  /** Open-Meteo's codes (WMO 4677). */
  function skyOfCode(code) {
    const found = [[0, 'clear'], [1, 'fair'], [2, 'partly'], [3, 'cloudy'], [48, 'fog'], [55, 'drizzle'], [57, 'freezing'], [61, 'lightrain'], [63, 'rain'], [65, 'heavyrain'],
      [67, 'freezing'], [77, 'snow'], [82, 'showers'], [86, 'snowshowers'], [95, 'thunder'], [99, 'hail']].find(([last]) => code <= last);
    return found?.[1] ?? null;
  }

  /** The Center's English words, for the languages it does not speak. */
  function skyOfWords(words) {
    return [[/thunder/i, 'thunder'], [/hail/i, 'hail'], [/dust|sand|haze|smoke/i, 'dust'], [/fog|mist/i, 'fog'], [/drizzle/i, 'drizzle'], [/snow/i, 'snow'],
      [/shower/i, 'showers'], [/heavy.*rain/i, 'heavyrain'], [/light.*rain/i, 'lightrain'], [/rain/i, 'rain'], [/few|part/i, 'partly'],
      [/cloud|overcast/i, 'cloudy'], [/fine|clear|sun/i, 'clear']].find(([like]) => like.test(words))?.[1] ?? null;
  }

  async function ask(url, kind) {
    const answer = await fetch(url, { signal: AbortSignal.timeout(20000), credentials: 'omit', referrerPolicy: 'no-referrer' });
    if (!answer.ok) throw new Error(`${answer.status} from ${new URL(url).host}`);
    return answer[kind]();
  }

  /** The value that the town's page shows under this id. */
  function shown(card, id) {
    const at = card.indexOf(`id="${id}"`);
    if (at < 0) return null;
    const found = card.slice(at, at + 400).match(/^[^>]*>\s*(?:<span[^>]*class="value"[^>]*>)?([^<]*)/);
    const text = clean(found?.[1].replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>'));
    return text && text !== '--' ? text : null;
  }

  /** The card with the weather now on a town's page at the Center. */
  function fromPage(page, language, now) {
    const at = page.indexOf('id="forecastPopup"');
    const card = at < 0 ? '' : page.slice(at, at + 40000);
    const temp = number(shown(card, 'temperature'));
    if (temp === null) throw new Error('no weather on the page');
    const words = shown(card, 'weatherDescription'), wind = shown(card, 'windDirection');
    return {
      temp, sky: language === 'ar' ? null : skyOfWords(words ?? ''), words, high: number(shown(card, 'temperatureMax')), low: number(shown(card, 'temperatureMin')),
      humidity: number(shown(card, 'humidity')), wind: number(shown(card, 'windSpeed')), windWords: wind, at: now, from: 'ncm',
    };
  }

  /** "12/26/2026 8:00:00 PM", Saudi time. */
  function saudiMoment(text) {
    const found = String(text ?? '').match(/^(\d+)\/(\d+)\/(\d{4}) (\d+):(\d+)(?::\d+)? ?([AP]M)$/i);
    if (!found) return null;
    const [, month, day, year, hour, minute, half] = found;
    return Date.UTC(year, month - 1, day, (hour % 12) + (/p/i.test(half) ? 12 : 0) - SAUDI_TIME, minute);
  }

  /** The Center's report on every town: stations' hourly readings, and the day's extremes. */
  function fromReport(report, place, language, now) {
    const town = report.data.jsonData.find(({ cityEn }) => cityEn?.trim().replace(/ /g, '-') === place.slug);
    const read = town?.currentParameters;
    const at = saudiMoment(read?.currentDate);
    if (!read?.cfo_current || read.cfo_data_empty || at === null || now - at > 180 * MINUTE || number(read.currentTemperature) === null) throw new Error('no fresh reading');
    const today = new Date(now + SAUDI_TIME * 60 * MINUTE).toISOString().slice(0, 10);
    const extreme = name => number(town.parameters?.find(({ parameter }) => parameter === name)?.dates?.find(({ date }) => date?.startsWith(today))?.value);
    const arabic = language === 'ar';
    return {
      temp: number(read.currentTemperature), sky: arabic ? null : skyOfWords(read.currentWeather_PhenomenonEn ?? ''), words: clean(arabic ? read.currentWeather_PhenomenonAr : read.currentWeather_PhenomenonEn),
      high: extreme('t_max_2m_24h:C'), low: extreme('t_min_2m_24h:C'), humidity: number(read.currentHumidity), wind: number(read.windspeed),
      windWords: clean(arabic ? read.winddirection_Ar : read.winddirection_EN) || null, at, from: 'ncm',
    };
  }

  function fromOpenMeteo(answer, now) {
    const { current, daily } = answer;
    if (number(current?.temperature_2m) === null) throw new Error('no temperature');
    return {
      temp: current.temperature_2m, sky: skyOfCode(current.weather_code), words: null, high: number(daily?.temperature_2m_max?.[0]), low: number(daily?.temperature_2m_min?.[0]),
      humidity: number(current.relative_humidity_2m), wind: number(current.wind_speed_10m), windFrom: number(current.wind_direction_10m), at: now, from: 'open-meteo',
    };
  }

  /** The Center's warnings for a place, the gravest first. */
  function warningsAt(answer, place, language, now) {
    const moment = text => {
      const found = Date.parse(`${String(text ?? '').trim().replace(' ', 'T').replace(/Z$/, '')}Z`);
      return Number.isFinite(found) ? found - SAUDI_TIME * 60 * MINUTE : null;
    };
    const tongue = language === 'ar' ? 'ar' : 'en';
    const grave = ({ colour }) => -WARNING_LEVELS.indexOf(colour);
    const seen = new Set();
    return answer.data
      .filter(({ governorates }) => governorates?.some(({ latitude, longitude }) => Place.km(place, { lat: number(latitude) ?? 99, lon: number(longitude) ?? 0 }) < 30))
      .map(({ alert_type: type, alert_status: about, fromDate, toDate }) => ({
        colour: WARNING_LEVELS.includes(type?.color) ? type.color : 'yellow',
        what: clean(about?.[tongue]), from: moment(fromDate), to: moment(toDate),
      }))
      .filter(({ to }) => to !== null && to > now)
      .sort((a, b) => grave(a) - grave(b) || a.from - b.from)
      .filter(({ colour, what }) => !seen.has(colour + what) && seen.add(colour + what));
  }

  async function read(place, language, source, now) {
    if (place.slug && source !== 'openmeteo') {
      try {
        return fromPage(await ask(`${NCM}/${language === 'ar' ? 'ar' : 'en'}/region/qassim/governorates/${place.slug}`, 'text'), language, now);
      } catch { /* Its report, then. */ }
      try {
        return fromReport(await ask(`${NCM}/api/meteo/cfo-report`, 'json'), place, language, now);
      } catch { /* Somebody else, then. */ }
    }
    return fromOpenMeteo(await ask(`https://api.open-meteo.com/v1/forecast?latitude=${place.lat.toFixed(2)}&longitude=${place.lon.toFixed(2)}`
      + '&current=temperature_2m,relative_humidity_2m,weather_code,wind_speed_10m,wind_direction_10m&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1', 'json'), now);
  }

  async function warnings(place, language, now) {
    const day = by => new Date(now + SAUDI_TIME * 60 * MINUTE + by * 1440 * MINUTE).toISOString().slice(0, 10);
    return warningsAt(await ask(`${NCM}/manned-alerts?from_date=${day(-1)}&to_date=${day(3)}&lang=ar`, 'json'), place, language, now);
  }

  /** A town by its name, anywhere (Open-Meteo's search, on GeoNames). Null: there is none. */
  async function find(name, language) {
    const { results } = await ask(`https://geocoding-api.open-meteo.com/v1/search?name=${encodeURIComponent(name)}&count=1&language=${language}`, 'json');
    const [town] = results ?? [];
    return town ? { lat: town.latitude, lon: town.longitude, country: town.country_code, name: { en: clean(town.name), [language]: clean(town.name) } } : null;
  }

  return { read, warnings, find, fromPage, fromReport, fromOpenMeteo, warningsAt, skyOfCode, skyOfWords };
})();
