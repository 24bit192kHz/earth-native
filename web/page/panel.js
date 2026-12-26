// The controls on the picture, as the desktop program's panel has them
// (tools/earth-control): where, when, where else, and two days of light at
// the place in view. A click on the picture opens and closes them. What they
// say comes from the same fmt.js.
'use strict';

const WORLDS = [
  ['sun', 'The Sun', 17, '#ffffff'], ['mercury', 'Mercury', 6, '#a09684'], ['venus', 'Venus', 9, '#f3eee2'], ['earth', 'Earth', 9, '#8fa9d6'],
  ['moon', 'The Moon', 5, '#a0988d'], ['mars', 'Mars', 7, '#c08a5e'], ['jupiter', 'Jupiter', 15, '#e1decc'], ['saturn', 'Saturn', 13, '#e1d1b1'],
  ['uranus', 'Uranus', 11, '#b7dee1'], ['neptune', 'Neptune', 11, '#9ac1da'], ['pluto', 'Pluto', 5, '#daceb8'],
];
/** To fly to on the Earth, where nobody can type a name: latitude, longitude, height (km), degrees down, compass heading. */
const EARTH_PLACES = [
  ['The Alps', 46.2, 9.5, 420, 40, 0], ['The Bahamas', 24.2, -76.5, 420, 60, 0], ['Baikal', 53.5, 108, 420, 50, 20], ['Cairo and the Nile', 28.5, 31.5, 420, 35, 0],
  ['Cape Town', -33.5, 19, 420, 45, 0], ['Dubai', 25.2, 55.3, 420, 45, 0], ['Florida', 27.5, -81.5, 420, 45, 0], ['Gibraltar', 36, -5.4, 420, 40, 60],
  ['Grand Canyon', 36.1, -112.1, 420, 55, 0], ['Himalaya', 28.5, 85.5, 420, 38, 0], ['Iceland', 64.8, -18.5, 420, 50, 0], ['Istanbul', 41, 29, 420, 45, 0],
  ['Italy', 41.8, 13.5, 600, 45, 320], ['Japan', 36, 138.5, 500, 45, 20], ['Mecca', 21.4, 39.8, 420, 50, 0], ['New York', 40.7, -74, 420, 45, 20],
  ['New Zealand', -42, 172.5, 600, 45, 30], ['Patagonia', -49.5, -73, 420, 45, 0], ['Rio de Janeiro', -22.9, -43.2, 420, 45, 300], ['The Sahara', 23, 10, 420, 50, 0],
];
const DAY_SECONDS = 86400;
const HIDE_AFTER = 25000;

/** Makes an element: its class, its text or children. */
function make(kind, name = '', ...inside) {
  const element = document.createElement(kind);
  if (name) element.className = name;
  element.append(...inside);
  return element;
}

/** A button that is a word on the picture. */
function word(label, press, quiet = false) {
  const button = make('button', quiet ? 'word quiet' : 'word', label);
  button.addEventListener('click', press);
  return button;
}

/** Changes what is there only when it would be another. */
function say(element, words) {
  if (element.textContent !== words) element.textContent = words;
  element.hidden = !words;
}

class Panel {
  constructor(wallpaper) {
    this.wallpaper = wallpaper;
    this.mode = 'click';
    this.open = false;
    this.state = null;
    this.events = { at: 0, asked: 0, list: [] };
    this.dragged = null;
    this.touched = 0;
    this.build();
    this.size();
    addEventListener('resize', () => this.size());
    addEventListener('mousemove', event => {
      if (this.open && this.root.contains(event.target)) this.touched = performance.now();
    });
  }

  ask(request) {
    this.touched = performance.now();
    const answer = this.wallpaper.ask(request);
    this.refresh();
    return answer;
  }

  go(line) {
    this.places.hidden = true;
    this.ask({ cmd: 'text', line });
  }

