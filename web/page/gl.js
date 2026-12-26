// WebGL 2 for the renderer (src/webgl.rs), which calls these functions as the
// module "page" (src/webgl/page.rs): objects by number, draws, timing. The
// maps come through maps.js.
'use strict';

/** page::Format: internal format, format and type of its texels, array to hand them over in. */
const formatsOf = gl => [
  [gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, Uint8Array],
  [gl.SRGB8_ALPHA8, gl.RGBA, gl.UNSIGNED_BYTE, Uint8Array],
  [gl.R8, gl.RED, gl.UNSIGNED_BYTE, Uint8Array],
  [gl.RG8, gl.RG, gl.UNSIGNED_BYTE, Uint8Array],
  [gl.RGBA16F, gl.RGBA, gl.HALF_FLOAT, Uint16Array],
  [gl.R11F_G11F_B10F, gl.RGB, gl.FLOAT, Float32Array],
  [gl.RGBA32F, gl.RGBA, gl.FLOAT, Float32Array],
  [gl.R32UI, gl.RED_INTEGER, gl.UNSIGNED_INT, Uint32Array],
  [gl.RGB10_A2, gl.RGBA, gl.UNSIGNED_INT_2_10_10_10_REV, Uint32Array],
  [BC4, 0, 0, Uint8Array],
];
const BC4 = 0x8dbb;
const REPEAT_U = 1, REPEAT_V = 2, LINEAR = 4, LEVELS = 8;

const GLOBE = ['body_points', 'planet_texture', 'planet_relief', 'saturn_ring_texture'];
/** page::Program: vertex shader, fragment shader, textures by unit. */
const PROGRAMS = [
  ['earth_vert', 'stars_textured_frag', ['star_panorama', 'moon_albedo', 'moon_relief', 'moon_height', 'body_points']],
  ['stars_points_vert', 'stars_points_frag', ['star_catalog']],
  ['earth_vert', 'earth_frag', GLOBE],
  ['earth_vert', 'earth_textured_frag', ['sky_tables', 'day_color_east', 'vt_page_table', 'vt_day_atlas', 'relief_normals', 'static_relief_atlas',
    'tiling_noise', 'cloud_props_map', 'clouds_ba', 'static_night_atlas', 'night_emission', 'lamp_mix', 'unreal_cloud_atlas', 'snow_cover',
    'aurora_front', 'aurora_behind']],
  ['earth_vert', 'aurora_layer_frag', []],
  ['earth_vert', 'bloom_frag', ['scene', 'coarse_bloom']],
  ['earth_vert', 'post_earth_frag', ['scene', 'bloom_map']],
  ['earth_vert', 'post_world_frag', ['scene', 'bloom_map']],
  ['screen_vert', 'post_earth_frag', ['scene', 'bloom_map']],
  ['screen_vert', 'post_world_frag', ['scene', 'bloom_map']],
  ['earth_vert', 'between_frag', ['still_a', 'still_b', 'still_c']],
  ['earth_vert', 'meter_frag', GLOBE],
];
/** page::Block */
const BLOCKS = ['FrameData', 'VtParams', 'StaticVtParams', 'BodyPoints', 'StarFrame', 'BloomPass', 'PostFrame', 'BetweenFrame'];
const FRAME = 0, STILL_PART = 1, LAST_STILL_PART = 2, BETWEEN = 3;

/** A shader that gives light and transmittance, for browsers whose WebGL cannot blend by both at once: `part` says which it gives. */
function oneOutput(source) {
  if (!source.includes('index = 1')) return source;
  return `${source.replace(/#extension GL_EXT_blend_func_extended.*\n/, '')
    .replace(/layout\(location = 0, index = 0\) out (.*?;)/, '$1')
    .replace(/layout\(location = 0, index = 1\) out (.*?;)/, '$1\nlayout(location = 0) out highp vec4 out_part;\nuniform highp int part;')
    .replace(/void main\(\)/, 'void whole()')}
void main() {
  whole();
  out_part = part == 0 ? out_color : vec4(out_transmittance.rgb, 1.0);
}
`;
}

/** The page's own picture has its first row at the bottom. */
const screenVertex = source => source.replace(/gl_Position = ([^;]+);/, 'gl_Position = $1;\n    gl_Position.y = -gl_Position.y;');

class Programs {
  constructor(gl, sources) {
    this.gl = gl;
    this.both = gl.getExtension('WEBGL_blend_func_extended') ?? gl.getExtension('EXT_blend_func_extended');
    this.parallel = gl.getExtension('KHR_parallel_shader_compile');
    this.sources = { ...sources, screen_vert: screenVertex(sources.earth_vert) };
    this.shaders = {};
    this.failed = null;
    this.all = PROGRAMS.map(([vertex, fragment, units]) => this.start(vertex, fragment, units, this.both && fragment !== 'meter_frag'));
  }

