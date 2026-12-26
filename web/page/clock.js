// The clock over the picture: the time, the day, two calendars, the weather
// with its warnings, and the prayer times. Laid out as the program waqt does:
// "full" as its own screen, "compact" as it is on a lock screen. Everything
// about it is a setting; it takes no clicks. It works once a minute (once a
// second when seconds are shown) and not at all while the wallpaper is paused.
'use strict';

/** The time, its colon, the day, dates, everything else, what comes next: the themes of waqt. */
const CLOCK_COLORS = {
  blue: ['#8aa4c8', '#4c5f80', '#9fb2cf', '#b4bccb', '#b4bccb', '#88c0d0'],
  white: ['#f4f1ea', '#a9adb5', '#f4f1ea', '#dcdfe6', '#dcdfe6', '#ffd48a'],
  nord: ['#88c0d0', '#4c566a', '#81a1c1', '#d8dee9', '#e5e9f0', '#a3be8c'],
  tokyonight: ['#7aa2f7', '#565f89', '#bb9af7', '#a9b1d6', '#c0caf5', '#9ece6a'],
  catppuccin: ['#89b4fa', '#6c7086', '#f5c2e7', '#bac2de', '#cdd6f4', '#a6e3a1'],
  dracula: ['#bd93f9', '#6272a4', '#ff79c6', '#f8f8f2', '#f8f8f2', '#50fa7b'],
  gruvbox: ['#fabd2f', '#928374', '#fe8019', '#ebdbb2', '#d5c4a1', '#b8bb26'],
  everforest: ['#a7c080', '#7a8478', '#e69875', '#d3c6aa', '#d3c6aa', '#83c092'],
  rosepine: ['#c4a7e7', '#6e6a86', '#ebbcba', '#e0def4', '#e0def4', '#9ccfd8'],
  kanagawa: ['#7e9cd8', '#727169', '#957fb8', '#dcd7ba', '#dcd7ba', '#98bb6c'],
  onedark: ['#61afef', '#5c6370', '#c678dd', '#abb2bf', '#abb2bf', '#98c379'],
  solarized: ['#268bd2', '#586e75', '#d33682', '#93a1a1', '#93a1a1', '#859900'],
  monokai: ['#66d9ef', '#75715e', '#f92672', '#f8f8f2', '#f8f8f2', '#a6e22e'],
  ayu: ['#ffcc66', '#5c6773', '#d4bfff', '#cccac2', '#cccac2', '#bae67e'],
};
const WARNING_COLORS = { yellow: '#ffd75e', orange: '#ffa04d', red: '#ff7a6b' };
const IMPERIAL = ['US', 'PR', 'GU', 'VI', 'BS', 'BZ', 'KY', 'LR', 'PW', 'FM', 'MH'];
/** Hours of a day that some languages count to twelve. */
const TWELVE = ['en', 'ar'];

const WEATHER_EVERY = 60 * MINUTE;
const MODEL_EVERY = 30 * MINUTE;
const WARNINGS_EVERY = 20 * MINUTE;
const RETRY = 5 * MINUTE;
const WEATHER_LASTS = 180 * MINUTE;

class Clock {
  constructor(settings) {
    this.settings = settings;
    this.root = make('div');
    this.root.id = 'clock';
    this.root.hidden = true;
    document.body.append(this.root);
    this.appLanguage = 'en';
    this.awake = false;
    this.lines = new Map();
    this.bright = 0;
    this.sample = make('canvas');
    [this.sample.width, this.sample.height] = [16, 8];
    this.ink = this.sample.getContext('2d', { alpha: false });
    this.weather = remembered('weather') ?? {};
    this.town = remembered('town') ?? {};
    addEventListener('resize', () => this.draw(true));
    document.fonts.ready.then(() => this.draw(true));
  }

  // ---- what the settings come to

  get language() {
    const asked = this.settings.clocklanguage === 'auto' ? this.appLanguage : this.settings.clocklanguage;
    return WORDS[asked] ? asked : 'en';
  }

