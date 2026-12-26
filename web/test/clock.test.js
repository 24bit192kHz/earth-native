// What the clock works out: prayer times, dates, places, and the answers of the weather services.
// node --test web/test/
'use strict';
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { test } = require('node:test');
const assert = require('node:assert/strict');
const vm = require('node:vm');

const page = join(__dirname, '../page');
const code = ['words', 'cities', 'prayer', 'weather'].map(name => readFileSync(join(page, `${name}.js`), 'utf8')).join('\n');
const { Say, WORDS, SKIES, Prayer, PRAYER_METHODS, PRAYER_NAMES, Place, Weather } = vm.runInThisContext(
  `(() => { ${code.replaceAll("'use strict';", '')}; return { Say, WORDS, SKIES, Prayer, PRAYER_METHODS, PRAYER_NAMES, Place, Weather }; })()`);

const day = (...date) => Date.UTC(date[0], date[1] - 1, date[2]) / 86400e3;
const clock = (minutes, east) => new Date((minutes + east * 60) * 60e3).toISOString().slice(11, 16);

test('prayer times of Buraydah are those of the program waqt', () => {
  const times = Prayer.times(day(2026, 12, 26), Place.town('buraydah'), PRAYER_METHODS.ummalqura);
  assert.deepEqual(times.map(time => clock(time, 3)), ['05:25', '06:50', '12:06', '15:00', '17:19', '18:49']);
});

test('the next prayer after Isha is the Fajr of tomorrow', () => {
  const { next } = Prayer.around(Date.UTC(2026, 11, 26, 18, 58), Place.town('buraydah'), 3, { method: 'auto', asr: 'auto', hijriShift: 0, shifts: [0, 0, 0, 0, 0, 0] });
  assert.deepEqual([PRAYER_NAMES[next.which], next.left], ['fajr', 447]);
});

test('a night that never gets dark still has every time', () => {
  const times = Prayer.times(day(2026, 6, 21), { lat: 59.91, lon: 10.75 }, PRAYER_METHODS.mwl);
  assert.ok(times.every(Number.isFinite));
  assert.deepEqual([...times].sort((a, b) => a - b), [...times]);
});

test('Hijri dates are those of Umm al-Qura', () => {
  assert.match(Say.hijri(Prayer.hijri(day(2026, 2, 18)), 'en', true).map(([text]) => text).join(''), /^1 Ramadan 1447/);
  assert.match(Say.hijri(Prayer.hijri(day(2024, 7, 7)), 'en', true).map(([text]) => text).join(''), /^1 Muharram 1446/);
});

test('Arabic counts as Arabic does', () => {
  const said = [1, 2, 3, 11, 60, 125, 447].map(minutes => Say.duration(minutes, 'ar'));
  assert.deepEqual(said, ['دقيقة', 'دقيقتان', '3 دقائق', '11 دقيقة', 'ساعة', 'ساعتان و5 دقائق', '7 ساعات و27 دقيقة']);
  assert.equal(Say.digits('05:25', true), '٠٥:٢٥');
});

test('the directions of the wind in each language', () => {
  assert.equal(Say.compass('E - SE', 'de'), 'O - SO');
  assert.equal(Say.compass('ESE', 'es'), 'ESE');
  assert.equal(Say.compass('SSW', 'tr'), 'GGB');
  assert.equal(Say.compass('SE', 'en'), 'SE');
});

test('every language has every word', () => {
  for (const [language, words] of Object.entries(WORDS)) {
    assert.deepEqual(Object.keys(words).sort(), Object.keys(WORDS.en).sort(), language);
    assert.deepEqual([words.prayers.length, words.compass.length, words.levels.length, words.skies.length], [6, 8, 3, SKIES.length], language);
  }
});

test('places by name, by coordinates and by time zone', () => {
  for (const name of ['Buraydah', ' buraydah', 'بريدة', 'بريده']) assert.equal(Place.named(name)?.slug, 'Buraydah', name);
  assert.ok(!Place.named('Atlantis'));
  assert.deepEqual((({ lat, lon }) => [lat, lon])(Place.coordinates('48.85, 2.35')), [48.85, 2.35]);
  for (const text of ['', '95, 10', 'here', '1']) assert.equal(Place.coordinates(text), null, text);
  assert.equal(Place.zone('Asia/Riyadh').country, 'SA');
  assert.equal(Place.zone('Asia/Calcutta').country, 'IN');
});

