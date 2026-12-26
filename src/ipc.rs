use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

pub const SOCKET_NAME: &str = "earth-native.sock";
const LOCK_NAME: &str = "earth-native.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// A JSON request line (the control surface; wayland/control.rs).
    Json(String),
    Status,
    CaptureFrame,
    WeatherReload,
    /// Query or switch Earth realism mode (`live`, `unreal`/`max`, `toggle`).
    Clouds { look: Option<String> },
    Camera { yaw: String, pitch: String, distance: String },
    CameraLive,
    /// The far globe view centred under the ISS.
    CameraGlobe,
    /// Switch between the ISS window view and the globe view.
    CameraNext,
    /// Zoom in (positive) or out by lens/orbit steps.
    CameraZoom { steps: i32 },
    /// Look straight ahead again with the default lens.
    CameraReset,
    /// Face the strongest aurora in the dark right now, from ISS altitude.
    CameraAurora,
    /// Onboard view: heading from the flight direction, pitch below the
    /// horizontal ("auto" frames the horizon), horizontal field of view.
    CameraIss { heading: String, pitch: String, fov: String },
    /// Fixed onboard-style view over a point: latitude, longitude, altitude
    /// km, heading from north, pitch ("auto" allowed), field of view.
    CameraPov { latitude: String, longitude: String, altitude: String, heading: String, pitch: String, fov: String },
    /// Orbit the Moon: none for the Artemis II closest-approach view, or
    /// yaw and pitch (degrees, yaw 0 on the far side facing the Earth) and
    /// the distance from its centre in lunar radii.
    CameraMoon { pose: Option<[String; 3]> },
    /// Aboard Orion on Artemis II's flown path, looking at the Moon (or,
    /// `earth`, at the Earth): optionally heading and pitch from it and the
    /// horizontal field of view.
    CameraArtemis { earth: bool, look: Option<[String; 3]> },
    Stop,
    Control { monitor: String },
    /// Switch body: fly there (`instant`: at once, for scripts and tests).
    Body { body: String, instant: bool },
    CelestialShow,
    CelestialFreeze,
    CelestialSun { yaw: String, pitch: String },
    CelestialMoon { yaw: String, pitch: String },
    CelestialLive,
    TimeShow,
    TimeUnix { seconds: i64 },
    TimeLive,
}

impl Request {
    pub fn encode(&self) -> String {
        match self {
            Self::Json(line) => format!("{line}\n"),
            Self::Status => "status\n".to_owned(),
            Self::CaptureFrame => "capture_frame\n".to_owned(),
            Self::WeatherReload => "weather reload\n".to_owned(),
            Self::Clouds { look: None } => "clouds\n".to_owned(),
            Self::Clouds { look: Some(look) } => format!("clouds {look}\n"),
            Self::Camera { yaw, pitch, distance } => format!("camera {yaw} {pitch} {distance}\n"),
            Self::CameraLive => "camera live\n".to_owned(),
            Self::CameraGlobe => "camera globe\n".to_owned(),
            Self::CameraNext => "camera next\n".to_owned(),
            Self::CameraZoom { steps } => format!("camera zoom {}\n", if *steps > 0 { "in" } else { "out" }),
            Self::CameraReset => "camera reset\n".to_owned(),
            Self::CameraAurora => "camera aurora\n".to_owned(),
            Self::CameraIss { heading, pitch, fov } => format!("camera iss {heading} {pitch} {fov}\n"),
            Self::CameraPov { latitude, longitude, altitude, heading, pitch, fov } =>
                format!("camera pov {latitude} {longitude} {altitude} {heading} {pitch} {fov}\n"),
            Self::CameraMoon { pose: None } => "camera moon\n".to_owned(),
            Self::CameraMoon { pose: Some([yaw, pitch, distance]) } => format!("camera moon {yaw} {pitch} {distance}\n"),
            Self::CameraArtemis { earth, look } => format!("camera artemis{}{}\n", if *earth { " earth" } else { "" },
                look.as_ref().map_or_else(String::new, |[heading, pitch, fov]| format!(" {heading} {pitch} {fov}"))),
            Self::Stop => "stop\n".to_owned(),
            Self::Control { monitor } => format!("control {monitor}\n"),
            Self::Body { body, instant } => format!("body {body}{}\n", if *instant { " instant" } else { "" }),
            Self::CelestialShow => "celestial show\n".to_owned(),
            Self::CelestialFreeze => "celestial freeze\n".to_owned(),
            Self::CelestialSun { yaw, pitch } => format!("celestial sun {yaw} {pitch}\n"),
            Self::CelestialMoon { yaw, pitch } => format!("celestial moon {yaw} {pitch}\n"),
            Self::CelestialLive => "celestial live\n".to_owned(),
            Self::TimeShow => "time show\n".to_owned(),
            Self::TimeUnix { seconds } => format!("time unix {seconds}\n"),
            Self::TimeLive => "time live\n".to_owned(),
        }
    }