  /** The settings that are on by themselves with Arabic. */
  wants(key) {
    return this.settings[key] === 'yes' || (this.settings[key] === 'arabic' && this.language === 'ar');
  }

  get place() {
    const { place, placename, placecoordinates } = this.settings;
    const key = [place, place === 'name' && placename, place === 'coordinates' && placecoordinates].join();
    if (this.placed?.key !== key) this.placed = { key, place: this.findPlace(place, placename, placecoordinates) };
    if (this.placed.place || place !== 'name') return this.placed.place;
    // Looked up, or not yet.
    return this.town.asked === placename ? this.town.found : null;
  }

  findPlace(place, name, coordinates) {
    if (TOWNS[place]) return Place.town(place);
    if (place === 'name') return Place.named(name);
    if (place === 'coordinates') return Place.coordinates(coordinates);
    return Place.zone();
  }

  get units() {
    const { units } = this.settings;
    const country = this.place?.country;
    return units !== 'auto' ? units : IMPERIAL.includes(country) ? 'imperial' : country === 'GB' ? 'british' : 'metric';
  }

  // ---- waking up

  setLanguage(code) {
    this.appLanguage = code.split('-')[0];
    this.changed();
  }

  /** Other settings. */
  changed() {
    if (this.awake) this.draw(true);
  }

  setAwake(awake) {
    this.awake = awake;
    if (awake) this.draw(true);
    else clearTimeout(this.timer);
  }

  draw(whole = false) {
    clearTimeout(this.timer);
    const { settings, root } = this;
    root.hidden = !settings.clock;
    if (!settings.clock || !this.awake) return;
    const now = new Date();
    const minute = Math.floor(now / MINUTE);
    if (whole || minute !== this.minute) {
      this.minute = minute;
      this.dress();
      this.fill(now);
      this.fit();
      this.refresh(now.getTime());
    } else {
      this.time(now);
    }
    const every = (settings.showtime && (settings.showseconds || settings.blinkcolon)) ? 1000 : MINUTE;
    // (A little after the turn: timers may be early.)
    this.timer = setTimeout(() => this.draw(), every - (Date.now() % every) + 8);
  }

  // ---- how it looks

  dress() {
    const { settings, root } = this;
    const [across, up] = { topleft: 'left top', top: 'center top', topright: 'right top', left: 'left middle', center: 'center middle', right: 'right middle',
      bottomleft: 'left bottom', bottom: 'center bottom', bottomright: 'right bottom' }[settings.clockposition].split(' ');
    const align = settings.clockalign === 'edge' ? across : settings.clockalign;
    root.className = [settings.clocklayout, across, up, `to-${align}`, settings.clockshadow ? 'shadowed' : ''].join(' ');
    root.dir = this.language === 'ar' ? 'rtl' : 'ltr';
    root.lang = this.language;
    const own = settings.colors === 'own' && [settings.timecolor, settings.timecolor, settings.daycolor, settings.datecolor, settings.textcolor, settings.nextcolor].map(css);
    const colors = own || CLOCK_COLORS[settings.colors];
    ['time', 'colon', 'day', 'date', 'text', 'next'].forEach((name, i) => root.style.setProperty(`--${name}`, colors[i]));
    root.style.setProperty('--colon-strength', own ? 0.5 : 1);
    root.style.setProperty('--side', `${settings.clockside}vw`);
    root.style.setProperty('--edge', `${settings.clockedge}vh`);
    root.style.setProperty('--strength', settings.clockopacity / 100);
    root.style.setProperty('--behind', settings.clockbackdrop / 100);
  }

  /** Its size: a share of the window's height, less where it would not fit. */
  fit() {
    const { settings, root } = this;
    const whole = Math.min(innerHeight, innerWidth * 0.75) * (settings.clocklayout === 'full' ? 0.6 : 0.25) * (settings.clocksize / 100);
    root.style.setProperty('--p', `${whole}px`);
    const share = Math.min(1, (innerWidth * (1 - (2 * settings.clockside) / 100)) / root.offsetWidth, (innerHeight * 0.94) / root.offsetHeight);
    if (share < 1) root.style.setProperty('--p', `${whole * share}px`);
  }