  build() {
    this.title = make('h1');
    this.about = make('p');
    this.camera = make('p', 'dim');
    const where = make('section', 'where', this.title, this.about, this.camera);

    this.clock = make('time');
    this.pause = word('Pause', () => this.ask({ cmd: 'time', mode: this.state?.time.mode === 'paused' ? 'play' : 'pause' }), true);
    this.rates = [60, 600, 3600].map(rate => [rate, word(`${rate}×`, () => this.ask({ cmd: 'time', rate: this.runs(rate) ? 1 : rate }), true)]);
    this.day = make('span', 'dim');
    this.now = word('Back to now', () => this.ask({ cmd: 'time', mode: 'live' }));
    const when = make('section', 'when',
      make('div', 'row', make('div', 'back', word('1 day back', () => this.ask({ cmd: 'time', step: -DAY_SECONDS }), true),
        word('1 h back', () => this.ask({ cmd: 'time', step: -3600 }), true)), this.clock,
      make('div', 'ahead', word('1 h ahead', () => this.ask({ cmd: 'time', step: 3600 }), true), this.pause, ...this.rates.map(([, button]) => button))),
      make('div', 'row', this.day, this.now));

    this.pointed = make('span', 'pointed');
    this.dots = WORLDS.map(([name, label, size, tone]) => {
      const dot = make('button', `world ${name}`, make('i'));
      dot.style.setProperty('--size', size);
      dot.style.setProperty('--tone', tone);
      dot.addEventListener('mouseenter', () => { this.pointed.textContent = `Fly to ${label.replace('The ', 'the ')}`; });
      dot.addEventListener('mouseleave', () => { this.pointed.textContent = ''; });
      dot.addEventListener('click', () => this.go(`body ${name}`));
      return [name, dot];
    });
    this.moons = make('div', 'row moons');
    this.low = word('From the ISS', () => this.go('camera orbit'));
    this.whole = word('Whole Earth', () => this.go('camera globe'));
    this.places = make('div', 'places');
    this.places.hidden = true;
    this.event = make('span', 'dim');
    this.watch = word('Watch', () => this.ask({ cmd: 'watch', event: this.state.next_event }));
    const elsewhere = make('section', 'elsewhere', this.places,
      make('div', 'row', this.pointed, ...this.dots.map(([, dot]) => dot)), this.moons,
      make('div', 'row', this.low, this.whole, make('span', 'gap'), this.zoomer('Closer', 1), this.zoomer('Farther', -1), make('span', 'gap'),
        word('Places', () => this.togglePlaces())),
      make('div', 'row', this.event, this.watch));

    this.band = make('canvas', 'band');
    this.ticks = make('div', 'ticks');
    this.moment = make('span', 'moment');
    const ribbon = make('div', 'ribbon', this.band, this.ticks, make('b'), this.moment);
    this.ribbonDrag(ribbon);

    this.root = make('div', '', where, when, elsewhere, ribbon);
    this.root.id = 'panel';
    this.hint = make('div', '', 'Click the picture for the controls. Drag it to look around.');
    this.hint.id = 'hint';
    document.body.append(this.root, this.hint);
  }

  /** Goes on for as long as it is held down. */
  zoomer(label, sign) {
    const button = word(label, () => {});
    let held = false;
    const go = () => {
      if (!held) return;
      this.touched = performance.now();
      this.wallpaper.app?.zoom(sign * 0.12);
      requestAnimationFrame(go);
    };
    button.addEventListener('mousedown', () => {
      held = true;
      this.wallpaper.app?.zoom(sign * 0.6);
      go();
    });
    const stop = () => { held = false; };
    addEventListener('mouseup', stop);
    button.addEventListener('mouseleave', stop);
    return button;
  }

  ribbonDrag(ribbon) {
    let from = null;
    const at = x => this.shown() + (x / ribbon.clientWidth) * 2 * DAY_SECONDS;
    ribbon.addEventListener('mousedown', event => {
      from = { x: event.clientX, unix: this.shown(), moved: false };
    });
    addEventListener('mousemove', event => {
      if (from) {
        const by = event.clientX - from.x;
        from.moved ||= Math.abs(by) > 3;
        if (from.moved) this.dragged = from.unix - (by / ribbon.clientWidth) * 2 * DAY_SECONDS;
      } else if (this.open) {
        const box = ribbon.getBoundingClientRect();
        const over = event.clientY >= box.top - 6 && event.clientY <= box.bottom && event.clientX >= box.left && event.clientX <= box.right;
        const near = over && this.state ? Fmt.momentSentence(at(event.clientX - box.left - box.width / 2), this.placed() ? this.state.here : null, this.state.unix) : '';
        if (this.moment.textContent !== near) this.moment.textContent = near;
        if (over) this.moment.style.left = `${Math.min(Math.max(event.clientX - box.left, 150), box.width - 150)}px`;
      }
    });
    addEventListener('mouseup', event => {
      if (!from) return;
      const box = ribbon.getBoundingClientRect();
      const to = from.moved ? this.dragged : at(event.clientX - box.left - box.width / 2);
      from = null;
      this.dragged = null;
      this.ask({ cmd: 'time', at: to });
    });
    // The picture follows, ten times a second.
    this.follow = () => {
      if (this.dragged !== null) this.wallpaper.ask({ cmd: 'time', at: this.dragged });
    };
  }