    pub fn parse(line: &str) -> Result<Self, &'static str> {
        if line.trim_start().starts_with('{') {
            return Ok(Self::Json(line.trim().to_owned()));
        }
        let fields = line.split_whitespace().collect::<Vec<_>>();
        match fields.as_slice() {
            ["status"] => Ok(Self::Status),
            ["capture_frame"] => Ok(Self::CaptureFrame),
            ["weather", "reload"] => Ok(Self::WeatherReload),
            ["clouds"] => Ok(Self::Clouds { look: None }),
            ["clouds", look] if !look.is_empty() => Ok(Self::Clouds { look: Some((*look).to_owned()) }),
            ["camera", "live"] => Ok(Self::CameraLive),
            ["camera", "globe"] => Ok(Self::CameraGlobe),
            ["camera", "next"] => Ok(Self::CameraNext),
            ["camera", "zoom", "in"] => Ok(Self::CameraZoom { steps: 1 }),
            ["camera", "zoom", "out"] => Ok(Self::CameraZoom { steps: -1 }),
            ["camera", "reset"] => Ok(Self::CameraReset),
            ["camera", "aurora"] => Ok(Self::CameraAurora),
            ["camera", "iss", heading, pitch, fov] => Ok(Self::CameraIss {
                heading: (*heading).to_owned(), pitch: (*pitch).to_owned(), fov: (*fov).to_owned(),
            }),
            ["camera", "pov", latitude, longitude, altitude, heading, pitch, fov] => Ok(Self::CameraPov {
                latitude: (*latitude).to_owned(), longitude: (*longitude).to_owned(), altitude: (*altitude).to_owned(),
                heading: (*heading).to_owned(), pitch: (*pitch).to_owned(), fov: (*fov).to_owned(),
            }),
            ["camera", "moon"] => Ok(Self::CameraMoon { pose: None }),
            ["camera", "moon", yaw, pitch, distance] => Ok(Self::CameraMoon {
                pose: Some([(*yaw).to_owned(), (*pitch).to_owned(), (*distance).to_owned()]),
            }),
            ["camera", "artemis"] => Ok(Self::CameraArtemis { earth: false, look: None }),
            ["camera", "artemis", "earth"] => Ok(Self::CameraArtemis { earth: true, look: None }),
            ["camera", "artemis", heading, pitch, fov] => Ok(Self::CameraArtemis {
                earth: false,
                look: Some([(*heading).to_owned(), (*pitch).to_owned(), (*fov).to_owned()]),
            }),
            ["camera", "artemis", "earth", heading, pitch, fov] => Ok(Self::CameraArtemis {
                earth: true,
                look: Some([(*heading).to_owned(), (*pitch).to_owned(), (*fov).to_owned()]),
            }),
            ["camera", yaw, pitch, distance] => Ok(Self::Camera {
                yaw: (*yaw).to_owned(), pitch: (*pitch).to_owned(), distance: (*distance).to_owned(),
            }),
            ["stop"] => Ok(Self::Stop),
            ["control", monitor] if !monitor.is_empty() => Ok(Self::Control {
                monitor: (*monitor).to_owned(),
            }),
            ["body", name] => Ok(Self::Body {
                body: (*name).to_owned(),
                instant: false,
            }),
            ["body", name, "instant"] => Ok(Self::Body {
                body: (*name).to_owned(),
                instant: true,
            }),
            ["celestial", "show"] => Ok(Self::CelestialShow),
            ["celestial", "freeze"] => Ok(Self::CelestialFreeze),
            ["celestial", "live"] => Ok(Self::CelestialLive),
            ["celestial", "sun", yaw, pitch] => Ok(Self::CelestialSun {
                yaw: (*yaw).to_owned(),
                pitch: (*pitch).to_owned(),
            }),
            ["celestial", "moon", yaw, pitch] => Ok(Self::CelestialMoon {
                yaw: (*yaw).to_owned(),
                pitch: (*pitch).to_owned(),
            }),
            ["time", "show"] => Ok(Self::TimeShow),
            ["time", "unix", seconds] => Ok(Self::TimeUnix {
                seconds: seconds.parse().map_err(|_| "Unix seconds must be an i64")?,
            }),
            ["time", "live"] => Ok(Self::TimeLive),
            _ => Err("expected: status | stop | capture_frame | clouds [live|unreal|max|toggle] | camera {live|globe|next|aurora|zoom in|zoom out|reset|iss HEADING PITCH FOV|pov LAT LON ALT_KM HEADING PITCH FOV|moon [YAW PITCH MOON_RADII]|artemis [earth] [HEADING PITCH FOV]|YAW PITCH DISTANCE} | control <monitor> | body {earth|moon|mercury|venus|mars|jupiter|saturn|uranus|neptune} [instant] | celestial {show|freeze|sun|moon|live} | time {show|unix SECONDS|live}"),
        }
    }
}

