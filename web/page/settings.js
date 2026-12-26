// What Wallpaper Engine tells a wallpaper: its settings (project.json lists
// them), its language, the frame rate allowed, pauses. Also where the view was left, and
// newer elements of the station's orbit. Sets up the whole page.
'use strict';

const KEY = 'earth-native:';
const wallpaper = new Wallpaper(document.getElementById('picture'));
const panel = new Panel(wallpaper);
/** Those of project.json (DEFAULTS: tools/web-build, from web/workshop.json). */
const settings = { ...DEFAULTS };

function remember(name, value) {
  try {
    localStorage.setItem(KEY + name, JSON.stringify(value));
  } catch { /* It starts from the settings then. */ }
}

function remembered(name) {
  try {
    return JSON.parse(localStorage.getItem(KEY + name));
  } catch {
    return null;
  }
}

const clock = new Clock(settings);

const text = line => wallpaper.ask({ cmd: 'text', line });

/** Goes to the world and the view of the settings. */
function goThere(instant) {
  const { world, view, lens } = settings;
  if (world !== 'earth' || !instant) text(`body ${world}${instant ? ' instant' : ''}`);
  if (view === 'globe') text('camera globe');
  else if (world === 'earth') text(`camera iss 0 auto ${lens}`);
  else if (world !== 'sun') text('camera orbit');
}

const chosen = () => [settings.world, settings.view, settings.lens].join();

/** The view the wallpaper starts with: the one it was left at, unless other settings were chosen since. */
function begin() {
  const left = remembered('left');
  goThere(true);
  if (left?.chosen === chosen() && left.world && left.world !== settings.world) {
    text(`body ${left.world} instant`);
    if (left.view === 'orbit') text('camera orbit');
    if (left.view === 'globe') text('camera globe');
  } else if (left?.chosen === chosen() && left.view === 'globe' && settings.view !== 'globe') {
    text('camera globe');
  }
  if (settings.speed !== '1') wallpaper.ask({ cmd: 'time', rate: Number(settings.speed) });
  begun = true;
}

let begun = false;
wallpaper.onStart.push(begin);

window.wallpaperPropertyListener = {
  applyUserProperties(properties) {
    const before = { ...settings };
    for (const key of Object.keys(settings)) if (properties[key]) settings[key] = properties[key].value;
    if (settings.quality !== before.quality) wallpaper.setScale(Number(settings.quality));
    if (settings.panel !== before.panel) panel.setMode(settings.panel);
    if (settings.panelbottom !== before.panelbottom) panel.setBottom(settings.panelbottom);
    clock.changed();
    if (!begun) return;
    if (settings.world !== before.world || settings.view !== before.view || settings.lens !== before.lens) goThere(!wallpaper.visible);
    if (settings.speed !== before.speed) wallpaper.ask({ cmd: 'time', ...(settings.speed === '1' ? { mode: 'live' } : { rate: Number(settings.speed) }) });
  },
  applyGeneralProperties(properties) {
    if (properties.fps) wallpaper.fps = properties.fps;
    if (properties.language) clock.setLanguage(properties.language);
  },
  setPaused(paused) {
    wallpaper.setPaused(paused);
    clock.setAwake(!paused);
  },
};
// Wallpaper Engine says how many frames it wants soon after the start.
wallpaper.fps = window.wallpaperRegisterAudioListener ? 30 : 60;

// ---- the pointer: drag to look around, click for the panel

{
  let held = null;
  // Whether a move says which buttons are down: Wallpaper Engine's may not.
  let told = false;
  const { canvas } = wallpaper;
  const release = () => {
    if (held?.moved) wallpaper.app?.hold(0);
    held = null;
  };
  canvas.addEventListener('mousedown', event => {
    if (event.button === 0) held = { x: event.clientX, y: event.clientY, moved: false };
  });
  addEventListener('mousemove', event => {
    if (!held) return;
    if (event.buttons & 1) told = true;
    // (Let go where the page was not told.)
    else if (told) return release();
    const [x, y] = [event.clientX - held.x, event.clientY - held.y];
    if (!held.moved && (!settings.drag || Math.hypot(x, y) < 4)) return;
    if (!held.moved) wallpaper.app?.hold(1);
    held.moved = true;
    wallpaper.app?.drag(x, y);
    [held.x, held.y] = [event.clientX, event.clientY];
  });
  addEventListener('mouseup', event => {
    if (event.button !== 0 || !held) return;
    if (!held.moved) panel.clicked();
    release();
  });
  // (In a browser: Wallpaper Engine passes no wheel on.)
  canvas.addEventListener('wheel', event => {
    event.preventDefault();
    wallpaper.app?.zoom(-Math.sign(event.deltaY));
  }, { passive: false });
}

// ---- the station's orbit: the one in the folder, or a newer one, fetched once a day

const ORBITS = ['https://celestrak.org/NORAD/elements/gp.php?CATNR=25544&FORMAT=TLE', 'https://api.wheretheiss.at/v1/satellites/25544/tles?format=text'];
const A_DAY = 86400e3;

async function newerOrbit() {
  const kept = remembered('orbit') ?? { at: 0, tried: 0 };
  if (!settings.online || Date.now() - kept.at < A_DAY || Date.now() - kept.tried < A_DAY / 8) return;
  remember('orbit', { ...kept, tried: Date.now() });
  for (const url of ORBITS) {
    try {
      const answer = await fetch(url, { signal: AbortSignal.timeout(15000), credentials: 'omit', referrerPolicy: 'no-referrer' });
      const lines = (await answer.text()).trim();
      if (!answer.ok || !/^1 25544.*\n2 25544/m.test(lines.replace(/\r/g, ''))) continue;
      remember('orbit', { at: Date.now(), tried: Date.now(), lines });
      wallpaper.takeOrbit(lines);
      return;
    } catch { /* The next, or another day. */ }
  }
}

wallpaper.onStart.push(async () => {
  const kept = remembered('orbit');
  if (kept?.lines) wallpaper.takeOrbit(kept.lines);
  try {
    wallpaper.takeOrbit(await readFile('page/iss.tle', 'text'));
  } catch { /* The app has one of its own. */ }
});

// ---- now and then

let slowly = 0, looked = 0;
wallpaper.afterFrame = now => {
  panel.tick(now);
  // (In a turn that drew nothing the canvas reads black.)
  if (now - looked > 3000 && wallpaper.visible && wallpaper.page.presented) {
    looked = now;
    clock.look(wallpaper.canvas);
  }
  if (now - slowly < 20000 || !wallpaper.visible) return;
  slowly = now;
  newerOrbit();
  const state = wallpaper.ask({ cmd: 'state' })?.state;
  if (state) remember('left', { world: state.body, view: state.view, chosen: chosen() });
};
wallpaper.onVisible = () => {
  if (settings.panel === 'always') panel.setMode('always');
  else if (!remembered('greeted')) {
    remember('greeted', true);
    panel.greet();
  }
};
wallpaper.onFailure = error => {
  document.body.append(make('p', 'failure', `The picture cannot be drawn here: ${error.message.split('\n')[0]}.`));
};
clock.setAwake(true);
document.addEventListener('visibilitychange', () => clock.setAwake(!document.hidden));
wallpaper.start().catch(error => wallpaper.fail(error));