  shown() {
    return this.dragged ?? this.state?.unix ?? Date.now() / 1000;
  }

  runs(rate) {
    return this.state?.time.mode === 'running' && Math.abs(this.state.time.rate - rate) < 0.5;
  }

  /** The light at the place in view can be worked out. */
  placed() {
    const here = this.state?.here;
    return !!here && Fmt.isNum(here.lat) && (!here.body || (Fmt.isNum(here.sun_drift_deg_h) && here.body !== 'sun'));
  }

  size() {
    const scale = Math.max(1, Math.min(2.6, innerHeight / 960, innerWidth / 1180));
    this.root.style.setProperty('--s', `${scale}px`);
    this.hint.style.setProperty('--s', `${scale}px`);
    this.root.classList.toggle('narrow', innerWidth < 1180);
    this.painted = '';
  }

  /** How far up from the edge, in hundredths of the height: a taskbar covers it. */
  setBottom(share) {
    document.body.style.setProperty('--bottom', `${share}vh`);
  }

  setMode(mode) {
    this.mode = mode;
    this.show(mode === 'always');
    this.hint.classList.remove('here');
  }

  show(open) {
    if (this.open === open) return;
    this.open = open;
    this.touched = performance.now();
    this.hint.classList.remove('here');
    if (!open) this.places.hidden = true;
    this.refresh();
    this.root.classList.toggle('here', open);
    document.body.classList.toggle('controls', open);
  }

  /** The picture was clicked, not dragged. */
  clicked() {
    if (this.mode === 'click') this.show(!this.open);
  }

  /** Says once how the panel is opened. */
  greet() {
    if (this.mode !== 'click') return;
    this.hint.classList.add('here');
    setTimeout(() => this.hint.classList.remove('here'), 9000);
  }

  togglePlaces() {
    if (this.places.hidden) this.fillPlaces();
    this.places.hidden = !this.places.hidden;
    this.touched = performance.now();
  }

  fillPlaces() {
    const { body } = this.state;
    const list = body === 'earth'
      ? EARTH_PLACES.map(([name, lat, lon, alt_km, pitch, heading]) => [name, { cmd: 'goto', lat, lon, alt_km, pitch, heading, fov: 60, fly_s: 4 }])
      : (this.wallpaper.ask({ cmd: 'places', limit: 20 })?.results ?? []).map(({ name, lat, lon }) => [name, { cmd: 'goto', place: name, body, lat, lon, fly_s: 4 }]);
    this.places.replaceChildren(...list.map(([name, request]) => word(name, () => {
      this.places.hidden = true;
      this.ask(request);
    })));
    if (!list.length) this.places.append(make('span', 'dim', 'No places are named here.'));
    this.places.dataset.of = body;
  }

  /** Brings what is written up to date; a few times a second while it shows. */
  tick(now) {
    if (!this.open) return;
    if (this.mode === 'click' && now - this.touched > HIDE_AFTER) {
      this.show(false);
      return;
    }
    if (now - (this.looked ?? 0) < (this.dragged === null ? 250 : 100)) return;
    this.looked = now;
    this.follow();
    this.refresh();
  }

