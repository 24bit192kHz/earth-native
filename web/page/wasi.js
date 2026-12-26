// The little of an operating system that the app (earth.wasm) asks for: files
// held in memory, the clock, random numbers, a log.
'use strict';

class Wasi {
  /**
   * @param {Map<string, Uint8Array>} files by absolute path
   * @param {Record<string, string>} variables of the environment
   */
  constructor(files, variables, log = console.log) {
    this.files = files;
    this.variables = Object.entries(variables).map(([name, value]) => new TextEncoder().encode(`${name}=${value}\0`));
    this.log = log;
    this.open = new Map([[3, { folder: '/' }]]);
    this.next = 4;
    this.line = '';
    this.memory = null;
    this.wallAhead = Date.now() - performance.now();
    this.imports = Object.fromEntries(['environ_get', 'environ_sizes_get', 'clock_time_get', 'fd_close', 'fd_fdstat_get', 'fd_filestat_get',
      'fd_prestat_get', 'fd_prestat_dir_name', 'fd_read', 'fd_seek', 'fd_write', 'path_create_directory', 'path_filestat_get', 'path_open',
      'path_rename', 'proc_exit', 'random_get', 'sched_yield'].map(name => [name, this[name].bind(this)]));
  }

  get view() {
    if (this.seen?.buffer !== this.memory.buffer) this.seen = new DataView(this.memory.buffer);
    return this.seen;
  }

  bytes(at, length) {
    return new Uint8Array(this.memory.buffer, at, length);
  }

  path(at, length) {
    const parts = new TextDecoder().decode(this.bytes(at, length).slice()).split('/').filter(part => part && part !== '.');
    return `/${parts.join('/')}`;
  }

  isFolder(path) {
    if (path === '/') return true;
    for (const name of this.files.keys()) if (name.startsWith(`${path}/`)) return true;
    return this.folders?.has(path) ?? false;
  }

  environ_sizes_get(count, size) {
    this.view.setUint32(count, this.variables.length, true);
    this.view.setUint32(size, this.variables.reduce((sum, entry) => sum + entry.length, 0), true);
    return 0;
  }

  environ_get(list, text) {
    for (const entry of this.variables) {
      this.view.setUint32(list, text, true);
      this.bytes(text, entry.length).set(entry);
      list += 4;
      text += entry.length;
    }
    return 0;
  }

  clock_time_get(clock, _precision, at) {
    const now = performance.now();
    let time = now;
    if (clock === 0) {
      // Finer than Date.now(), which it follows without jumps; a clock that
      // was set, or a computer that slept, is followed at once.
      const off = Date.now() - now - this.wallAhead;
      this.wallAhead += Math.abs(off) > 1000 ? off : off * 0.002;
      time += this.wallAhead;
    }
    this.view.setBigUint64(at, BigInt(Math.round(time * 1e6)), true);
    return 0;
  }

  random_get(at, length) {
    crypto.getRandomValues(this.bytes(at, length));
    return 0;
  }

  sched_yield() {
    return 0;
  }

  proc_exit(code) {
    throw new Error(`the app ended (${code})`);
  }

  fd_close(fd) {
    return this.open.delete(fd) ? 0 : 8;
  }

  fd_prestat_get(fd, at) {
    if (fd !== 3) return 8;
    this.view.setUint32(at, 0, true);
    this.view.setUint32(at + 4, 1, true);
    return 0;
  }

  fd_prestat_dir_name(fd, at) {
    if (fd !== 3) return 8;
    this.bytes(at, 1)[0] = 47;
    return 0;
  }

  fd_fdstat_get(fd, at) {
    const file = this.open.get(fd);
    if (!file && fd > 2) return 8;
    this.bytes(at, 24).fill(0);
    this.view.setUint8(at, !file ? 2 : file.folder ? 3 : 4);
    this.view.setBigUint64(at + 8, 0xffffffffffffffffn, true);
    this.view.setBigUint64(at + 16, 0xffffffffffffffffn, true);
    return 0;
  }