/// `$XDG_RUNTIME_DIR`, else a per-user `/tmp/earth-native-$UID` (a shared
/// `/tmp` name could be squatted by another user). Not created here.
pub fn runtime_dir_path() -> PathBuf {
    runtime_dir_for(env::var_os("XDG_RUNTIME_DIR"), unsafe { libc::getuid() }).0
}

/// The runtime dir and whether it is the /tmp fallback that must be checked.
fn runtime_dir_for(xdg_runtime_dir: Option<OsString>, uid: u32) -> (PathBuf, bool) {
    match xdg_runtime_dir.filter(|value| !value.is_empty()) {
        Some(dir) => (PathBuf::from(dir), false),
        None => (PathBuf::from(format!("/tmp/earth-native-{uid}")), true),
    }
}

/// The runtime dir, creating the /tmp fallback with mode 0700 and refusing
/// one that is not a real directory owned by this user and closed to others.
pub fn runtime_dir() -> io::Result<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let (path, fallback) = runtime_dir_for(env::var_os("XDG_RUNTIME_DIR"), uid);
    if fallback {
        ensure_private_dir(&path, uid)?;
    }
    Ok(path)
}

fn ensure_private_dir(path: &Path, uid: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private directory owned by uid {uid}", path.display()),
        ));
    }
    Ok(())
}

pub fn socket_path() -> io::Result<PathBuf> {
    Ok(runtime_dir()?.join(SOCKET_NAME))
}

/// The daemon's single-instance lock, held until the process exits. It is
/// taken before the slow renderer start, so a second `serve` fails at once
/// and `start` can tell a daemon that is still loading from none at all.
pub struct InstanceLock {
    _file: fs::File,
}

pub fn lock_instance() -> io::Result<InstanceLock> {
    lock_at(&runtime_dir()?.join(LOCK_NAME))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::AddrInUse, "earth-native is already running"))
}

/// Whether some daemon holds the lock: running, starting up or shutting down.
pub fn instance_running() -> bool {
    runtime_dir().and_then(|dir| lock_at(&dir.join(LOCK_NAME))).is_ok_and(|lock| lock.is_none())
}

