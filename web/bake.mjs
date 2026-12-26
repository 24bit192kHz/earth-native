// Lets the app work out, once and for all, the tables a page would otherwise
// make at every start (src/wayland/web.rs `bake`):
//
//     node web/bake.mjs earth.wasm CLOUDS.bc4 NDVI-MONTHLY.u8 OUT_DIR
import { readFileSync, writeFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const [wasm, clouds, months, out] = process.argv.slice(2);
const Wasi = vm.runInThisContext(`${readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'page/wasi.js'), 'utf8')};Wasi`);
const files = new Map([['/bake/clouds.bc4', new Uint8Array(readFileSync(clouds))], ['/bake/ndvi-monthly.u8', new Uint8Array(readFileSync(months))]]);
const wasi = new Wasi(files, {});
const nothing = new Proxy({}, { get: () => () => 0 });
const module = await WebAssembly.compile(readFileSync(wasm));
const page = Object.fromEntries(WebAssembly.Module.imports(module).filter(entry => entry.module === 'page').map(entry => [entry.name, nothing[entry.name]]));
const { exports: app } = await WebAssembly.instantiate(module, { page, wasi_snapshot_preview1: wasi.imports });
wasi.memory = app.memory;
app._initialize();
if (!app.bake()) process.exit(1);
for (const name of ['sky.rgba16f', 'cloud-detail.rgba', 'seasons.u8']) writeFileSync(join(out, basename(name)), files.get(`/bake/${name}`));
