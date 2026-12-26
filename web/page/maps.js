// The maps (tools/web-pack says how they lie in data/). Those held whole come
// in pieces, coarse levels first; the four too large for that in groups of
// 4 x 4 tiles, as src/webgl/tiles.rs asks for them.
'use strict';

const TILE = 264, INSIDE = 256, BORDER = 4;
const BC4_TILE = TILE / 4 * (TILE / 4) * 8;
const DAY = 0, RELIEF = 1, NIGHT = 2, CLOUDS = 3;
const LAYERS = ['day', 'relief', 'night', 'clouds'];
const AWAITED = 0, USABLE = 1, COMPLETE = 2, FAILED = 3;
/** Groups read at once, and kept once read; files kept for their other groups. */
const READING = 8, KEPT = 14, FILES_KEPT = 32;
/** What nobody asked for since this long (ms) need not be read. */
const FORGOTTEN = 1500;
/** A map this wide (pixels) will do until the rest is there. */
const WILL_DO = 1024;

const RELIEF_VERTEX = `#version 300 es
void main() {
  gl_Position = vec4(gl_VertexID == 1 ? 3.0 : -1.0, gl_VertexID == 2 ? 3.0 : -1.0, 0.0, 1.0);
}`;
/** Joins the two halves of a normal, which lie side by side; at the finest level from the next one, twice as large. */
const RELIEF_FRAGMENT = `#version 300 es
precision highp float;
uniform highp sampler2D halves;
uniform vec4 from; // offset and scale: from the atlas's pixels to the picture's
out vec2 normal;
void main() {
  vec2 at = from.xy + gl_FragCoord.xy * from.z, size = vec2(textureSize(halves, 0));
  normal = vec2(textureLod(halves, at / size, 0.0).r, textureLod(halves, (at + vec2(0.5 * size.x, 0.0)) / size, 0.0).r);
}`;

class Maps {
  constructor(page, index, unpacker) {
    this.page = page;
    this.gl = page.gl;
    this.index = index;
    this.unpacker = unpacker;
    this.names = new TextDecoder();
    /** Unpacked pieces waiting for the GPU. */
    this.pieces = [];
    this.opening = [];
    this.open = 0;
    this.groups = new Map();
    this.files = new Map();
    this.reading = 0;
    this.asked = 0;
    this.stopped = false;
    this.imports = Object.fromEntries(['map_open', 'map_state', 'tiles_state', 'tile_put'].map(name => [name, this[name].bind(this)]));
    page.maps = this;
  }

  // ---- maps held whole

  map_open(at, length, sampling) {
    const name = this.names.decode(this.page.bytes(at, length).slice());
    const entry = this.index[name];
    if (!entry) return 0;
    const { gl } = this;
    const [kind, colour] = entry.format.split('-');
    const internal = {
      bc1: 0x8c4c, bc3: 0x8c4f, bc4: 0x8dbb, bc5: 0x8dbd, rgba16f: gl.RGBA16F, rgba: colour === 'srgb' ? gl.SRGB8_ALPHA8 : gl.RGBA8,
    }[kind];
    // Its levels lie in the file, or are made here.
    const made = kind === 'rgba' && entry.levels === 1 && sampling & LEVELS;
    const levels = made ? 32 - Math.clz32(Math.max(entry.width, entry.height)) : entry.levels;
    const texture = this.page.make(internal, entry.width, entry.height, 0, levels, sampling, 8);
    const left = new Array(entry.levels).fill(0);
    entry.pieces.forEach(([level]) => left[level]++);
    texture.map = { name, entry, kind, internal, made, left, state: AWAITED, dropped: false };
    if (entry.levels > 1) gl.texParameterf(gl.TEXTURE_2D, gl.TEXTURE_MIN_LOD, entry.levels - 1);
    this.opening.push(texture);
    this.openNext();
    return this.page.keep(texture);
  }

  openNext() {
    while (this.open < 3 && this.opening.length && !this.stopped) {
      const texture = this.opening.shift();
      if (texture.map.dropped) continue;
      this.open++;
      this.read(texture).catch(error => {
        console.error(`earth: map ${texture.map.name}:`, error);
        texture.map.state = FAILED;
      }).finally(() => {
        this.open--;
        this.openNext();
      });
    }
  }