/// `None` while another open file holds the lock.
fn lock_at(path: &Path) -> io::Result<Option<InstanceLock>> {
    let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(path)?;
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(InstanceLock { _file: file }));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EWOULDBLOCK) => return Ok(None),
            Some(libc::EINTR) => continue,
            _ => return Err(error),
        }
    }
}

/// The socket file this daemon bound, removed at shutdown only while the
/// path still names it (a newer daemon may have replaced it).
pub struct BoundSocket {
    path: PathBuf,
    identity: (u64, u64, i64, i64),
}

/// The socket file: device, inode and creation time (ext4 gives a freed
/// inode number to the very next file, so the number alone is not enough).
fn socket_identity(path: &Path) -> io::Result<(u64, u64, i64, i64)> {
    fs::symlink_metadata(path).map(|m| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

impl BoundSocket {
    pub fn remove(&self) {
        let ours = socket_identity(&self.path).is_ok_and(|identity| identity == self.identity);
        if ours {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn bind_listener() -> io::Result<(UnixListener, BoundSocket)> {
    bind_listener_at(socket_path()?)
}

fn bind_listener_at(path: PathBuf) -> io::Result<(UnixListener, BoundSocket)> {
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            // The instance lock is ours, but a daemon too old to take it
            // could still be serving here.
            if request_at(&path, "status").is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "earth-native is already running",
                ));
            }
            fs::remove_file(&path)?;
            UnixListener::bind(&path)?
        }
        Err(error) => return Err(error),
    };
    listener.set_nonblocking(true)?;
    let identity = socket_identity(&path)?;
    Ok((listener, BoundSocket { path, identity }))
}

pub fn request(request: Request) -> io::Result<String> {
    request_raw(&request.encode())
}

/// Queue a native Vulkan readback, then wait for all atomic completion sidecars.
pub fn capture_frame() -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let response = request(Request::CaptureFrame)?;
    let mut ticket: serde_json::Value = serde_json::from_str(&response)
        .map_err(|_| format!("capture rejected: {response}"))?;
    let paths = ticket["images"].as_array().ok_or("capture has no images")?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut captures = Vec::new();
    for path in paths {
        let metadata = PathBuf::from(path.as_str().ok_or("invalid capture path")?)
            .with_extension("json");
        loop {
            match fs::read(&metadata) {
                Ok(bytes) => {
                    let metadata = serde_json::from_slice::<serde_json::Value>(&bytes)?;
                    if let Some(error) = metadata.get("error") {
                        return Err(format!("capture failed: {error}").into());
                    }
                    captures.push(metadata);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(format!("capture incomplete at {}: {error}", metadata.display()).into()),
            }
        }
    }
    ticket["captures"] = captures.into();
    ticket["status"] = "complete".into();
    Ok(ticket)
}

fn request_raw(message: &str) -> io::Result<String> {
    request_at(&socket_path()?, message)
}

fn request_at(path: &Path, message: &str) -> io::Result<String> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(message.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut response = String::new();
    // Requests are one short line (<64 B); the default 8 KiB BufReader buffer
    // is pure per-connection malloc churn.
    BufReader::with_capacity(256, stream).read_line(&mut response)?;
    Ok(response.trim_end().to_owned())
}

/// Requests are one short line (<64 B); anything longer is not a client.
const MAX_REQUEST_BYTES: usize = 4096;
/// Requests are served on the event loop, so a client that trickles bytes
/// must not hold it for longer than this in total.
const REQUEST_DEADLINE: Duration = Duration::from_millis(250);

pub fn read_request(stream: &UnixStream) -> io::Result<Request> {
    let line = read_line_bounded(stream, MAX_REQUEST_BYTES, REQUEST_DEADLINE)?;
    Request::parse(&line).map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))
}

