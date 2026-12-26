// Runs the app (earth.wasm, src/wayland/web.rs) on the page: gives it the
// canvas, the display's refreshes, the pointer and the settings.
'use strict';

const letters = { in: new TextEncoder(), out: new TextDecoder() };

class Wallpaper {
  constructor(canvas) {
    this.canvas = canvas;
    this.app = null;
    this.fps = 60;
    this.scale = 1;
    this.paused = false;
    this.visible = false;
    this.times = [];
    this.count = 0;
    this.last = 0;
    this.onStart = [];
    this.tick = this.tick.bind(this);
    canvas.addEventListener('webglcontextlost', event => {
      event.preventDefault();
      this.stop();
    });
    canvas.addEventListener('webglcontextrestored', () => this.start().catch(error => this.fail(error)));
    addEventListener('resize', () => this.fit());
  }

  /** Reads everything the app starts from. Again after the GPU was lost. */
  async start() {
    const { canvas } = this;
    this.failure = null;
    const run = this.run = Symbol('run');
    const gl = this.gl ??= canvas.getContext('webgl2', {
      alpha: false, antialias: false, depth: false, stencil: false, powerPreference: 'high-performance',
    });
    if (!gl) throw new Error('this browser has no WebGL 2');
    const page = new Page(gl, SHADERS);
    if (!page.compressed) throw new Error('this graphics card cannot read compressed maps');
    const [unpacker, index, appFiles, code] = await Promise.all([
      Unpacker.start(3), readFile('data/maps.json', 'text'), readFile('data/app.json', 'text'), readFile('page/earth.wasm'),
    ]);
    const maps = new Maps(page, JSON.parse(index), unpacker);
    const files = new Map(await Promise.all(Object.entries(JSON.parse(appFiles)).map(async ([path, { file, bytes }]) =>
      [path, new Uint8Array(await unpacker.unpack(await readFile(`data/app/${file}`), bytes))])));
    // (The GPU was lost meanwhile.)
    if (run !== this.run) return unpacker.stop();
    const wasi = new Wasi(files, {
      EARTH_NATIVE_DATA_DIR: '/data',
      EARTH_NATIVE_EPHEMERIS: '/data/textures/ephemeris.bin',
      ...this.variables,
    });
    const { instance } = await WebAssembly.instantiate(code, {
      page: { ...page.imports, ...maps.imports }, wasi_snapshot_preview1: wasi.imports,
    });
    page.memory = wasi.memory = instance.exports.memory;
    Object.assign(this, { page, maps, unpacker, wasi });
    instance.exports._initialize();
    instance.exports.render_scale(this.scale);
    this.fitCanvas();
    if (!instance.exports.start(canvas.width, canvas.height)) throw new Error('the app did not start');
    // (The app has read them: 25 MB.)
    for (const path of files.keys()) if (path.startsWith('/data/places/')) files.delete(path);
    this.app = instance.exports;
    this.onStart.forEach(act => act());
    this.wake();
  }

  stop() {
    this.run = null;
    this.app = null;
    this.visible = false;
    this.maps?.stop();
    this.unpacker?.stop();
  }

  fitCanvas() {
    this.canvas.width = Math.max(innerWidth, 1);
    this.canvas.height = Math.max(innerHeight, 1);
  }

  fit() {
    if (!this.app || (this.canvas.width === innerWidth && this.canvas.height === innerHeight)) return;
    this.fitCanvas();
    this.app.resize(this.canvas.width, this.canvas.height);
  }

  setScale(share) {
    if (share === this.scale) return;
    this.scale = share;
    this.app?.render_scale(share);
    this.app?.resize(this.canvas.width, this.canvas.height);
  }

  setPaused(paused) {
    if (this.paused === paused) return;
    this.paused = paused;
    if (!paused) this.wake();
  }

  wake() {
    if (!this.app || this.paused) return;
    this.app.rested();
    this.times.length = 0;
    cancelAnimationFrame(this.asked);
    this.asked = requestAnimationFrame(this.tick);
  }

  /** Seconds between the display's refreshes: the middle of the last ones. */
  refresh(at) {
    const { times } = this;
    if (times.length && at - times[times.length - 1] > 250) times.length = 0;
    times.push(at);
    if (times.length > 40) times.shift();
    if (times.length < 8) return 1 / 60;
    const steps = times.slice(1).map((time, i) => time - times[i]).sort((a, b) => a - b);
    return steps[steps.length >> 1] / 1000;
  }

  /** A refresh of the display. Every so many are the app's, as even as the wanted rate allows. */
  tick(at) {
    if (!this.app || this.paused) return;
    this.asked = requestAnimationFrame(this.tick);
    const refresh = this.refresh(at);
    const every = Math.max(Math.ceil(1 / refresh / this.fps - 0.1), 1);
    if (++this.count % every) return;
    const { app, page, maps } = this;
    if (page.programs.failed) {
      this.fail(new Error(page.programs.failed));
      return;
    }
    const begun = performance.now();
    page.presented = false;
    this.beforeFrame?.(begun);
    app.frame(Math.max(begun - at, 0) / 1000, refresh * every);
    maps.work(this.visible ? 2 : 14);
    page.after();
    if (!this.visible && app.started()) {
      this.visible = true;
      this.canvas.classList.add('here');
      this.onVisible?.();
    }
    this.spent = performance.now() - begun;
    this.afterFrame?.(begun, at);
  }

  fail(error) {
    console.error('earth:', error);
    this.failure = error;
    this.stop();
    this.onFailure?.(error);
  }

  /** Asks the app something: an object of docs/CONTROL.md. */
  ask(request) {
    if (!this.app) return null;
    const line = letters.in.encode(JSON.stringify(request));
    const at = this.app.room(line.length);
    new Uint8Array(this.app.memory.buffer, at, line.length).set(line);
    const length = this.app.request(at, line.length);
    return JSON.parse(letters.out.decode(new Uint8Array(this.app.memory.buffer, this.app.answer(), length).slice()));
  }

  /** Newer orbital elements of the ISS: two lines, or three. */
  takeOrbit(lines) {
    if (!this.app) return false;
    const line = letters.in.encode(lines);
    const at = this.app.room(line.length);
    new Uint8Array(this.app.memory.buffer, at, line.length).set(line);
    return this.app.set_tle(at, line.length) === 1;
  }
}