  /** Looks at the picture behind it, from 0 for the night to 1 for clouds in the sun: its colours get lighter with that, its shadow deeper. To be called in the turn that drew the picture. */
  look(picture) {
    if (this.root.hidden || !this.awake) return;
    let bright = 0;
    if (this.settings.clockadapts) {
      const { left, top, width, height } = this.root.getBoundingClientRect();
      const [x, y] = [picture.width / innerWidth, picture.height / innerHeight];
      this.ink.drawImage(picture, left * x, top * y, width * x, height * y, 0, 0, 16, 8);
      const { data } = this.ink.getImageData(0, 0, 16, 8);
      const lights = Array.from({ length: 128 }, (_, i) => 0.21 * data[4 * i] + 0.72 * data[4 * i + 1] + 0.07 * data[4 * i + 2]).sort((a, b) => a - b);
      bright = Math.min(Math.max((lights[96] / 255 - 0.16) / 0.34, 0), 1);
    }
    if (Math.abs(bright - this.bright) < 0.08 && (bright || !this.bright)) return;
    this.bright = bright;
    this.root.style.setProperty('--bright', bright.toFixed(2));
  }

  // ---- what it says

  say(text) {
    const { digits } = this.settings;
    return Say.digits(text, digits === 'arabic' || (digits === 'auto' && this.language === 'ar'));
  }

  /** The time of a day in a line of text. */
  hour(moment) {
    const when = new Date(moment);
    const { hours, minutes, half } = this.parts(when);
    return `${hours}:${minutes}${half && ` ${half}`}`;
  }

  parts(when) {
    const { hourstyle, twodigithour } = this.settings;
    const twelve = hourstyle === 'auto' ? TWELVE.includes(this.language) : hourstyle !== '24';
    return Say.time(when.getHours(), when.getMinutes(), this.language, { twelve, half: hourstyle !== '12plain', pad: twodigithour });
  }

  /** Puts a line where it belongs, when it is another than before. A line: pieces of [text, name, strength]. */
  line(name, pieces) {
    const key = JSON.stringify(pieces);
    let line = this.lines.get(name);
    if (!line) this.lines.set(name, line = { element: make('p', name), key: '' });
    if (line.key !== key) {
      line.key = key;
      line.element.replaceChildren(...pieces.map(([text, kind = '', strength = 1, color]) => {
        const piece = make('span', kind, this.say(text));
        // (What is said more quietly is said louder over a bright picture.)
        if (strength !== 1) piece.style.opacity = strength && `calc(${strength} + ${0.7 * (1 - strength)} * var(--bright))`;
        if (color) piece.style.color = color;
        return piece;
      }));
    }
    return line.element;
  }

  time(now) {
    if (!this.settings.showtime) return null;
    const { showseconds, blinkcolon } = this.settings;
    const { hours, minutes, half } = this.parts(now);
    const colon = [':', 'colon', blinkcolon && now.getSeconds() % 2 ? 0 : 1];
    const pieces = [[hours], colon, [minutes], ...(showseconds ? [colon, [String(now.getSeconds()).padStart(2, '0'), 'seconds']] : [])];
    const mark = half && [[half, 'half']];
    return this.line('time', this.language === 'ar' ? [...(mark || []), ...pieces] : [...pieces, ...(mark || [])]);
  }

