# Control protocol

The running renderer is driven through a Unix socket: by the control panel
(`tools/earth-control`), by `earth-native <command>` and by any script. This
is the JSON side of it, written from `src/wayland/control.rs`. A test there
(`every_json_command_is_in_the_protocol_reference`) fails when the
dispatcher has a command this file has no section for.

## Transport

- Socket: `$XDG_RUNTIME_DIR/earth-native.sock`. Without `XDG_RUNTIME_DIR` a
  private directory under `/tmp` is used (`src/ipc/unix.rs` `runtime_dir`).
- On Windows it is a TCP port of this computer alone (`127.0.0.1`). The file
  `%LOCALAPPDATA%\earth-native\earth-native.sock` holds its number and a
  secret, `PORT SECRET`; a connection sends the secret and a newline before
  its first request, so only programs that can read your files are served
  (`src/ipc/windows.rs`).
- One request per line, one reply line per request. A line that starts with
  `{` is JSON; anything else is the text protocol of `earth-native <command>`
  (`src/ipc.rs`).
- A connection carries one request and is closed after the reply, except a
  `subscribe` connection, which stays open (see `subscribe`).
- Every request is an object with `"cmd"`. An optional `"id"` (any JSON
  value) is echoed in the reply.
- Angles are degrees, latitudes north, longitudes east, times Unix seconds.

```sh
python3 -c 'import socket, sys, os
s = socket.socket(socket.AF_UNIX); s.connect(os.environ["XDG_RUNTIME_DIR"] + "/earth-native.sock")
s.sendall(b"{\"cmd\": \"state\", \"id\": 1}\n"); print(s.makefile().readline())'
```

## Replies

Every reply is an object with `"ok": true` or `"ok": false`, and `"id"`
(`null` when the request had none). A failure has `"error"`, a sentence.
Errors every command can return:

- `unknown cmd "<name>"`
- `bad JSON: <parser message>` (a line that starts with `{` and does not parse)

On a `subscribe` connection replies also carry `"type": "reply"`, to tell
them from the pushed state lines (`"type": "state"`).

## Commands

### `state`

The whole state, once.

No request fields. Reply: `state`, the object described under
"The state object".

### `text`

Runs one line of the text protocol (everything `earth-native <command>`
can send: `status`, `camera ...`, `body ...`, `time ...`).

| Field | Type | |
|---|---|---|
| `line` | string | required |

Reply: `text`, the text protocol's answer; `ok` is false when that answer
starts with `error`. Errors: `text needs line`, or the text parser's message
for a line it does not understand.

### `time`

Sets the scene's clock. The fields are applied in this order: `mode`,
`rate`, `at`, `step`. A change of more than 600 s re-meters the exposure
at once (a cut) instead of easing it.

| Field | Type | |
|---|---|---|
| `mode` | `"live"`, `"pause"` or `"play"` | optional. `live`: the wall clock. `pause`: rate 0. `play`: the last rate, or 1 if it was 0 |
| `rate` | number | optional. Scene seconds per wall second, clamped to ±86 400. 0 pauses; 1 within a second of the wall clock is live again |
| `at` | number | optional. Jump to this Unix time, keeping the rate (live time then runs at 1x from there) |
| `step` | number | optional. Jump by this many seconds |

Reply: `time`, `{"mode": "live"|"paused"|"running", "rate": number}` (the
rate reads 1 while live).

Errors: `rate must be a finite number` (also for `at`, `step`),
`unknown time mode "<mode>"`.

### `clouds`

Queries or switches the Earth realism mode between synced real-time satellite
clouds (`live`) and standalone IncredibleEarth80K max-realism clouds, lighting,
and volumetric aurora (`unreal`, requiring no live weather sync). Persisted to
`<data directory>/cloud-look` (`EARTH_NATIVE_CLOUD_LOOK_FILE` overrides;
`EARTH_NATIVE_CLOUD_LOOK` overrides at startup).

| Field | Type | |
|---|---|---|
| `look` | `"live"`, `"unreal"`, `"max"`, `"max-realism"`, or `"toggle"` | optional; omit to query the current look |

Reply: `look` (`"live"` or `"unreal"`). Errors: `look must be a string (...)`,
`unknown cloud look "<look>"`,
`the max-realism look needs <dir>/unreal: earth-native data get earth`.

### `goto`

Flies the camera to a place, on any world. On a globe view, without
`alt_km` and `pitch`, the globe turns to it instead.

