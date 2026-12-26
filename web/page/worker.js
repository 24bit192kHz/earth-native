// Unpacks what the page read, off its thread. The first message is the
// WebAssembly module (web/unpack); then { job, bytes, length } is answered
// with { job, bytes }, null if damaged.
'use strict';
let ready;
onmessage = async ({ data }) => {
  if (data.module) {
    const nothing = new Proxy({}, { get: () => () => 0 });
    ready = WebAssembly.instantiate(data.module, { wasi_snapshot_preview1: nothing, env: nothing }).then(made => made.exports);
    return;
  }
  let bytes = null;
  try {
    const unpacker = await ready;
    const from = unpacker.room(data.bytes.byteLength), to = unpacker.room(data.length);
    new Uint8Array(unpacker.memory.buffer).set(new Uint8Array(data.bytes), from);
    const got = unpacker.unpack(from, data.bytes.byteLength, to, data.length);
    if (got === data.length) bytes = unpacker.memory.buffer.slice(to, to + got);
    unpacker.drop_room(from, data.bytes.byteLength);
    unpacker.drop_room(to, data.length);
  } catch (error) {
    console.error('earth: unpacking failed:', error);
  }
  postMessage({ job: data.job, bytes }, bytes ? [bytes] : []);
};