/// One line (up to `limit` bytes, newline excluded) or EOF, within `budget`.
fn read_line_bounded(mut stream: &UnixStream, limit: usize, budget: Duration) -> io::Result<String> {
    let deadline = Instant::now() + budget;
    let mut line = Vec::with_capacity(64);
    let mut buffer = [0_u8; 256];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "request timed out"));
        }
        stream.set_read_timeout(Some(remaining))?;
        let count = match stream.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let chunk = &buffer[..count];
        let end = chunk.iter().position(|&byte| byte == b'\n');
        line.extend_from_slice(&chunk[..end.unwrap_or(count)]);
        if line.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("request exceeds {limit} bytes"),
            ));
        }
        if count == 0 || end.is_some() {
            break;
        }
    }
    String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "request is not UTF-8"))
}

pub fn reply(mut stream: UnixStream, response: &str) {
    // Likewise a client that never reads cannot block the event loop.
    let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
    let _ = writeln!(stream, "{response}");
}

pub fn selected_monitor() -> io::Result<String> {
    let output = Command::new("hyprctl")
        .args(["activeworkspace", "-j"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "hyprctl could not resolve the active monitor",
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid hyprctl JSON: {error}"),
        )
    })?;
    value
        .get("monitor")
        .and_then(serde_json::Value::as_str)
        .filter(|monitor| !monitor.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "active workspace has no monitor"))
}

/// How long `start` waits for a live daemon to answer.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// The daemon log is rotated once (to `.log.1`) past this size at start.
const LOG_ROTATE_BYTES: u64 = 5 << 20;

/// `$XDG_STATE_HOME/earth-native/earth-native.log`, default
/// `~/.local/state/earth-native/earth-native.log`.
fn log_path_for(xdg_state_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let state = match xdg_state_home.filter(|value| !value.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(home.filter(|value| !value.is_empty())?).join(".local/state"),
    };
    Some(state.join("earth-native/earth-native.log"))
}

pub fn log_path() -> Option<PathBuf> {
    log_path_for(env::var_os("XDG_STATE_HOME"), env::var_os("HOME"))
}

/// Open the log for appending, creating its directory and moving a log
/// past `LOG_ROTATE_BYTES` aside first.
fn open_log(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() > LOG_ROTATE_BYTES) {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        fs::rename(path, rotated)?;
    }
    fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path)
}