  async read(texture) {
    const { map } = texture;
    const file = await readFile(`data/maps/${map.name}.bin`);
    let under = [];
    for (const [level, row, rows, length, at, packed] of map.entry.pieces) {
      if (map.dropped || this.stopped) return;
      const piece = this.unpacker.unpack(file.slice(at, at + packed), length)
        .then(bytes => new Promise(done => this.pieces.push({ texture, level, row, rows, bytes, done })));
      under.push(piece);
      // (No more in memory than a few: a map can be 85 MB unpacked.)
      if (under.length >= 6) await under.shift();
    }
    await Promise.all(under);
  }

  putPiece({ texture, level, row, rows, bytes, done }) {
    const { gl } = this, { map } = texture;
    done();
    if (map.dropped) return;
    this.page.hold(texture);
    const width = Math.max(texture.width >> level, 1);
    if (map.kind === 'rgba') {
      gl.texSubImage2D(gl.TEXTURE_2D, level, 0, row, width, rows, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(bytes));
    } else if (map.kind === 'rgba16f') {
      gl.texSubImage2D(gl.TEXTURE_2D, level, 0, row, width, rows, gl.RGBA, gl.HALF_FLOAT, new Uint16Array(bytes));
    } else {
      gl.compressedTexSubImage2D(gl.TEXTURE_2D, level, 0, row, width, rows, map.internal, new Uint8Array(bytes));
    }
    map.left[level]--;
    let finest = map.left.length;
    while (finest > 0 && map.left[finest - 1] === 0) finest--;
    if (finest === map.left.length) return;
    gl.texParameterf(gl.TEXTURE_2D, gl.TEXTURE_MIN_LOD, finest);
    if (finest === 0) {
      if (map.made) gl.generateMipmap(gl.TEXTURE_2D);
      map.state = COMPLETE;
    } else if (texture.width >> finest >= WILL_DO) {
      map.state = USABLE;
    }
  }

  map_state(id) {
    return this.page.textures.get(id)?.map?.state ?? COMPLETE;
  }

  dropped(texture) {
    if (texture.map) texture.map.dropped = true;
  }

  // ---- tiles

  group(layer, level, x, y) {
    // The finest relief is drawn from the next level.
    if (layer === RELIEF && level === 0) [level, x, y] = [1, x >> 1, y >> 1];
    const [column, row] = [x >> 2, y >> 2];
    const key = ((layer * 16 + level) * 1024 + row) * 1024 + column;
    let group = this.groups.get(key);
    if (!group) this.groups.set(key, group = { key, layer, level, column, row, state: AWAITED, asked: 0, at: 0, reading: false });
    return group;
  }

  tiles_state(layer, level, x, y) {
    const group = this.group(layer, level, x, y);
    group.asked = ++this.asked;
    group.at = performance.now();
    return group.state;
  }

  /** Starts on the groups asked for most urgently: in the order of the last asking. */
  readGroups() {
    if (this.reading >= READING) return;
    const now = performance.now();
    const waiting = [];
    let kept = [];
    for (const group of this.groups.values()) {
      if (group.state === COMPLETE) kept.push(group);
      else if (group.reading) continue;
      else if (now - group.at > FORGOTTEN) this.groups.delete(group.key);
      else if (group.state === AWAITED) waiting.push(group);
    }
    if (kept.length > KEPT) {
      kept = kept.filter(group => now - group.at > 200).sort((a, b) => a.at - b.at).slice(0, kept.length - KEPT);
      kept.forEach(group => this.dropGroup(group));
    }
    waiting.sort((a, b) => a.asked - b.asked);
    for (const group of waiting.slice(0, READING - this.reading)) {
      group.reading = true;
      this.reading++;
      this.readGroup(group).catch(error => {
        console.error(`earth: tiles ${LAYERS[group.layer]} ${group.level} ${group.row} ${group.column}:`, error);
        group.state = FAILED;
      }).finally(() => {
        group.reading = false;
        this.reading--;
        if (!this.stopped) this.readGroups();
      });
    }
  }

  dropGroup(group) {
    this.groups.delete(group.key);
    group.picture?.close?.();
    if (group.staged) this.gl.deleteTexture(group.staged.object);
  }