  fill(now) {
    const { settings, language } = this;
    const words = WORDS[language], full = settings.clocklayout === 'full';
    const noon = Date.UTC(now.getFullYear(), now.getMonth(), now.getDate(), 12);
    const day = Math.floor(noon / 86400e3);
    const parts = [
      settings.showday && [[Say.weekday(noon, language), 'day']],
      settings.showdate && Say.date(noon, language, settings.dateformat, full).map(([text, strength]) => [text, 'date', strength]),
      this.wants('showhijri') && Say.hijri(Prayer.hijri(day + settings.hijrishift), language, full).map(([text, strength]) => [text, 'date', strength]),
    ].map(part => part || null);
    const dot = [['  •  ', 'date', 0.5]];
    const joined = (list, between) => list.filter(Boolean).flatMap((part, i) => (i ? [...between, ...part] : part));
    const lines = [this.time(now)];
    const add = (name, pieces) => pieces.length && lines.push(this.line(name, pieces));
    if (full) {
      add('weekday', parts[0] ?? []);
      add('dates', joined(parts.slice(1), dot));
    } else {
      add('days', joined(parts, dot));
    }

    const place = this.place;
    const city = place?.name && (place.name[language] ?? place.name.en);
    const weather = settings.showweather ? this.weatherLines(now.getTime()) : null;
    const missing = settings.place === 'name' && !place && this.town.asked === settings.placename;
    if (weather) {
      if (full) {
        add('weather', joined([[[weather.now, 'day']], weather.extremes && [[weather.extremes, 'date', 0.85]]], dot));
        if (weather.details) add('details', [[weather.details, 'text', 0.75]]);
        weather.warnings.slice(0, 2).forEach(({ text, colour }, i) => add(`warning-${i}`, [[text, 'warning', 1, WARNING_COLORS[colour]]]));
      } else {
        const [first] = weather.warnings;
        const named = settings.showcity && city ? `${city} ` : '';
        add('weather', joined([[[named + weather.now, 'text']], first && [[first.level, 'warning', 1, WARNING_COLORS[first.colour]]]], dot));
      }
    } else if (missing) {
      add('weather', [[words.unknown.replace('{name}', settings.placename), 'text', 0.8]]);
    }

    const prayers = this.wants('showprayers') && place && Prayer.around(now.getTime(), place, -now.getTimezoneOffset() / 60, {
      method: settings.prayermethod, asr: settings.asrmethod, hijriShift: settings.hijrishift,
      shifts: ['fajrshift', '', 'dhuhrshift', 'asrshift', 'maghribshift', 'ishashift'].map(key => settings[key] ?? 0),
    });
    const next = prayers?.next && words.left.replace('{prayer}', words.prayers[prayers.next.which]).replace('{time}', Say.duration(prayers.next.left, language));
    if (prayers && full) lines.push(this.prayers(prayers));
    if (full) {
      const last = [settings.showcity && city, next].filter(Boolean).join(' · ');
      if (last) add('foot', [[last, 'text', 0.8]]);
    } else if (next) {
      add('foot', [[`${next} (${this.hour(prayers.next.at * MINUTE)})`, 'next']]);
    }
    const shown = lines.filter(Boolean);
    if (shown.length !== this.root.children.length || shown.some((line, i) => line !== this.root.children[i])) this.root.replaceChildren(...shown);
  }

  prayers({ list, next }) {
    const names = WORDS[this.language].prayers;
    const cells = list.map((at, i) => [names[i], at === null ? '--:--' : this.hour(at * MINUTE), i]).filter(([, , i]) => i !== 1 || this.settings.showsunrise);
    const key = JSON.stringify([cells, next?.which, this.settings.digits]);
    let line = this.lines.get('prayers');
    if (!line) this.lines.set('prayers', line = { element: make('div', 'prayers'), key: '' });
    if (line.key !== key) {
      line.key = key;
      line.element.replaceChildren(...cells.map(([name, time, i]) => make('p', i === next?.which ? 'next' : i === 1 ? 'text quiet' : 'text', make('span', '', name), make('span', '', this.say(time)))));
    }
    return line.element;
  }