  shader(name, kind, both) {
    return this.shaders[name] ??= (() => {
      const { gl } = this;
      const shader = gl.createShader(kind);
      gl.shaderSource(shader, both ? this.sources[name] : oneOutput(this.sources[name]));
      gl.compileShader(shader);
      return shader;
    })();
  }

  start(vertex, fragment, units, both = true) {
    const { gl } = this;
    const program = gl.createProgram();
    const shaders = [this.shader(vertex, gl.VERTEX_SHADER, true), this.shader(fragment, gl.FRAGMENT_SHADER, both)];
    shaders.forEach(shader => gl.attachShader(program, shader));
    gl.linkProgram(program);
    return { program, shaders, units, name: fragment, ready: false, part: null };
  }

  /** Compiled and set up; asking does not wait for it. */
  ready(entry) {
    if (entry.ready || this.failed) return entry.ready;
    const { gl } = this;
    if (this.parallel && !gl.getProgramParameter(entry.program, this.parallel.COMPLETION_STATUS_KHR)) return false;
    if (gl.isContextLost()) return false;
    if (!gl.getProgramParameter(entry.program, gl.LINK_STATUS)) {
      this.failed = `${entry.name}: ${entry.shaders.map(shader => gl.getShaderInfoLog(shader)).join('\n')}\n${gl.getProgramInfoLog(entry.program)}`;
      console.error('earth: a shader does not compile:', this.failed);
      return false;
    }
    gl.useProgram(entry.program);
    entry.units.forEach((name, unit) => gl.uniform1i(gl.getUniformLocation(entry.program, name), unit));
    entry.part = gl.getUniformLocation(entry.program, 'part');
    BLOCKS.forEach((name, binding) => {
      const index = gl.getUniformBlockIndex(entry.program, name);
      if (index !== gl.INVALID_INDEX) gl.uniformBlockBinding(entry.program, index, binding);
    });
    return entry.ready = true;
  }
}

/** What pictures cost the GPU, in ms: measured by it, or else by when it was done. */
class Timer {
  constructor(gl) {
    this.gl = gl;
    this.queries = gl.getExtension('EXT_disjoint_timer_query_webgl2');
    this.waiting = [];
    this.open = null;
    this.free = [];
    this.parts = 0;
    this.last = [0, 0];
  }

  begin(kind) {
    if (this.open || this.waiting.length > 24) return;
    const { gl } = this;
    if (this.queries) {
      const query = this.free.pop() ?? gl.createQuery();
      gl.beginQuery(this.queries.TIME_ELAPSED_EXT, query);
      this.open = { kind, query };
    } else {
      this.open = { kind, at: performance.now() };
    }
  }

  end() {
    const { gl, open } = this;
    if (!open) return;
    if (open.query) gl.endQuery(this.queries.TIME_ELAPSED_EXT);
    else open.sync = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
    this.waiting.push(open);
    this.open = null;
  }

  /** Takes in what has been measured; called between frames. */
  collect() {
    const { gl } = this;
    while (this.waiting.length) {
      const { kind, query, sync, at } = this.waiting[0];
      let ms;
      if (query) {
        if (!gl.getQueryParameter(query, gl.QUERY_RESULT_AVAILABLE)) return;
        ms = gl.getQueryParameter(query, gl.QUERY_RESULT) * 1e-6;
        this.free.push(query);
        if (gl.getParameter(this.queries.GPU_DISJOINT_EXT)) ms = NaN;
      } else {
        if (gl.getSyncParameter(sync, gl.SYNC_STATUS) !== gl.SIGNALED) return;
        gl.deleteSync(sync);
        // (Seen a refresh late: a guess, and never a short one.)
        ms = Math.max(performance.now() - at - 8, 0.5);
      }
      this.waiting.shift();
      if (Number.isNaN(ms)) this.parts = 0;
      else if (kind === STILL_PART) this.parts += ms;
      else {
        const slot = kind === BETWEEN ? 1 : 0;
        const whole = kind === LAST_STILL_PART ? ms + this.parts : ms;
        if (kind === LAST_STILL_PART) this.parts = 0;
        // (One slow frame is no slow GPU.)
        this.last[slot] = this.last[slot] ? this.last[slot] * 0.75 + whole * 0.25 : whole;
      }
    }
  }
}