pub fn start_daemon(debug: bool) -> Result<String, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let log = log_path();
    let see_log = log.as_ref().map(|path| format!(" (see {})", path.display())).unwrap_or_default();
    let mut child: Option<std::process::Child> = None;
    loop {
        if let Ok(status) = request(Request::Status) {
            return Ok(status);
        }
        match &mut child {
            Some(child) => {
                if let Some(exit) = child.try_wait()? {
                    return Err(format!("earth-native exited during startup ({exit}){see_log}").into());
                }
            }
            // A daemon that holds the lock but does not answer yet is still
            // loading (or is a stopping one about to release it): wait for it
            // instead of spawning a second instance.
            None if !instance_running() => {
                let executable = env::current_exe()?;
                let mut command = Command::new(executable);
                command.arg("serve");
                if debug {
                    command.arg("--debug");
                }
                let output = match log.as_deref().map(open_log) {
                    Some(Ok(file)) => Some(file),
                    Some(Err(error)) => {
                        eprintln!("earth-native: cannot open log{see_log}: {error}");
                        None
                    }
                    None => None,
                };
                let (stdout, stderr) = match output {
                    Some(file) => (file.try_clone()?.into(), file.into()),
                    None => (std::process::Stdio::null(), std::process::Stdio::null()),
                };
                child = Some(command.stdin(std::process::Stdio::null()).stdout(stdout).stderr(stderr).spawn()?);
            }
            None => {}
        }
        if Instant::now() >= deadline {
            let state = if instance_running() { "is still starting" } else { "did not start" };
            return Err(format!("earth-native {state} after {} s{see_log}", STARTUP_TIMEOUT.as_secs()).into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::Request;
    use std::{ffi::OsString, fs, os::unix::fs::PermissionsExt, path::PathBuf};

    /// A fresh directory under the session scratch area for filesystem tests.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("earth-native-ipc-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn daemon_log_follows_xdg_state_home() {
        let home = Some(OsString::from("/home/u"));
        assert_eq!(super::log_path_for(None, home.clone()),
            Some(PathBuf::from("/home/u/.local/state/earth-native/earth-native.log")));
        assert_eq!(super::log_path_for(Some(OsString::new()), home.clone()),
            Some(PathBuf::from("/home/u/.local/state/earth-native/earth-native.log")));
        assert_eq!(super::log_path_for(Some(OsString::from("/s")), home),
            Some(PathBuf::from("/s/earth-native/earth-native.log")));
        assert_eq!(super::log_path_for(None, None), None);
    }

    #[test]
    fn daemon_log_appends_and_rotates_once() {
        use std::io::Write;
        let root = scratch("log");
        let path = root.join("state/earth-native/earth-native.log");
        writeln!(super::open_log(&path).unwrap(), "first").unwrap();
        writeln!(super::open_log(&path).unwrap(), "second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "first\nsecond\n");
        fs::write(&path, vec![b'x'; super::LOG_ROTATE_BYTES as usize + 1]).unwrap();
        writeln!(super::open_log(&path).unwrap(), "fresh").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "fresh\n");
        assert_eq!(fs::metadata(root.join("state/earth-native/earth-native.log.1")).unwrap().len(),
            super::LOG_ROTATE_BYTES + 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn instance_lock_admits_one_daemon() {
        let root = scratch("lock");
        let path = root.join("earth-native.lock");
        let first = super::lock_at(&path).unwrap();
        assert!(first.is_some());
        assert!(super::lock_at(&path).unwrap().is_none(), "second instance must fail fast");
        drop(first);
        assert!(super::lock_at(&path).unwrap().is_some(), "lock is released with its holder");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shutdown_unlinks_only_its_own_socket() {
        let root = scratch("socket");
        let path = root.join("earth-native.sock");
        let (listener, bound) = super::bind_listener_at(path.clone()).unwrap();
        // A newer daemon replaced the socket after this one stopped answering.
        drop(listener);
        let (_newer, newer_bound) = super::bind_listener_at(path.clone()).unwrap();
        bound.remove();
        assert!(path.exists(), "the newer daemon's socket must survive");
        newer_bound.remove();
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_dir_falls_back_to_a_per_user_directory() {
        assert_eq!(
            super::runtime_dir_for(Some(OsString::from("/run/user/1000")), 1000),
            (PathBuf::from("/run/user/1000"), false)
        );
        for unset in [None, Some(OsString::new())] {
            assert_eq!(super::runtime_dir_for(unset, 1234), (PathBuf::from("/tmp/earth-native-1234"), true));
        }
    }

    #[test]
    fn private_runtime_dir_rejects_shared_or_redirected_paths() {
        let root = scratch("private");
        let uid = unsafe { libc::getuid() };
        let fresh = root.join("fresh");
        super::ensure_private_dir(&fresh, uid).unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().permissions().mode() & 0o777, 0o700);
        super::ensure_private_dir(&fresh, uid).unwrap();
        let open = root.join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(super::ensure_private_dir(&open, uid).is_err());
        let link = root.join("link");
        std::os::unix::fs::symlink(&fresh, &link).unwrap();
        assert!(super::ensure_private_dir(&link, uid).is_err());
        assert!(super::ensure_private_dir(&fresh, uid.wrapping_add(1)).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn request_protocol_is_closed_and_unambiguous() {
        assert_eq!(Request::parse("status\n"), Ok(Request::Status));
        assert_eq!(Request::parse("clouds"), Ok(Request::Clouds { look: None }));
        assert_eq!(Request::parse("clouds unreal"), Ok(Request::Clouds { look: Some("unreal".to_owned()) }));
        assert_eq!(Request::parse(&Request::Clouds { look: Some("toggle".to_owned()) }.encode()), Ok(Request::Clouds { look: Some("toggle".to_owned()) }));
        assert!(Request::parse("clouds live extra").is_err());
        assert_eq!(Request::parse(&Request::CaptureFrame.encode()), Ok(Request::CaptureFrame));
        assert!(Request::parse("capture_frame extra").is_err());
        assert_eq!(Request::parse("stop"), Ok(Request::Stop));
        assert_eq!(
            Request::parse("control DP-1"),
            Ok(Request::Control {
                monitor: "DP-1".to_owned()
            })
        );
        assert_eq!(Request::parse("celestial show"), Ok(Request::CelestialShow));
        assert_eq!(
            Request::parse("celestial freeze"),
            Ok(Request::CelestialFreeze)
        );
        assert_eq!(
            Request::parse("celestial sun 90 -12.5"),
            Ok(Request::CelestialSun {
                yaw: "90".to_owned(),
                pitch: "-12.5".to_owned()
            })
        );
        assert_eq!(Request::parse("celestial live"), Ok(Request::CelestialLive));
        assert_eq!(Request::parse("time show"), Ok(Request::TimeShow));
        assert_eq!(
            Request::parse("time unix -123"),
            Ok(Request::TimeUnix { seconds: -123 })
        );
        assert_eq!(Request::parse("time live"), Ok(Request::TimeLive));
        assert!(Request::parse("control").is_err());
        assert!(Request::parse("stop now").is_err());
        assert!(Request::parse("celestial sun 1").is_err());
        assert!(Request::parse("celestial moon 1 2 extra").is_err());
        assert!(Request::parse("time unix nope").is_err());
        assert!(Request::parse("time unix 1 extra").is_err());
    }

    #[test]
    fn requests_end_at_newline_or_eof() {
        use std::io::Write;
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        client.write_all(b"status\n").unwrap();
        assert_eq!(super::read_request(&server).unwrap(), Request::Status);
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        client.write_all(b"time live").unwrap();
        drop(client);
        assert_eq!(super::read_request(&server).unwrap(), Request::TimeLive);
    }

    #[test]
    fn over_long_requests_are_rejected() {
        use std::io::Write;
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        client.write_all(&[b'a'; 5000]).unwrap();
        drop(client);
        let error = super::read_request(&server).unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn a_slow_client_cannot_hold_the_event_loop() {
        use std::{io::Write, time::{Duration, Instant}};
        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            // One byte every 50 ms never trips a per-read timeout.
            for _ in 0..40 {
                if client.write_all(b"s").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let start = Instant::now();
        assert!(super::read_request(&server).is_err());
        assert!(start.elapsed() < Duration::from_millis(1000), "took {:?}", start.elapsed());
        drop(server);
        writer.join().unwrap();
    }

    #[test]
    fn camera_view_requests_round_trip() {
        for request in [Request::CameraNext, Request::CameraReset, Request::CameraAurora,
            Request::CameraZoom { steps: 1 }, Request::CameraZoom { steps: -1 }] {
            assert_eq!(Request::parse(&request.encode()), Ok(request));
        }
        assert_eq!(Request::parse("camera zoom in"), Ok(Request::CameraZoom { steps: 1 }));
        assert!(Request::parse("camera zoom").is_err());
        assert!(Request::parse("camera zoom sideways").is_err());
        assert!(Request::parse("camera next extra").is_err());
    }

    #[test]
    fn time_requests_encode_canonically() {
        assert_eq!(Request::TimeShow.encode(), "time show\n");
        for line in ["camera moon", "camera moon 13 4 4.77", "camera artemis", "camera artemis 10 -5 30", "camera artemis earth",
            "camera artemis earth 1 2 5.2"] {
            let request = Request::parse(line).unwrap();
            assert_eq!(request.encode(), format!("{line}\n"));
            assert_eq!(Request::parse(&request.encode()).unwrap(), request);
        }
        assert_eq!(
            Request::TimeUnix { seconds: i64::MIN }.encode(),
            format!("time unix {}\n", i64::MIN)
        );
        assert_eq!(Request::TimeLive.encode(), "time live\n");
    }
}