  stat(at, path) {
    const data = this.files.get(path);
    if (!data && !this.isFolder(path)) return 44;
    this.bytes(at, 64).fill(0);
    this.view.setUint8(at + 16, data ? 4 : 3);
    this.view.setBigUint64(at + 24, 1n, true);
    this.view.setBigUint64(at + 32, BigInt(data?.length ?? 0), true);
    return 0;
  }

  fd_filestat_get(fd, at) {
    const file = this.open.get(fd);
    if (!file) {
      if (fd > 2) return 8;
      this.bytes(at, 64).fill(0);
      this.view.setUint8(at + 16, 2);
      return 0;
    }
    return this.stat(at, file.folder ?? file.path);
  }

  path_filestat_get(_fd, _flags, path, length, at) {
    return this.stat(at, this.path(path, length));
  }

  path_create_directory(_fd, path, length) {
    (this.folders ??= new Set()).add(this.path(path, length));
    return 0;
  }

  path_rename(_from, path, length, _to, target, targetLength) {
    const [old, name] = [this.path(path, length), this.path(target, targetLength)];
    if (!this.files.has(old)) return 44;
    this.files.set(name, this.files.get(old));
    this.files.delete(old);
    return 0;
  }

  path_open(_fd, _look, path, length, how, _rights, _inherited, flags, at) {
    const name = this.path(path, length);
    let file;
    if (this.files.has(name)) {
      if (how & 4) return 20;
      if (how & 2) return 54;
      if (how & 8) this.files.set(name, new Uint8Array(0));
      file = { path: name, at: 0, append: !!(flags & 1) };
    } else if (this.isFolder(name)) {
      file = { folder: name };
    } else {
      if (!(how & 1)) return 44;
      this.files.set(name, new Uint8Array(0));
      file = { path: name, at: 0, append: !!(flags & 1) };
    }
    this.open.set(this.next, file);
    this.view.setUint32(at, this.next++, true);
    return 0;
  }

  fd_seek(fd, offset, from, at) {
    const file = this.open.get(fd);
    if (!file?.path) return fd < 3 ? 70 : 8;
    const base = [0, file.at, this.files.get(file.path)?.length ?? 0][from];
    file.at = base + Number(offset);
    this.view.setBigUint64(at, BigInt(file.at), true);
    return 0;
  }

  fd_read(fd, list, count, at) {
    const file = this.open.get(fd);
    if (!file?.path) return fd === 0 ? (this.view.setUint32(at, 0, true), 0) : 8;
    const data = this.files.get(file.path) ?? new Uint8Array(0);
    let read = 0;
    for (let i = 0; i < count; i++) {
      const [to, room] = [this.view.getUint32(list + 8 * i, true), this.view.getUint32(list + 8 * i + 4, true)];
      const piece = data.subarray(file.at, file.at + room);
      this.bytes(to, piece.length).set(piece);
      file.at += piece.length;
      read += piece.length;
    }
    this.view.setUint32(at, read, true);
    return 0;
  }

  fd_write(fd, list, count, at) {
    const pieces = [];
    for (let i = 0; i < count; i++) {
      pieces.push(this.bytes(this.view.getUint32(list + 8 * i, true), this.view.getUint32(list + 8 * i + 4, true)).slice());
    }
    const length = pieces.reduce((sum, piece) => sum + piece.length, 0);
    if (fd === 1 || fd === 2) {
      this.line += pieces.map(piece => new TextDecoder().decode(piece)).join('');
      const lines = this.line.split('\n');
      this.line = lines.pop();
      lines.forEach(line => this.log(line));
    } else {
      const file = this.open.get(fd);
      if (!file?.path) return 8;
      let data = this.files.get(file.path) ?? new Uint8Array(0);
      if (file.append) file.at = data.length;
      if (file.at + length > data.length) {
        const longer = new Uint8Array(file.at + length);
        longer.set(data);
        data = longer;
      }
      for (const piece of pieces) {
        data.set(piece, file.at);
        file.at += piece.length;
      }
      this.files.set(file.path, data);
    }
    this.view.setUint32(at, length, true);
    return 0;
  }
}