/** Everything the module "page" does but maps. */
class Page {
  constructor(gl, sources) {
    this.gl = gl;
    this.formats = formatsOf(gl);
    gl.getExtension('EXT_color_buffer_float');
    gl.getExtension('OES_texture_float_linear');
    this.compressed = !!gl.getExtension('EXT_texture_compression_rgtc') && !!gl.getExtension('WEBGL_compressed_texture_s3tc_srgb');
    gl.getExtension('WEBGL_compressed_texture_s3tc');
    this.along = gl.getExtension('EXT_texture_filter_anisotropic');
    this.programs = new Programs(gl, sources);
    this.timer = new Timer(gl);
    this.textures = new Map();
    this.targets = new Map([[0, null]]);
    this.next = 1;
    this.units = new Array(16).fill(0);
    this.bound = new Array(16).fill(null);
    this.blocks = BLOCKS.map(() => ({ buffer: gl.createBuffer(), size: 0, last: null }));
    this.sync = null;
    this.asked = null;
    this.maps = null;
    this.memory = null;
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
    gl.pixelStorei(gl.UNPACK_COLORSPACE_CONVERSION_WEBGL, gl.NONE);
    gl.disable(gl.DITHER);
    this.imports = Object.fromEntries(['texture_make', 'texture_drop', 'texture_put', 'texture_levels', 'target_make', 'target_drop', 'begin',
      'scissor', 'program_ready', 'block', 'bind', 'draw', 'time_begin', 'time_end', 'time_read', 'fence', 'fence_passed', 'pixels_ask',
      'pixels_take'].map(name => [name, this[name].bind(this)]));
  }

  /** Bytes the app has at `at`. */
  bytes(at, length) {
    return new Uint8Array(this.memory.buffer, at, length);
  }

  // ---- textures

  /** Takes a texture to unit 0, to be changed there. */
  hold(texture) {
    const { gl } = this;
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(texture.target, texture.object);
    this.bound[0] = null;
  }

  make(internal, width, height, layers, levels, sampling, along = 1) {
    const { gl } = this;
    const target = layers ? gl.TEXTURE_2D_ARRAY : gl.TEXTURE_2D;
    const texture = { object: gl.createTexture(), target, width, height, levels };
    this.hold(texture);
    if (layers) gl.texStorage3D(target, levels, internal, width, height, layers);
    else gl.texStorage2D(target, levels, internal, width, height);
    const near = sampling & LINEAR ? gl.LINEAR : gl.NEAREST;
    gl.texParameteri(target, gl.TEXTURE_MAG_FILTER, near);
    gl.texParameteri(target, gl.TEXTURE_MIN_FILTER, sampling & LEVELS ? gl.LINEAR_MIPMAP_LINEAR : near);
    gl.texParameteri(target, gl.TEXTURE_WRAP_S, sampling & REPEAT_U ? gl.REPEAT : gl.CLAMP_TO_EDGE);
    gl.texParameteri(target, gl.TEXTURE_WRAP_T, sampling & REPEAT_V ? gl.REPEAT : gl.CLAMP_TO_EDGE);
    if (along > 1 && this.along && sampling & LEVELS) {
      gl.texParameterf(target, this.along.TEXTURE_MAX_ANISOTROPY_EXT, Math.min(along, gl.getParameter(this.along.MAX_TEXTURE_MAX_ANISOTROPY_EXT)));
    }
    return texture;
  }

  keep(texture) {
    this.textures.set(this.next, texture);
    return this.next++;
  }

  texture_make(format, width, height, layers, levels, sampling) {
    const texture = this.make(this.formats[format][0], width, height, layers, levels, sampling);
    texture.format = format;
    return this.keep(texture);
  }

  texture_drop(id) {
    const texture = this.textures.get(id);
    if (!texture) return;
    this.maps.dropped(texture);
    this.gl.deleteTexture(texture.object);
    this.textures.delete(id);
  }

  texture_put(id, level, x, y, layer, width, height, at, length) {
    const { gl } = this;
    const texture = this.textures.get(id);
    const [internal, format, type, Texels] = this.formats[texture.format];
    const texels = new Texels(this.memory.buffer, at, length / Texels.BYTES_PER_ELEMENT);
    this.hold(texture);
    if (!format) gl.compressedTexSubImage2D(texture.target, level, x, y, width, height, internal, texels);
    else if (texture.target === gl.TEXTURE_2D_ARRAY) gl.texSubImage3D(texture.target, level, x, y, layer, width, height, 1, format, type, texels);
    else gl.texSubImage2D(texture.target, level, x, y, width, height, format, type, texels);
  }

  texture_levels(id) {
    const texture = this.textures.get(id);
    this.hold(texture);
    this.gl.generateMipmap(texture.target);
  }

  // ---- passes

