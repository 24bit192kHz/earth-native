//! Windows has no Unix sockets a Rust program can use, so the wallpaper
//! listens on a loopback port. Any program of any user could connect to
//! that, so a caller first sends a secret. Port and secret stand in the file
//! where the socket would be, in a directory other users cannot read.

use std::{
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::windows::{fs::OpenOptionsExt, io::{AsSocket, BorrowedSocket}, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{SetHandleInformation, ERROR_SHARING_VIOLATION, HANDLE_FLAG_INHERIT},
    Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG},
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW},
    },
};

pub type Stream = TcpStream;

const SECRET_BYTES: usize = 32;
/// A caller that knows the secret sends it at once.
const SECRET_DEADLINE: Duration = Duration::from_millis(250);

pub struct Listener {
    socket: TcpListener,
    secret: String,
}

impl Listener {
    /// The next caller that knows the secret. `Interrupted` for one that
    /// does not: the next may.
    pub fn accept(&self) -> io::Result<(Stream, ())> {
        let (mut stream, _) = self.socket.accept()?;
        let known = (|| {
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(SECRET_DEADLINE))?;
            let mut said = [0; 2 * SECRET_BYTES + 1];
            stream.read_exact(&mut said)?;
            let differs = said.iter().zip(self.secret.as_bytes().iter().chain(b"\n")).fold(0, |all, (a, b)| all | (a ^ b));
            io::Result::Ok(differs == 0)
        })();
        match known {
            Ok(true) => Ok((stream, ())),
            _ => Err(io::ErrorKind::Interrupted.into()),
        }
    }
}

impl AsSocket for Listener {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        self.socket.as_socket()
    }
}

pub(super) fn connect(path: &Path) -> io::Result<Stream> {
    let text = fs::read_to_string(path)?;
    let (port, secret) = text
        .split_once(' ')
        .and_then(|(port, secret)| Some((port.parse().ok()?, secret)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("{} is damaged", path.display())))?;
    // Windows tries a closed port again and again: a wallpaper that is there
    // is connected at once, whatever it is doing.
    let mut stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(1))
        .map_err(|error| if error.kind() == io::ErrorKind::TimedOut { io::ErrorKind::ConnectionRefused.into() } else { error })?;
    writeln!(stream, "{secret}")?;
    Ok(stream)
}

pub(super) fn bind_listener_at(path: PathBuf) -> io::Result<(Listener, BoundSocket)> {
    let mut bytes = [0u8; SECRET_BYTES];
    // SAFETY: fills the buffer it is given, of the length it is given.
    let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), bytes.as_mut_ptr(), bytes.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status != 0 {
        return Err(io::Error::other(format!("no random numbers from the system ({status:#x})")));
    }
    let secret: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.set_nonblocking(true)?;
    let content = format!("{} {secret}", socket.local_addr()?.port());
    // The instance lock is ours: a file from an earlier run means nothing.
    fs::write(&path, &content)?;
    Ok((Listener { socket, secret }, BoundSocket { path, content }))
}

/// The file this daemon wrote, removed at shutdown only while it is still
/// this daemon's (a newer one may have replaced it).
pub struct BoundSocket {
    path: PathBuf,
    content: String,
}

impl BoundSocket {
    pub fn remove(&self) {
        if fs::read_to_string(&self.path).is_ok_and(|content| content == self.content) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn runtime_dir_path() -> PathBuf {
    crate::data_dir::local_app_data().unwrap_or_else(|| std::env::temp_dir().join("earth-native"))
}

pub fn runtime_dir() -> io::Result<PathBuf> {
    let dir = runtime_dir_path();
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub struct InstanceLock {
    _file: fs::File,
}

/// `None` while another open file holds the lock.
pub(super) fn lock_at(path: &Path) -> io::Result<Option<InstanceLock>> {
    match fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(0).open(path) {
        Ok(file) => Ok(Some(InstanceLock { _file: file })),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => Ok(None),
        Err(error) => Err(error),
    }
}

/// `%LOCALAPPDATA%` is already closed to other users.
pub(super) fn private_file(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    options
}

/// The daemon outlives the console it was started from, and shows none. Nor
/// does it get this program's own input and output: whoever reads those (a
/// script) would wait for the daemon to end.
pub(super) fn detached(command: &mut Command) {
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: a flag on this process's own handles, if it has them.
        unsafe { SetHandleInformation(GetStdHandle(id), HANDLE_FLAG_INHERIT, 0) };
    }
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_who_can_read_the_file_is_served() {
        let root = std::env::temp_dir().join(format!("earth-native-ipc-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("earth-native.sock");
        let (listener, bound) = bind_listener_at(path.clone()).unwrap();
        listener.socket.set_nonblocking(false).unwrap();
        let port = listener.socket.local_addr().unwrap().port();
        // Another program of this computer, or a web page, knows the port at most.
        let mut stranger = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        writeln!(stranger, "{}", "0".repeat(2 * SECRET_BYTES)).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::Interrupted);
        let mut client = connect(&path).unwrap();
        client.write_all(b"status\n").unwrap();
        let (server, ()) = listener.accept().unwrap();
        assert_eq!(crate::ipc::read_request(&server).unwrap(), crate::ipc::Request::Status);
        // Another instance's file stays.
        fs::write(&path, "1 2").unwrap();
        bound.remove();
        assert!(path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn instance_lock_admits_one_daemon() {
        let path = std::env::temp_dir().join(format!("earth-native-lock-test-{}", std::process::id()));
        let first = lock_at(&path).unwrap();
        assert!(first.is_some());
        assert!(lock_at(&path).unwrap().is_none(), "second instance must fail fast");
        drop(first);
        assert!(lock_at(&path).unwrap().is_some(), "lock is released with its holder");
        fs::remove_file(path).unwrap();
    }
}
