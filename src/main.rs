// Much of what follows the compositor has nothing to do on Windows.
#![cfg_attr(windows, allow(dead_code))]
// The web page (web/) starts the app itself and knows no command line.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

/// The log. The standard macro panics when stderr cannot be written (its reader
/// gone, the disk full), and a panic here ends the wallpaper: such a line is
/// dropped instead. (Tests keep the standard one, which captures their output.)
#[cfg(not(test))]
macro_rules! eprintln {
    ($($line:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($line)*);
    }};
}

mod asset_bundle;
mod artemis;
mod astronomy;
mod atmosphere;
mod body;
mod camera;
mod cloud_detail_tile;
mod cloud_look;
mod data_dir;
mod day_color;
mod debug_capture;
mod debug_scenes;
mod ephemeris;
mod events;
mod frame;
mod ground_today;
mod earthvt;
mod ipc;
mod landmarks;
mod orbit;
mod packed_file;
mod packs;
mod pck;
mod photometry;
mod places;
#[cfg_attr(target_family = "wasm", path = "sgp4_web.rs")]
mod sgp4;
mod sky;
mod solar_system;
mod star_catalog;
mod star_panorama;
mod unreal_cloud_vt;
mod unreal_profile;
mod vt_feedback;
#[allow(dead_code)]
mod vt_streamer;
#[cfg_attr(target_family = "wasm", path = "webgl.rs")]
mod vulkan;
mod wayland;
mod weather;

#[cfg(not(target_family = "wasm"))]
use std::io;
#[cfg(not(target_family = "wasm"))]
use std::time::Instant;
use std::{env, time::Duration};

#[cfg(not(target_family = "wasm"))]
use calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    EventLoop, Interest, Mode, PostAction,
};
#[cfg(unix)]
use calloop_wayland_source::WaylandSource;
#[cfg(unix)]
use wayland_client::Connection;

use crate::ipc::Request;
#[cfg(not(target_family = "wasm"))]
use crate::{vulkan::Renderer, wayland::NativeApp};