const card = `<div id="forecastPopup"><p id="temperature"> <span class="value">16</span></p><p id="weatherDescription">Clouds-Few</p>
  <p id="temperatureMax">22</p><p id="temperatureMin">7</p><p id="humidity">17</p><p id="windSpeed">7</p><p id="windDirection">E - SE</p></div>`;

test("the Center's page of a town", () => {
  const read = Weather.fromPage(card, 'en', 5);
  assert.deepEqual([read.temp, read.high, read.low, read.humidity, read.wind, read.windWords, read.sky], [16, 22, 7, 17, 7, 'E - SE', 'partly']);
  assert.throws(() => Weather.fromPage('<html>moved</html>', 'en', 5));
  assert.throws(() => Weather.fromPage(card.replace('>16<', '>--<'), 'en', 5));
});

test("the Center's report, while its reading is fresh", () => {
  const now = Date.UTC(2026, 11, 26, 17, 30);
  const report = { data: { jsonData: [{ cityEn: 'Buraydah', currentParameters: { cfo_current: true, currentDate: '12/26/2026 8:00:00 PM', currentTemperature: 15.2, currentHumidity: 20,
    windspeed: 9, winddirection_EN: 'ESE', currentWeather_PhenomenonEn: 'Fine' }, parameters: [{ parameter: 't_max_2m_24h:C', dates: [{ date: '2026-12-26T00:00:00Z', value: 21.6 }] }] }] } };
  const read = Weather.fromReport(report, Place.town('buraydah'), 'en', now);
  assert.deepEqual([read.temp, read.high, read.low, read.windWords, read.sky, read.at], [15.2, 21.6, null, 'ESE', 'clear', Date.UTC(2026, 11, 26, 17)]);
  assert.throws(() => Weather.fromReport(report, Place.town('buraydah'), 'en', now + 4 * 3600e3));
  assert.throws(() => Weather.fromReport(report, Place.town('riyadh'), 'en', now));
});

test("the Center's warnings: the gravest first, each once, none that is over or far away", () => {
  const alert = (color, en, governorate, fromDate, toDate) => ({ alert_type: { color }, alert_status: { en, ar: 'أتربة' }, governorates: [governorate], fromDate, toDate });
  const [here, far] = [{ latitude: '26.33', longitude: '43.97' }, { latitude: '21.4', longitude: '39.8' }];
  const now = Date.UTC(2026, 11, 26, 18);
  const answer = { data: [alert('yellow', 'Raised dust', here, '2026-12-27 09:00:00', '2026-12-27 18:00:00'), alert('yellow', 'Raised dust', here, '2026-12-27 09:00:00', '2026-12-27 18:00:00'),
    alert('red', 'Heavy rain', here, '2026-12-26 20:00:00', '2026-12-27 01:00:00'), alert('red', 'Fog', here, '2026-12-26 03:00:00', '2026-12-26 09:00:00'),
    alert('orange', 'Hail', far, '2026-12-26 20:00:00', '2026-12-27 01:00:00')] };
  const found = Weather.warningsAt(answer, Place.town('buraydah'), 'en', now);
  assert.deepEqual(found.map(({ colour, what }) => [colour, what]), [['red', 'Heavy rain'], ['yellow', 'Raised dust']]);
  assert.equal(found[1].from, Date.UTC(2026, 11, 27, 6));
  assert.equal(Weather.warningsAt(answer, Place.town('buraydah'), 'ar', now)[1].what, 'أتربة');
});

test('the answer of Open-Meteo', () => {
  const read = Weather.fromOpenMeteo({ current: { temperature_2m: -3.4, weather_code: 73, relative_humidity_2m: 80, wind_speed_10m: 12, wind_direction_10m: 270 },
    daily: { temperature_2m_max: [1], temperature_2m_min: [-9] } }, 7);
  assert.deepEqual([read.temp, read.sky, read.windFrom, read.high, read.low], [-3.4, 'snow', 270, 1, -9]);
});