  file(path) {
    let file = this.files.get(path);
    this.files.delete(path);
    file ??= readFile(path);
    this.files.set(path, file);
    if (this.files.size > FILES_KEPT) this.files.delete(this.files.keys().next().value);
    return file;
  }

  async readGroup(group) {
    const { layer, level, column, row } = group;
    const file = await this.file(`data/tiles/${LAYERS[layer]}/${level}/${row >> 1}_${column >> 1}.bin`);
    const lengths = new Uint32Array(file, 0, 4);
    const place = (row & 1) * 2 + (column & 1);
    let at = 16;
    for (let i = 0; i < place; i++) at += lengths[i];
    if (!lengths[place]) throw new Error('no such tiles');
    const bytes = file.slice(at, at + lengths[place]);
    if (layer === NIGHT) {
      group.picture = new Uint8Array(await this.unpacker.unpack(bytes, 16 * BC4_TILE));
    } else {
      group.picture = await createImageBitmap(new Blob([bytes], { type: 'image/avif' }), { premultiplyAlpha: 'none', colorSpaceConversion: 'none' });
    }
    group.state = COMPLETE;
  }

  tile_put(layer, level, x, y, atlas, atX, atY) {
    const { gl, page } = this;
    const group = this.group(layer, level, x, y);
    const texture = page.textures.get(atlas);
    if (layer === RELIEF) {
      this.putRelief(group, level, x, y, texture, atX, atY);
      return;
    }
    page.hold(texture);
    if (layer === NIGHT) {
      const at = ((y & 3) * 4 + (x & 3)) * BC4_TILE;
      gl.compressedTexSubImage2D(gl.TEXTURE_2D, 0, atX, atY, TILE, TILE, BC4, group.picture.subarray(at, at + BC4_TILE));
      return;
    }
    gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, (x & 3) * INSIDE);
    gl.pixelStorei(gl.UNPACK_SKIP_ROWS, (y & 3) * INSIDE);
    gl.texSubImage2D(gl.TEXTURE_2D, 0, atX, atY, TILE, TILE, layer === DAY ? gl.RGBA : gl.RED, gl.UNSIGNED_BYTE, group.picture);
    gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, 0);
    gl.pixelStorei(gl.UNPACK_SKIP_ROWS, 0);
  }

  putRelief(group, level, x, y, atlas, atX, atY) {
    const { gl, page } = this;
    if (!this.joiner) {
      const program = gl.createProgram();
      [[gl.VERTEX_SHADER, RELIEF_VERTEX], [gl.FRAGMENT_SHADER, RELIEF_FRAGMENT]].forEach(([kind, source]) => {
        const shader = gl.createShader(kind);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
      });
      gl.linkProgram(program);
      this.joiner = { program, from: gl.getUniformLocation(program, 'from'), target: gl.createFramebuffer(), atlas: null };
    }
    if (!group.staged) {
      const { picture } = group;
      group.staged = page.make(gl.R8, picture.width, picture.height, 0, 1, LINEAR);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, picture.width, picture.height, gl.RED, gl.UNSIGNED_BYTE, picture);
      picture.close();
      group.picture = null;
    }
    const { joiner } = this;
    gl.bindFramebuffer(gl.FRAMEBUFFER, joiner.target);
    if (joiner.atlas !== atlas) gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, atlas.object, 0);
    joiner.atlas = atlas;
    gl.useProgram(joiner.program);
    page.hold(group.staged);
    gl.viewport(atX, atY, TILE, TILE);
    gl.disable(gl.SCISSOR_TEST);
    gl.disable(gl.BLEND);
    const scale = level === 0 ? 0.5 : 1;
    const start = (tile, of) => BORDER + tile * INSIDE * scale - of * 4 * INSIDE - BORDER * scale;
    gl.uniform4f(joiner.from, start(x, group.column) - atX * scale, start(y, group.row) - atY * scale, scale, 0);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  /** Hands what has been read to the GPU, for about so many ms. */
  work(budget) {
    const until = performance.now() + budget;
    while (this.pieces.length) {
      this.putPiece(this.pieces.shift());
      if (performance.now() > until) break;
    }
    this.readGroups();
  }

  stop() {
    this.stopped = true;
    this.pieces.length = 0;
  }
}