| Field | Type | |
|---|---|---|
| `place` | string | a name to look up; the best match is used, one on `body` first. Else `lat` and `lon` are required |
| `lat`, `lon` | number | the place; `lat` in [-90, 90], planetocentric except on the Earth |
| `body` | string | the world it is on. Default: the one the view is of |
| `alt_km` | number | camera altitude. Default 420; for a named place its own viewing altitude clamped to 250-20 000. Clamped to 150-40 000. (On another world the four numbers are scaled by its radius over the Earth's; `alt_km` itself is always real km) |
| `pitch` | number | degrees below the horizontal, clamped to 5-89. Default 50, or 85 above 2 500 km (named place: 45, or 80) |
| `heading` | number | compass heading of the view. Default 0 |
| `fov` | number | field of view, clamped to 8-120. Default: the current one (named place: 40, or 60 above 2 500 km) |
| `camera_at` | bool | `lat`/`lon` only. true: the camera itself goes to `lat`, `lon` and the angles are taken as given. Default false: the camera stands back so the place is at the view's centre |
| `distance_re` | number | globe view only: the camera's distance in Earth radii |
| `fly_s` | number | seconds the flight takes. Default 2.4 |

Reply: `view` (`"pov"` or `"globe"`), `body`, `to` (the camera's target: `lat`,
`lon`, and for `pov` also `alt_km`, `heading`, `pitch`, `fov`), and `place`
(the matched name) when a name was given.

Errors: `no place matches "<name>"`, `goto needs lat and lon, or place`,
`lat must be in [-90, 90]`, `no body is called "<name>"`.

### `look_at`

Switches to the globe of a world and turns it (over 1.6 s) so a point faces
the camera; from another world, flies there.

| Field | Type | |
|---|---|---|
| `lat`, `lon` | number | required |
| `body` | string | the world. Default: the one the view is of |
| `distance_re` | number | optional: the camera's distance from the centre in radii of the world (default: unchanged) |

Reply: `ok` only. Error: `look_at needs lat and lon`.

### `places`

The best-known places of a world, to choose from.

| Field | Type | |
|---|---|---|
| `body` | string | the world. Default: the one the view is of |
| `limit` | number | most results, 1-100. Default 12 |

Reply: `body`, `display`, and `results`, a list of places as `search` returns them
(empty for the Earth, whose places are too many to choose from).

### `search`

Finds places and bodies of the solar system by name: the Earth's, and those
of the other worlds (the IAU's names, the landing sites, the giants' storms
and belts).

| Field | Type | |
|---|---|---|
| `q` | string | the text typed so far. Default `""` |
| `limit` | number | most results of each kind, 1-50. Default 8 |
| `body` | string | the world whose places come first. Default: the one the view is of |

Reply: `results`, a list of places (`name`, `kind`, `body`, `on` (the body's
name as shown), `lat`, `lon`, `pop`, `cc`, `country`, `admin1` (these four
empty off the Earth), `view_alt_km`, `score`, `sun_elev` (the Sun's height
there now; `null` on the Earth)), best first; `bodies`, a
list of `name`, `display`, `kind`, `radius_km`.

Error: `no gazetteer installed (pipeline gazetteer.py)`, only when no body
matches either.

### `pick`

What is under a point of the controlled (else the focus) monitor.

| Field | Type | |
|---|---|---|
| `x`, `y` | number | logical pixels from the monitor's top left. Default: the view's centre |

Reply: `here`, as in the state object, or `null` over empty sky.
Error: `no output`.

### `events`

Lists sky events.

| Field | Type | |
|---|---|---|
| `kinds` | list of strings | which to list. Default all of `solar_eclipse`, `lunar_eclipse`, `moon_phase`, `season`, `transit`, `iss_sunrise`, `iss_sunset` |
| `from` | number | Unix time to search from. Default: the scene's time |
| `to` | number | optional: list everything up to this time (then `count` is not used) |
| `count` | number | how many, 1-200. Default 12 |

Reply: `events`, sorted by time. Each event (`src/events.rs`
`Event::to_value`) has `kind`, `unix` (the peak), `title`, `detail`,
`subtype`, and `lat`, `lon`, `start`, `end`, which are `null` where the event
has none. The two ISS kinds cover the next orbit and a half only.

### `watch`

Jumps the clock to shortly before an event and runs it fast.

| Field | Type | |
|---|---|---|
| `event` | object | required: an event as `events` returns it. `unix` is required in it |

By the event's `kind`:

- `solar_eclipse`: an hour before `unix`, at 120x. With `lat` and `lon` the
  view becomes the globe, turned to that point at 3.2 Earth radii.
- `lunar_eclipse`: 600 s before `start` (default `unix` - 5 400), at 60x.
- anything else: 300 s before `unix`, at 10x.

Reply: `time`, as for `time`. Errors: `watch needs event`,
`event needs unix`.

### `bookmark`

Saved views, kept in `<data directory>/bookmarks.json`
(`EARTH_NATIVE_BOOKMARKS` names another file).

| Field | Type | |
|---|---|---|
| `op` | `"list"`, `"save"`, `"load"` or `"delete"` | default `"list"` |
| `slot` | whole number 1-99 | which bookmark |

- `list`: reply `bookmarks`, the list.
- `save`: stores the current view. `name` (string, default `"Bookmark"`),
  `slot` (default: the first free one of 1-9, else 9), `with_time` (bool,
  default false: the bookmark does not bring its time back). Reply
  `bookmark`, the stored entry: `slot`, `name`, `view`, `lat`, `lon`,
  `alt_km`, `heading`, `pitch`, `fov`, `time` (`null` without `with_time`).
- `load`: flies to the bookmark in `slot`, or without a slot to the one
  called `name`; sets the clock when it has a `time`. `fly_s` (number,
  default 2.4). Reply `bookmark`.
- `delete`: removes `slot`.

Errors: `slot must be a whole number 1-99`, `no such bookmark`,
`delete needs a slot`, `unknown bookmark op "<op>"`,
`could not save bookmarks: <reason>`, `cannot read <path>: <reason>`,
`<path> is not a JSON list; fix or remove it`.

### `control`

Takes or releases interactive control of a monitor (the wallpaper there
then answers the mouse and the keyboard).

| Field | Type | |
|---|---|---|
| `on` | bool | optional. true: control `monitor`; false: release; absent: toggle |
| `monitor` | string | output name. Default: the controlled one, else the focus monitor |

Reply: `text`, the text protocol's answer, when something changed (`ok` is
false when it starts with `error`); `ok` alone when the state already was
as asked.

