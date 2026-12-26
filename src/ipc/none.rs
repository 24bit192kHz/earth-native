//! The web page talks to the app directly (wayland/web.rs): there are no
//! sockets, no log file and no second instance.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Never made.
#[derive(Debug)]
pub enum Stream {}

impl Stream {
    pub fn set_read_timeout(&self, _: Option<Duration>) -> io::Result<()> {
        match *self {}
    }

    pub fn set_write_timeout(&self, _: Option<Duration>) -> io::Result<()> {
        match *self {}
    }

    pub fn set_nonblocking(&self, _: bool) -> io::Result<()> {
        match *self {}
    }

    pub fn shutdown(&self, _: std::net::Shutdown) -> io::Result<()> {
        match *self {}
    }
}

impl Read for &Stream {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        match **self {}
    }
}

impl Read for Stream {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        match *self {}
    }
}

impl Write for Stream {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        match *self {}
    }

    fn flush(&mut self) -> io::Result<()> {
        match *self {}
    }
}

pub struct Listener;
pub struct BoundSocket;
pub struct InstanceLock;

fn none<T>() -> io::Result<T> {
    Err(io::ErrorKind::Unsupported.into())
}

pub(super) fn connect(_: &Path) -> io::Result<Stream> {
    none()
}

pub(super) fn bind_listener_at(_: PathBuf) -> io::Result<(Listener, BoundSocket)> {
    none()
}

pub fn runtime_dir_path() -> PathBuf {
    std::env::temp_dir()
}

pub fn runtime_dir() -> io::Result<PathBuf> {
    Ok(runtime_dir_path())
}

pub(super) fn lock_at(_: &Path) -> io::Result<Option<InstanceLock>> {
    none()
}

pub(super) fn private_file(options: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    options
}

pub(super) fn detached(_: &mut Command) {}