  target_make(first, second, level) {
    const { gl } = this;
    const object = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, object);
    const parts = [first, second].filter(id => id);
    parts.forEach((id, i) => gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0 + i, gl.TEXTURE_2D, this.textures.get(id).object, level));
    gl.drawBuffers(parts.map((_, i) => gl.COLOR_ATTACHMENT0 + i));
    this.targets.set(this.next, object);
    return this.next++;
  }

  target_drop(id) {
    this.gl.deleteFramebuffer(this.targets.get(id));
    this.targets.delete(id);
  }

  begin(target, width, height, clear) {
    const { gl } = this;
    if (!target) this.presented = true;
    gl.bindFramebuffer(gl.FRAMEBUFFER, this.targets.get(target));
    gl.viewport(0, 0, width, height);
    gl.disable(gl.SCISSOR_TEST);
    if (clear) {
      gl.clearColor(0, 0, 0, 0);
      gl.clear(gl.COLOR_BUFFER_BIT);
    }
  }

  scissor(x, y, width, height) {
    this.gl.enable(this.gl.SCISSOR_TEST);
    this.gl.scissor(x, y, width, height);
  }

  program_ready(program) {
    return this.programs.ready(this.programs.all[program]) ? 1 : 0;
  }

  block(binding, at, length) {
    const { gl } = this;
    const block = this.blocks[binding], bytes = this.bytes(at, length);
    gl.bindBufferBase(gl.UNIFORM_BUFFER, binding, block.buffer);
    if (block.last?.length === length && block.last.every((byte, i) => byte === bytes[i])) return;
    block.last = bytes.slice();
    // (As large as any shader's view of it: blocks end on 16 bytes.)
    if (block.size !== length) gl.bufferData(gl.UNIFORM_BUFFER, block.size = length, gl.STREAM_DRAW);
    gl.bufferSubData(gl.UNIFORM_BUFFER, 0, bytes);
  }

  bind(unit, id) {
    this.units[unit] = id;
  }

  draw(number, blend, vertices) {
    const { gl } = this;
    const entry = this.programs.all[number];
    if (!this.programs.ready(entry)) return;
    gl.useProgram(entry.program);
    entry.units.forEach((_, unit) => {
      const texture = this.textures.get(this.units[unit]);
      if (!texture || this.bound[unit] === texture) return;
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(texture.target, texture.object);
      this.bound[unit] = texture;
    });
    if (blend === 0) {
      gl.disable(gl.BLEND);
    } else {
      gl.enable(gl.BLEND);
      gl.blendFuncSeparate(gl.ONE, gl.ONE, gl.ZERO, gl.ONE);
      if (blend === 1 && !entry.part) {
        gl.blendFuncSeparate(gl.ONE, this.programs.both.SRC1_COLOR_WEBGL ?? 0x88f9, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      } else if (blend === 1) {
        // First what is there is dimmed, then the light added.
        gl.uniform1i(entry.part, 1);
        gl.blendFuncSeparate(gl.ZERO, gl.SRC_COLOR, gl.ZERO, gl.ONE);
        gl.drawArrays(gl.TRIANGLES, 0, vertices);
        gl.uniform1i(entry.part, 0);
        gl.blendFuncSeparate(gl.ONE, gl.ONE, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
      }
    }
    gl.drawArrays(gl.TRIANGLES, 0, vertices);
    // (While set, it allows one picture to draw into: the aurora needs two.)
    if (blend === 1) gl.blendFunc(gl.ONE, gl.ZERO);
  }

  // ---- what the GPU says

  time_begin(kind) {
    this.timer.begin(kind);
  }

  time_end() {
    this.timer.end();
  }

  time_read(between) {
    return this.timer.last[between];
  }

  fence() {
    if (this.sync) this.gl.deleteSync(this.sync);
    this.sync = this.gl.fenceSync(this.gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
  }

  fence_passed() {
    return !this.sync || this.gl.getSyncParameter(this.sync, this.gl.SYNC_STATUS) === this.gl.SIGNALED ? 1 : 0;
  }

  pixels_ask(target, width, height) {
    const { gl } = this;
    this.pixels ??= gl.createBuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, this.targets.get(target));
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, this.pixels);
    gl.bufferData(gl.PIXEL_PACK_BUFFER, width * height * 16, gl.STREAM_READ);
    gl.readPixels(0, 0, width, height, gl.RGBA, gl.FLOAT, 0);
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, null);
    if (this.asked) gl.deleteSync(this.asked);
    this.asked = gl.fenceSync(gl.SYNC_GPU_COMMANDS_COMPLETE, 0);
  }

  pixels_take(at, floats) {
    const { gl } = this;
    if (!this.asked || gl.getSyncParameter(this.asked, gl.SYNC_STATUS) !== gl.SIGNALED) return 0;
    gl.deleteSync(this.asked);
    this.asked = null;
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, this.pixels);
    gl.getBufferSubData(gl.PIXEL_PACK_BUFFER, 0, new Float32Array(this.memory.buffer, at, floats));
    gl.bindBuffer(gl.PIXEL_PACK_BUFFER, null);
    return 1;
  }

  /** After the app's part of a refresh. */
  after() {
    this.timer.collect();
    this.gl.flush();
  }
}