### `subscribe`

Keeps the connection open and streams the state. It must be the first line
of its own connection (sent later it fails with
`subscribe must be the first line of its own connection`).

| Field | Type | |
|---|---|---|
| `hz` | number | state lines per second, clamped to 0.5-20. Default 10 |

There is no reply line: the state object is written at once, then again
every 1 / `hz` seconds. A reader that falls behind gets fewer lines, never a
torn one. Any other command may be sent on the same connection; its reply
arrives between state lines, with `"type": "reply"`. A connection that sends
more than 64 KiB without a newline is closed.

## The state object

`"type": "state"` and:

| Key | Content |
|---|---|
| `unix` | the scene's time |
| `utc` | the same as text |
| `time` | `mode` (`live`, `paused`, `running`), `rate` |
| `control` | the controlled monitor's name, or `"none"` |
| `view` | `iss`, `orbit` (a low orbit of another world, as the ISS has at the Earth), `globe`, `pov`, `artemis`, `fixed` (a fixed ISS camera) or `debug` |
| `body` | the world the view is of |
| `world` | that world: `name`, `display`, `parent` (the planet it circles, or `null`), `family` (the planet and its known moons, itself among them, for a menu; empty for a world alone), `orbit` (in the `orbit` view: `height_km`, `speed_km_s`, `minutes` for a turn) |
| `moving` | the world a flight is going to, or `null` |
| `camera` | `lat`, `lon`, `alt_km`, `heading`, `pitch` (degrees below the horizontal), `fov`, `distance_re`; `null` before the first frame |
| `iss` | `lat`, `lon`, `alt_km`, `speed_km_s`, `sunlit`, `next_sunrise`, `next_sunset` (Unix times or `null`); `null` without orbit data |
| `sun` | `lat`, `lon` of the point under the Sun |
| `moon` | `illumination` (0-1), `phase` (a name such as `"waxing gibbous"`) |
| `here` | what is at the view's centre; when that is sky, the place under the camera, with `under_camera: true` (below) |
| `next_event` | the next solar or lunar eclipse, as an `events` entry, or `null` |
| `data` | `clouds` (`live`, `today`, `typical`, `unreal` or `static`), `cloud_look` (`live` or `unreal`), `clouds_unix`, `gfs_unix`, `aurora_unix` (`null` without the weather feed) |
| `perf` | `fps` (changes a second seen on the busiest monitor), `gpu_ms`, `exposure_ev` |
| `panel_remap` | a count that rises when the renderer finds the control panel's layer stranded invisible by Hyprland; the panel maps its surface afresh when it changes |

`here` on Earth: `lat`, `lon`, `place` and `place_km` (the named place and
its distance), `near` and `near_km`, `region`, `kind` (`land`, or `sea` for any
water), `country` (its code), `local_time` (`HH:MM`), `utc_offset_h`,
`sun_elev` (the Sun's height there) and `cloud` (`cover`, `top_km`,
`thickness`, `ice`, or `null`), and `under_camera` (`true`, present only
when the view's centre is sky and the place is the one under the camera).
On another world: `body`, `display`, `place`, `kind`, `description`, `lat`,
`lon`, `shadow_of` (the planet a moon is in the shadow of, or `null`),
`sun_elev`, `sun_lat`, `sun_lon` (where the Sun is overhead), `sun_drift_deg_h`
(how fast that place moves east), `sun_au`, `earth_au`, `sunlight` (over the
Earth's), `light_hours`, `radius_km` and `feature`, the named place at the
view's centre (`name`, `kind`, `away_km`, `inside`), when there is one.
