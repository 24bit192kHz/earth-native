// Reads the wallpaper's own files, and unpacks them in workers. (Pages opened
// from a folder may not `fetch` their files, nor start a worker from one.)
'use strict';

function readFile(path, kind = 'arraybuffer') {
  return new Promise((resolve, reject) => {
    const request = new XMLHttpRequest();
    request.open('GET', path);
    request.responseType = kind;
    request.onload = () => {
      if (request.response !== null && (request.status === 0 || request.status === 200)) resolve(request.response);
      else reject(new Error(`${path}: ${request.status}`));
    };
    request.onerror = () => reject(new Error(`${path} cannot be read`));
    request.send();
  });
}

class Unpacker {
  static async start(count) {
    const [source, code] = await Promise.all([readFile('page/worker.js', 'text'), readFile('page/unpack.wasm')]);
    const module = await WebAssembly.compile(code);
    const url = URL.createObjectURL(new Blob([source], { type: 'text/javascript' }));
    return new Unpacker(Array.from({ length: count }, () => {
      const worker = new Worker(url);
      worker.postMessage({ module });
      return worker;
    }));
  }

  constructor(workers) {
    this.waiting = new Map();
    this.job = 0;
    this.workers = workers;
    for (const worker of workers) {
      worker.onmessage = ({ data }) => {
        const { resolve, reject } = this.waiting.get(data.job);
        this.waiting.delete(data.job);
        if (data.bytes) resolve(data.bytes);
        else reject(new Error('a damaged file'));
      };
    }
  }

  /** Unpacks `bytes` (an ArrayBuffer, taken over) to `length` bytes. */
  unpack(bytes, length) {
    const job = ++this.job;
    return new Promise((resolve, reject) => {
      this.waiting.set(job, { resolve, reject });
      this.workers[job % this.workers.length].postMessage({ job, bytes, length }, [bytes]);
    });
  }

  stop() {
    this.workers.forEach(worker => worker.terminate());
  }
}