  refresh() {
    if (!this.open) return;
    const answer = this.wallpaper.ask({ cmd: 'state' });
    if (!answer?.ok) return;
    const st = this.state = answer.state ?? answer;
    const here = st.here ?? {}, world = st.world ?? { name: st.body, display: 'Earth' };
    const shown = this.shown(), live = st.time.mode === 'live' && this.dragged === null, paused = st.time.mode === 'paused';

    say(this.title, Fmt.placeTitle(here, st.body, st.view));
    say(this.about, here.body ? Fmt.worldSentence(here, st.view) : Fmt.placeSentence(here, true));
    say(this.camera, Fmt.cameraSentence(st));

    say(this.clock, Fmt.clockHM(shown));
    this.clock.classList.toggle('moved', !live);
    say(this.pause, paused ? 'Run' : 'Pause');
    this.rates.forEach(([rate, button]) => button.classList.toggle('chosen', this.runs(rate)));
    say(this.day, Fmt.daySentence(shown, live ? st.unix : Date.now() / 1000, live, paused));
    this.now.hidden = live;

    const planet = world.parent?.name ?? world.name;
    this.dots.forEach(([name, dot]) => dot.classList.toggle('chosen', world.name === name || (planet === name && name !== 'earth')));
    const family = planet === 'earth' ? [] : world.family ?? [];
    const families = family.map(one => one.name).join();
    if (this.moons.dataset.of !== families) {
      this.moons.dataset.of = families;
      this.moons.replaceChildren(...family.map(({ name, display }) => {
        const button = word(display, () => this.go(`body ${name}`), true);
        button.dataset.name = name;
        return button;
      }));
    }
    for (const button of this.moons.children) button.classList.toggle('chosen', button.dataset.name === world.name);
    this.low.hidden = world.name === 'sun';
    say(this.low, st.body === 'earth' ? 'From the ISS' : 'From low orbit');
    this.low.classList.toggle('chosen', st.view === 'iss' || st.view === 'orbit');
    say(this.whole, `Whole ${world.display}`);
    this.whole.classList.toggle('chosen', st.view === 'globe' || st.view === 'fixed');
    say(this.event, Fmt.nextEvent(st));
    this.watch.hidden = !st.next_event;
    if (!this.places.hidden && this.places.dataset.of !== st.body) this.fillPlaces();
    this.paint(shown);
  }

  paint(shown) {
    const { band, state: { here = {}, unix } } = this;
    const width = band.clientWidth, height = band.clientHeight;
    if (!width) return;
    const placed = this.placed();
    const key = [Math.round(shown / Math.max(1, (2 * DAY_SECONDS) / width)), width, here.body, placed && Math.round(here.lat), placed && Math.round(here.lon), this.events.at].join();
    if (Math.abs(shown - this.events.at) > DAY_SECONDS / 4 && performance.now() - this.events.asked > 1500) {
      const answer = this.wallpaper.ask({ cmd: 'events', from: shown - DAY_SECONDS, to: shown + DAY_SECONDS });
      this.events = { at: shown, asked: performance.now(), list: answer?.events ?? [] };
    }
    if (key === this.painted) return;
    this.painted = key;
    const x = moment => width / 2 + ((moment - shown) / (2 * DAY_SECONDS)) * width;
    [band.width, band.height] = [width, height];
    const ink = band.getContext('2d');
    const fill = ink.createLinearGradient(0, 0, width, 0);
    const steps = placed ? 240 : 1;
    for (let i = 0; i <= steps; i++) {
      const moment = shown + ((i / steps) * 2 - 1) * DAY_SECONDS;
      fill.addColorStop(i / steps, placed ? Fmt.skyColour(Fmt.lightHeight(here, moment, unix)) : 'rgba(120,130,150,0.45)');
    }
    ink.fillStyle = fill;
    ink.fillRect(0, 0, width, height);
    for (const event of this.events.list) {
      if (Math.abs(event.unix - shown) > DAY_SECONDS) continue;
      const eclipse = event.kind.endsWith('eclipse');
      ink.beginPath();
      if (eclipse) ink.rect(x(event.unix) - height / 8, 0, height / 4, height);
      else ink.arc(x(event.unix), height / 2, height / 4, 0, 7);
      ink.fillStyle = eclipse ? '#ffd48a' : '#f4f1ea';
      ink.strokeStyle = '#05080f';
      ink.fill();
      ink.stroke();
    }
    // Every six hours by the clock on this desk, the day's name at midnight.
    const zone = Fmt.zoneSeconds(shown), marks = [];
    for (let t = Math.ceil((shown - DAY_SECONDS + zone) / 21600) * 21600 - zone; t <= shown + DAY_SECONDS; t += 21600) {
      const midnight = Math.round(t + zone) % DAY_SECONDS === 0;
      const mark = make('span', midnight ? 'midnight' : '', midnight ? Fmt.localDay(t) : Fmt.clockHM(t));
      const at = x(t);
      if (at < 24 || at > width - (midnight ? 110 : 24)) mark.textContent = '';
      mark.style.left = `${at}px`;
      marks.push(mark);
    }
    this.ticks.replaceChildren(...marks);
  }
}