  weatherLines(now) {
    const { read, warnings = [] } = this.weather;
    if (this.weather.key !== this.weatherKey() || !read || now - read.at > WEATHER_LASTS) return null;
    const { settings, language, units } = this;
    const words = WORDS[language];
    const scale = units === 'imperial' ? ['F', 'ف'] : ['C', 'م'];
    const degrees = (celsius, named = language === 'ar') => {
      const shown = Math.round(units === 'imperial' ? celsius * 1.8 + 32 : celsius);
      return `${shown}°${named ? scale[language === 'ar' ? 1 : 0] : ''}`.replace('-', '−');
    };
    const sky = words.skies[SKIES.indexOf(read.sky)] || read.words || '';
    const [share, unit] = { imperial: [0.6214, ['mph', 'ميل/س']], british: [0.6214, ['mph', 'ميل/س']], seconds: [1 / 3.6, ['m/s', 'م/ث']], metric: [1, ['km/h', 'كم/س']] }[units];
    const from = read.windWords ? Say.compass(read.windWords, language) : read.windFrom == null ? '' : words.compass[Math.round(read.windFrom / 45) % 8];
    const details = settings.showdetails && [
      read.humidity !== null && `${words.humidity} ${Math.round(read.humidity)}${language === 'ar' ? '٪' : '%'}`,
      read.wind !== null && [words.wind, from, Math.round(read.wind * share), unit[language === 'ar' ? 1 : 0]].filter(part => part !== '').join(' '),
    ].filter(Boolean).join('  ·  ');
    const extremes = settings.showdetails && [read.high !== null && `${words.high} ${degrees(read.high)}`, read.low !== null && `${words.low} ${degrees(read.low)}`].filter(Boolean).join('  ');
    const today = new Date(now).toDateString();
    const when = moment => {
      const day = new Date(moment);
      const named = day.toDateString() === today ? '' : `${Say.weekday(Date.UTC(day.getFullYear(), day.getMonth(), day.getDate(), 12), language)} `;
      return named + this.hour(moment);
    };
    return {
      now: `${degrees(read.temp, true)}  ${sky}`.trim(), extremes, details,
      warnings: settings.showwarnings ? warnings.filter(({ to }) => to > now).map(({ colour, what, from: start, to }) => {
        const level = words.levels[WARNING_LEVELS.indexOf(colour)];
        return { colour, level, text: [what ? `${level}: ${what}` : level, start > now && `${words.from} ${when(start)}`, `${words.until} ${when(to)}`].filter(Boolean).join(' ') };
      }) : [],
    };
  }

  // ---- the weather, now and then

  /** What the weather kept is of: the place, who says it, and in which language they do. */
  weatherKey() {
    const { place } = this;
    return place && [place.lat, place.lon, this.settings.weathersource, place.slug && this.language === 'ar' ? 'ar' : 'en'].join();
  }

  async refresh(now) {
    const { settings } = this;
    if (this.asking || !settings.clock) return;
    this.asking = true;
    try {
      await this.lookUp(now);
      const { place, language } = this;
      const key = this.weatherKey();
      if (!settings.showweather || !place) return;
      if (this.weather.key !== key) this.weather = { key };
      const kept = this.weather;
      const old = (at, every) => now - (at ?? 0) >= every || now < at;
      if (old(kept.readAt, kept.read?.from === 'ncm' ? WEATHER_EVERY : MODEL_EVERY) && old(kept.triedAt, RETRY)) {
        kept.triedAt = now;
        try {
          kept.read = await Weather.read(place, language, settings.weathersource, now);
          kept.readAt = now;
        } catch { /* Again in a while. */ }
      }
      if (place.slug && settings.showwarnings && old(kept.warnedAt, WARNINGS_EVERY)) {
        kept.warnedAt = now;
        try {
          kept.warnings = await Weather.warnings(place, language, now);
        } catch { /* The ones before still hold until they end. */ }
      }
      remember('weather', kept);
    } finally {
      this.asking = false;
      const said = JSON.stringify([this.weather, this.town]);
      if (said !== this.said) {
        this.said = said;
        this.changed();
      }
    }
  }

  /** The town of that name, asked for once. */
  async lookUp(now) {
    const { place, placename } = this.settings;
    const name = placename.trim();
    if (place !== 'name' || !name || Place.named(name) || this.town.asked === placename || now - (this.lookedAt ?? 0) < 3000) return;
    this.lookedAt = now;
    try {
      const found = await Weather.find(name, this.language);
      this.town = { asked: placename, found };
      remember('town', this.town);
    } catch { /* No network: again in a minute. */ }
  }
}

/** Wallpaper Engine's colours, "1 0.5 0". */
function css(color) {
  return `rgb(${color.split(' ').map(part => Math.round(part * 255)).join(' ')})`;
}
