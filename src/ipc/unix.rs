//! A Unix socket in the session's private runtime directory.

use std::{
    env,
    ffi::OsString,
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::Command,
};

pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};

pub(super) fn connect(path: &Path) -> io::Result<Stream> {
    Stream::connect(path)
}

/// A file only its owner may read.
pub(super) fn private_file(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    options.mode(0o600)
}

/// A daemon needs nothing more here to outlive its terminal.
pub(super) fn detached(_command: &mut Command) {}

/// `$XDG_RUNTIME_DIR`, else a per-user `/tmp/earth-native-$UID` (a shared
/// `/tmp` name could be squatted by another user). Not created here.
pub fn runtime_dir_path() -> PathBuf {
    runtime_dir_for(env::var_os("XDG_RUNTIME_DIR"), unsafe { libc::getuid() }).0
}

/// The runtime dir and whether it is the /tmp fallback that must be checked.
pub(super) fn runtime_dir_for(xdg_runtime_dir: Option<OsString>, uid: u32) -> (PathBuf, bool) {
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

pub(super) fn ensure_private_dir(path: &Path, uid: u32) -> io::Result<()> {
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

pub struct InstanceLock {
    _file: fs::File,
}

/// `None` while another open file holds the lock.
pub(super) fn lock_at(path: &Path) -> io::Result<Option<InstanceLock>> {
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

pub(super) fn bind_listener_at(path: PathBuf) -> io::Result<(Listener, BoundSocket)> {
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            // The instance lock is ours, but a daemon too old to take it
            // could still be serving here.
            if super::request_at(&path, "status").is_ok() {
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
