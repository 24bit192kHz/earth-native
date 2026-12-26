# The web version

The max look and every world as a page: `index.html` in a folder of its own, for
[Wallpaper Engine](https://store.steampowered.com/app/431960) on Windows. It is the desktop program, not a copy of it. The
app and its per-frame maths are the same Rust code, compiled to WebAssembly; the pictures come from the same GLSL,
translated for WebGL 2; the maps are the public texture set. It is interactive and drawn live. The
clouds are the public cloud map, and snow and sea ice are the last year's, by half month.

## What is where

| | |
| --- | --- |
| `Cargo.toml`, `build.rs`, `ash/` | the crate of `earth.wasm`: `../src/main.rs` with the few Vulkan types it names |
| `../src/webgl.rs`, `../src/webgl/` | the renderer, in place of `../src/vulkan.rs` |
| `../src/wayland/web.rs` | what the page calls |
| `page/main.js` | the canvas, the display's refreshes, pauses, a lost GPU |
| `page/gl.js`, `page/maps.js` | the WebGL objects; the maps, read as they are needed |
| `page/wasi.js`, `page/files.js`, `page/worker.js`, `unpack/` | the few system calls the app makes; reading and unpacking files |
| `page/settings.js`, `page/panel.js` | Wallpaper Engine's settings and the pointer; the controls on the picture |
| `page/clock.js`, `page/words.js` | the clock over the picture: time, two calendars, weather, warnings, prayer times; its languages |
| `page/prayer.js`, `page/weather.js`, `page/cities.js` | prayer times and the Hijri date; the weather and the places it is of (`cities.py` makes the list) |
| `fonts/`, `font.py` | the clock's two pixel fonts and what draws them |
| `test/` | tests of the clock: `node --test web/test/` |
| `shaders.py` | GLSL to WebGL 2 (the `WEB` parts of `../shaders`) |
| `workshop.json`, `arabic.json`, `preview.gif` | the texts, settings (and their Arabic) and picture of the Workshop item |

## Building it

    tools/web-build OUT                       # index.html and page/
    tools/web-pack DATA OUT --app OUT/page/earth.wasm     # data/, once

`DATA` is a data directory with the public maps (`earth-native data`). The tools name what they need at their top. The
folder is about 960 MB; Wallpaper Engine takes less than 1024.

To look at it, open `OUT/index.html` in a Chromium started with `--allow-file-access-from-files`, or serve the folder.

## What it fetches

The space station's orbit once a day (CelesTrak). The weather of the chosen city: in Saudi Arabia from the National Center
for Meteorology (the city's page once an hour, its warnings every 20 minutes; its hourly report if the page fails), elsewhere
from Open-Meteo every 30 minutes, which also finds a city by its name. Each can be switched off; without a network the
clock and the prayer times stay.

The Center answers 500 to a headless Chromium, so try it in a browser with a window, or in Wallpaper Engine.

## Publishing it

Only Wallpaper Engine's own editor may upload a wallpaper. Steam bans accounts that use anything else, so there is no
script for it here.

1. Copy `index.html`, `page/`, `data/`, `CREDITS.txt` and `LICENSE.txt` to a folder that holds nothing else.
2. Wallpaper Editor, then drag `index.html` onto Create Wallpaper. This makes `projects/myprojects/<name>/project.json`.
3. Close the editor and run `tools/web-project` on that `project.json`: title, description, genre, rating, settings.
4. Open the project again, look at it with File > Apply Wallpaper, then Workshop > Share Wallpaper on Workshop, with
   `preview.gif` as the preview.

For an update, copy the new files over the project's, and never rename a setting: people's choices are kept by its key.