fn main() {
    if let Err(error) = run() {
        eprintln!("earth-native: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "start".to_owned());
    match command.as_str() {
        "start" => {
            let debug = parse_debug_flag(&mut args)?;
            println!("{}", ipc::start_daemon(debug)?);
            Ok(())
        }
        "stop" => {
            if args.next().is_some() {
                return usage();
            }
            println!("{}", ipc::request(Request::Stop)?);
            Ok(())
        }
        "restart" => {
            let debug = parse_debug_flag(&mut args)?;
            let _ = ipc::request(Request::Stop);
            for _ in 0..20 {
                if ipc::request(Request::Status).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            println!("{}", ipc::start_daemon(debug)?);
            Ok(())
        }
        "status" => {
            if args.next().is_some() {
                return usage();
            }
            println!("{}", ipc::request(Request::Status)?);
            Ok(())
        }
        "capture_frame" | "capture-frame" => {
            if args.next().is_some() {
                return usage();
            }
            println!("{}", ipc::capture_frame()?);
            Ok(())
        }
        "weather" => {
            if args.next().as_deref() != Some("reload") || args.next().is_some() { return usage(); }
            let response = ipc::request(Request::WeatherReload)?;
            if response.starts_with("error") { return Err(response.into()); }
            println!("{response}");
            Ok(())
        }
        "clouds" => {
            let look = args.next();
            if args.next().is_some() { return usage(); }
            let response = ipc::request(Request::Clouds { look })?;
            if response.starts_with("error") { return Err(response.into()); }
            println!("{response}");
            Ok(())
        }
        "camera" => {
            let rest = args.collect::<Vec<_>>();
            if rest.is_empty() {
                return Err("usage: earth-native camera {live|orbit|globe|next|aurora|zoom in|zoom out|reset|iss HEADING PITCH|auto FOV|pov LAT LON ALT_KM HEADING PITCH|auto [FOV]|moon [YAW PITCH MOON_RADII]|artemis [earth] [HEADING PITCH FOV]|YAW PITCH DISTANCE}".into());
            }
            let mut fields = rest.clone();
            // The field of view is optional on the command line.
            if fields[0] == "pov" && fields.len() == 6 {
                fields.push("78".to_owned());
            }
            if fields[0] == "iss" && fields.len() == 3 {
                fields.push("78".to_owned());
            }
            let request = Request::parse(&format!("camera {}", fields.join(" ")))?;
            let response = ipc::request(request)?;
            if response.starts_with("error") { return Err(response.into()); }
            println!("{response}");
            Ok(())
        }
        "validate-bundle" => {
            let path = args
                .next()
                .ok_or("usage: earth-native validate-bundle MANIFEST.json")?;
            if args.next().is_some() {
                return usage();
            }
            let bundle = asset_bundle::validate(path)
                .map_err(|error| format!("invalid asset bundle: {error}"))?;
            println!(
                "ok bundle={} artifacts={} channels={}",
                bundle.manifest_path.display(),
                bundle.artifact_count,
                bundle.channels.len()
            );
            Ok(())
        }
        "control" => {
            let monitor = match args.next() {
                Some(monitor) if args.next().is_none() => monitor,
                Some(_) => return usage(),
                None => ipc::selected_monitor()?,
            };
            println!("{}", ipc::request(Request::Control { monitor })?);
            Ok(())
        }
        "body" => {
            let name = args
                .next()
                .ok_or("usage: earth-native body {earth|moon|mercury|venus|mars|jupiter|saturn|uranus|neptune} [instant]")?;
            let instant = match args.next().as_deref() {
                None => false,
                Some("instant") => true,
                Some(_) => return usage(),
            };
            if args.next().is_some() {
                return usage();
            }
            if body::Body::parse(&name).is_none() {
                return Err("body must be earth, moon, mercury, venus, mars, jupiter, saturn, uranus, or neptune".into());
            }
            println!(
                "{}",
                ipc::request(Request::Body {
                    body: name.to_ascii_lowercase(),
                    instant,
                })?
            );
            Ok(())
        }
        "celestial" => {
            let subcommand = args
                .next()
                .ok_or("usage: earth-native celestial {show|freeze|sun|moon|live}")?;
            let request = match subcommand.as_str() {
                "show" if args.next().is_none() => Request::CelestialShow,
                "freeze" if args.next().is_none() => Request::CelestialFreeze,
                "live" if args.next().is_none() => Request::CelestialLive,
                "sun" => Request::CelestialSun {
                    yaw: args
                        .next()
                        .ok_or("usage: earth-native celestial sun YAW PITCH")?,
                    pitch: args
                        .next()
                        .ok_or("usage: earth-native celestial sun YAW PITCH")?,
                },
                "moon" => Request::CelestialMoon {
                    yaw: args
                        .next()
                        .ok_or("usage: earth-native celestial moon YAW PITCH")?,
                    pitch: args
                        .next()
                        .ok_or("usage: earth-native celestial moon YAW PITCH")?,
                },
                _ => return usage(),
            };
            if args.next().is_some() {
                return usage();
            }
            println!("{}", ipc::request(request)?);
            Ok(())
        }
        "time" => {
            let subcommand = args
                .next()
                .ok_or("usage: earth-native time {show|unix SECONDS|live}")?;
            let request = match subcommand.as_str() {
                "show" if args.next().is_none() => Request::TimeShow,
                "unix" => Request::TimeUnix {
                    seconds: args
                        .next()
                        .ok_or("usage: earth-native time unix SECONDS")?
                        .parse::<i64>()
                        .map_err(|_| "Unix seconds must be an i64")?,
                },
                "live" if args.next().is_none() => Request::TimeLive,
                _ => return usage(),
            };
            if args.next().is_some() {
                return usage();
            }
            println!("{}", ipc::request(request)?);
            Ok(())
        }
        "data" => packs::run(args.collect()),
        "serve" => {
            let debug = parse_debug_flag(&mut args)?;
            serve(debug)
        }
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Ok(())
        }
        "version" | "--version" | "-V" => {
            println!("earth-native {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => usage(),
    }
}

const HELP: &str = "\
earth-native: the live Earth, and every other world, as the desktop background

  start | stop | restart       the wallpaper itself
  status                       what is shown, frame rate, age of the data
  control [MONITOR]            take a monitor: drag, scroll, W/A/S/D, C, Esc to leave
  body NAME [instant]          fly to a planet, moon, dwarf planet or the Sun
  camera live                  the ISS window at the Earth, from any world
  camera orbit | globe | next  low over the world shown, all of it, or the other one
  camera aurora | moon | artemis | reset | zoom in | zoom out
  camera iss HEADING PITCH|auto [FOV]
  camera pov LAT LON ALT_KM HEADING PITCH|auto [FOV]
  camera YAW PITCH DISTANCE
  clouds [live | max | toggle] today's clouds, or the maximum-realism look
  time live | show | unix SECONDS
  data [get | check | remove] [SET...]   the texture sets: base, earth, planets
  capture_frame                a picture of every monitor, as shown
  --version, --help

For scripts: start --debug, serve [--debug], weather reload,
celestial show|freeze|live|sun YAW PITCH|moon YAW PITCH, validate-bundle FILE";

fn usage() -> Result<(), Box<dyn std::error::Error>> {
    Err("no such command; earth-native --help lists them".into())
}

fn parse_debug_flag(
    args: &mut impl Iterator<Item = String>,
) -> Result<bool, Box<dyn std::error::Error>> {
    match args.next() {
        None => Ok(false),
        Some(flag) if flag == "--debug" && args.next().is_none() => Ok(true),
        Some(_) => usage().map(|_| false),
    }
}

/// Which display server hosts the background.
#[cfg(unix)]
enum Backend {
    Wayland,
    X11,
}

#[cfg(unix)]
impl Backend {
    /// `EARTH_NATIVE_BACKEND=wayland|x11` forces one; otherwise Wayland when
    /// a Wayland display is available, then Xorg.
    fn from_environment() -> Result<Self, Box<dyn std::error::Error>> {
        match env::var("EARTH_NATIVE_BACKEND").ok().as_deref() {
            Some("wayland") => return Ok(Self::Wayland),
            Some("x11") | Some("xorg") => return Ok(Self::X11),
            Some(other) if !other.is_empty() => {
                return Err(format!("EARTH_NATIVE_BACKEND must be wayland or x11, not {other}").into())
            }
            _ => {}
        }
        if env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("WAYLAND_SOCKET").is_some() {
            Ok(Self::Wayland)
        } else if env::var_os("DISPLAY").is_some() {
            Ok(Self::X11)
        } else {
            Err("no display: set WAYLAND_DISPLAY (Wayland) or DISPLAY (Xorg)".into())
        }
    }
}

/// The page draws (wayland/web.rs): there is nothing to serve.
#[cfg(target_family = "wasm")]
fn serve(_: bool) -> Result<(), Box<dyn std::error::Error>> {
    Err("not on the web".into())
}

#[cfg(not(target_family = "wasm"))]
fn serve(debug_screenshots: bool) -> Result<(), Box<dyn std::error::Error>> {
    // Before the slow start: a second instance fails here at once.
    let _instance = ipc::lock_instance()?;
    match data_dir::configure_environment() {
        Some(textures) => eprintln!("earth-native: textures={}", textures.display()),
        None if env::var_os("EARTH_NATIVE_NASA_DATA").is_none() => eprintln!(
            "earth-native: no textures yet: fetch them with `earth-native data get` (or `data get base` for the small set); using procedural fallback"
        ),
        None => {}
    }
    let (quality, bundle) = asset_bundle::configure_environment()
        .map_err(|error| format!("asset configuration: {error}"))?;
    eprintln!(
        "earth-native: quality={} bundle={}",
        quality.name(),
        bundle
            .as_ref()
            .map(|b| b.manifest_path.display().to_string())
            .unwrap_or_else(|| "none".into())
    );
    let renderer = Renderer::new(debug_screenshots, quality, bundle)?;
    let mut event_loop: EventLoop<NativeApp> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();
    #[cfg(windows)]
    let mut app = {
        let mut app = NativeApp::new(renderer, debug_screenshots)?;
        wayland::win32::attach(&mut app, &loop_handle)?;
        app
    };
    #[cfg(unix)]
    let mut app = match Backend::from_environment()? {
        Backend::Wayland => {
            let connection = Connection::connect_to_env()?;
            let mut queue = connection.new_event_queue();
            let queue_handle = queue.handle();
            let display = connection.display();
            let mut app = NativeApp::new_wayland(display.clone(), queue_handle.clone(), renderer, debug_screenshots)?;
            display.get_registry(&queue_handle, ());
            queue.roundtrip(&mut app)?;
            WaylandSource::new(connection, queue).insert(loop_handle.clone())?;
            eprintln!("earth-native: backend=wayland (wlr-layer-shell background)");
            app
        }
        Backend::X11 => {
            let mut app = NativeApp::new(renderer, debug_screenshots)?;
            wayland::x11::attach(&mut app, &loop_handle)?;
            eprintln!("earth-native: backend=x11 (EWMH desktop windows)");
            app
        }
    };

    let (listener, socket) = ipc::bind_listener()?;
    let socket = std::rc::Rc::new(socket);
    let sub_handle = loop_handle.clone();
    loop_handle.insert_source(
        // (Windows knows no edges, and the loop below empties the queue.)
        Generic::new(listener, Interest::READ, if cfg!(windows) { Mode::Level } else { Mode::Edge }),
        move |_, listener, app| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        // A JSON `subscribe` keeps its connection: the panel
                        // reads the state stream and sends commands on it.
                        let response = match ipc::read_request(&stream) {
                            Ok(ipc::Request::Json(line)) => match serde_json::from_str::<serde_json::Value>(&line) {
                                Ok(request) if request["cmd"] == "subscribe" => {
                                    let was_empty = !app.has_subscribers();
                                    app.add_subscriber(stream, request["hz"].as_f64().unwrap_or(10.0));
                                    if was_empty {
                                        let _ = sub_handle.insert_source(Timer::from_duration(Duration::from_millis(10)), |_, _, app| {
                                            match app.service_subscribers() {
                                                Some(delay) => TimeoutAction::ToDuration(delay),
                                                None => TimeoutAction::Drop,
                                            }
                                        });
                                    }
                                    continue;
                                }
                                Ok(request) => app.handle_json(&request).to_string(),
                                Err(error) => serde_json::json!({"ok": false, "error": format!("bad JSON: {error}")}).to_string(),
                            },
                            Ok(request) => app.handle_socket_request(request),
                            Err(error) => format!("error {error}"),
                        };
                        ipc::reply(stream, &response);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    // Returning an error would end the daemon. A client that
                    // hung up first only loses its own connection; on resource
                    // limits (EMFILE...) stop here: edge triggering retries
                    // with the next client instead of spinning on the backlog.
                    Err(error) => {
                        eprintln!("earth-native: IPC accept failed: {error}");
                        #[cfg(unix)]
                        if matches!(error.raw_os_error(), Some(libc::ECONNABORTED | libc::EPROTO)) {
                            continue;
                        }
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        },
    )?;
    let render = |app: &mut NativeApp, socket: &ipc::BoundSocket| {
        if let Err(error) = app.render_frame() {
            if let Some(result) = vulkan::unrecoverable_render_error(error.as_ref()) {
                // Nothing in process can render again: exit non-zero so
                // systemd (Restart=on-failure) or autostart restarts us
                // instead of leaving a frozen background.
                eprintln!("earth-native: fatal render failure ({result:?}): {error}; exiting for a restart");
                socket.remove();
                std::process::exit(1);
            }
            eprintln!("earth-native: render failure: {error}");
        }
    };
    // Which parts of each output windows cover (wayland/visibility.rs): the
    // compositor's window list about once a second, the probes in between.
    loop_handle.insert_source(Timer::immediate(), |_, _, app| {
        TimeoutAction::ToDuration(app.visibility_tick())
    })?;
    // And at once when Hyprland says a workspace, a window or a fullscreen
    // state changed: a wallpaper coming into view must not sit on an old
    // frame until the next poll.
    let (compositor_changed, compositor_events) = calloop::channel::channel::<()>();
    if wayland::watch_compositor_events(move || compositor_changed.send(()).is_ok()) {
        loop_handle.insert_source(compositor_events, |event, _, app| {
            if let calloop::channel::Event::Msg(()) = event {
                app.compositor_changed();
            }
        })?;
    }

    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut due = Instant::now();
        while !app.stopping() {
            event_loop.dispatch(Some(due.saturating_duration_since(Instant::now())), &mut app)?;
            #[cfg(windows)]
            app.win32_dispatch();
            // A window that just uncovered the wallpaper wants a current
            // frame at once, and what else happened may want the next one
            // sooner than was planned before it.
            let woken = app.take_render_wake();
            let now = Instant::now();
            due = due.min(now + app.next_frame_interval());
            if woken || now >= due {
                #[cfg(unix)]
                app.x11_dispatch_events();
                render(&mut app, &socket);
                due = Instant::now() + app.next_frame_interval();
            }
        }
        Ok(())
    })();
    // Unlink first: tearing the renderer down can be slow, and `restart`
    // waits for the socket to stop answering.
    socket.remove();
    app.shutdown_renderer();
    result
}
