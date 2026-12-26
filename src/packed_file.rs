//! Random access to a texture stored plain or zstd-compressed.
//!
//! The texture pack stores its flat maps as `<name>.zst` (`earthvt-pack
//! squeeze`): the zstd seekable format, independent frames of `FRAME_BYTES`
//! and a seek table in a trailing skippable frame. `zstd -d` gives the plain
//! file back, bit for bit; here a reader decodes only the frames it needs.
//! `open(path)` takes the plain file when it exists, else `path.zst`, so the
//! two can be mixed freely and every caller names the plain file.

use std::{
    fs::File,
    io,
    ops::Deref,
    path::{Path, PathBuf},
    sync::Mutex,
};

use memmap2::{Mmap, MmapOptions};

/// Uncompressed bytes per frame.
pub const FRAME_BYTES: usize = 256 * 1024;
/// Decoded frames kept (4 MiB): neighbouring tiles of a row share them.
const CACHED_FRAMES: usize = 16;
const SKIPPABLE_MAGIC: u32 = 0x184D_2A5E;
const SEEKABLE_MAGIC: u32 = 0x8F92_EAB1;
const FOOTER: usize = 9;

/// Reads exactly `into.len()` bytes at `offset`, without moving a cursor
/// another thread could be using.
#[cfg(unix)]
pub fn read_exact_at(file: &File, into: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, into, offset)
}

#[cfg(windows)]
pub fn read_exact_at(file: &File, mut into: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !into.is_empty() {
        match std::os::windows::fs::FileExt::seek_read(file, into, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => {
                into = &mut into[count..];
                offset += count as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// (The page's file system is memory, and nothing else reads this file.)
#[cfg(target_family = "wasm")]
pub fn read_exact_at(mut file: &File, into: &mut [u8], offset: u64) -> io::Result<()> {
    use io::{Read, Seek};
    file.seek(io::SeekFrom::Start(offset))?;
    file.read_exact(into)
}

/// `path.zst`.
pub fn compressed_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".zst");
    PathBuf::from(name)
}

/// The plain or the compressed file is there.
pub fn exists(path: &Path) -> bool {
    path.is_file() || compressed_path(path).is_file()
}

/// `path` and its `path.json`, the payload plain or compressed.
pub fn exists_with_sidecar(path: &Path) -> bool {
    let mut sidecar = path.as_os_str().to_owned();
    sidecar.push(".json");
    exists(path) && Path::new(&sidecar).is_file()
}

struct Frames {
    /// Compressed offset and length of every frame.
    table: Vec<(u64, u32)>,
    cache: Mutex<Vec<(usize, Vec<u8>)>>,
}

pub struct PackedFile {
    file: File,
    len: u64,
    frames: Option<Frames>,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned())
}

impl PackedFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        match File::open(path) {
            Ok(file) => {
                let metadata = file.metadata()?;
                if !metadata.is_file() {
                    return Err(invalid("not a regular file"));
                }
                Ok(Self { len: metadata.len(), file, frames: None })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // The plain path's error is the one that names what is missing.
                Self::open_compressed(File::open(compressed_path(path)).map_err(|_| error)?)
            }
            Err(error) => Err(error),
        }
    }

    fn open_compressed(file: File) -> io::Result<Self> {
        let size = file.metadata()?.len();
        let mut footer = [0u8; FOOTER];
        let footer_at = size.checked_sub(FOOTER as u64).ok_or_else(|| invalid("compressed file is too short"))?;
        read_exact_at(&file, &mut footer, footer_at)?;
        let word = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if word(&footer[5..]) != SEEKABLE_MAGIC || footer[4] != 0 {
            return Err(invalid("no seek table (made by `earthvt-pack squeeze`?)"));
        }
        let count = word(&footer) as usize;
        let table_bytes = count as u64 * 8 + FOOTER as u64;
        let table_at = size.checked_sub(table_bytes + 8).ok_or_else(|| invalid("seek table exceeds the file"))?;
        let mut raw = vec![0u8; count * 8 + 8];
        read_exact_at(&file, &mut raw, table_at)?;
        if word(&raw) != SKIPPABLE_MAGIC || u64::from(word(&raw[4..])) != table_bytes {
            return Err(invalid("damaged seek table"));
        }
        let mut table = Vec::with_capacity(count);
        let (mut offset, mut len) = (0u64, 0u64);
        for (index, entry) in raw[8..].chunks_exact(8).enumerate() {
            let (packed, plain) = (word(entry), word(&entry[4..]));
            let whole = plain as usize == FRAME_BYTES || (index + 1 == count && plain as usize <= FRAME_BYTES);
            if !whole {
                return Err(invalid("unexpected frame size"));
            }
            table.push((offset, packed));
            offset += u64::from(packed);
            len += u64::from(plain);
        }
        if offset != table_at {
            return Err(invalid("frames do not fill the file"));
        }
        Ok(Self { file, len, frames: Some(Frames { table, cache: Mutex::new(Vec::new()) }) })
    }

    /// Uncompressed length.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// The whole payload for one upload: a plain file mapped, a compressed
    /// one decoded. `expected` is the length its sidecar declares.
    pub fn contents(&self, expected: u64) -> io::Result<Contents> {
        if self.frames.is_some() {
            return if self.len == expected { self.read_all().map(Contents::Decoded) } else { Err(invalid("unexpected length")) };
        }
        // Its length now: a mapping past the end of a file cut short faults.
        if self.file.metadata()?.len() != expected {
            return Err(invalid("the file changed length"));
        }
        if cfg!(target_family = "wasm") {
            // Nothing can be mapped there.
            return self.read_all().map(Contents::Decoded);
        }
        let length = usize::try_from(expected).map_err(|_| invalid("too large for memory"))?;
        unsafe { MmapOptions::new().len(length).map(&self.file) }.map(Contents::Mapped)
    }

    fn frame_len(&self, index: usize) -> usize {
        (self.len - (index * FRAME_BYTES) as u64).min(FRAME_BYTES as u64) as usize
    }

    fn decode_frame(&self, frames: &Frames, index: usize, into: &mut [u8]) -> io::Result<()> {
        let (offset, packed) = frames.table[index];
        let mut bytes = vec![0u8; packed as usize];
        read_exact_at(&self.file, &mut bytes, offset)?;
        if zstd::bulk::decompress_to_buffer(&bytes, into)? != into.len() {
            return Err(invalid("frame is shorter than its table entry"));
        }
        Ok(())
    }

    pub fn read_exact_at(&self, into: &mut [u8], offset: u64) -> io::Result<()> {
        let Some(frames) = &self.frames else {
            return read_exact_at(&self.file, into, offset);
        };
        if offset.checked_add(into.len() as u64).is_none_or(|end| end > self.len) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut done = 0;
        while done < into.len() {
            let at = offset + done as u64;
            let index = (at / FRAME_BYTES as u64) as usize;
            let within = (at % FRAME_BYTES as u64) as usize;
            let count = (self.frame_len(index) - within).min(into.len() - done);
            let target = &mut into[done..done + count];
            if count == self.frame_len(index) {
                self.decode_frame(frames, index, target)?;
            } else {
                let mut cache = frames.cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let position = match cache.iter().position(|(cached, _)| *cached == index) {
                    Some(position) => position,
                    None => {
                        let mut plain = vec![0u8; self.frame_len(index)];
                        self.decode_frame(frames, index, &mut plain)?;
                        if cache.len() == CACHED_FRAMES {
                            cache.remove(0);
                        }
                        cache.push((index, plain));
                        cache.len() - 1
                    }
                };
                // Most recently used last.
                let entry = cache.remove(position);
                target.copy_from_slice(&entry.1[within..within + count]);
                cache.push(entry);
            }
            done += count;
        }
        Ok(())
    }

    /// The whole payload; compressed frames are decoded on a few threads.
    pub fn read_all(&self) -> io::Result<Vec<u8>> {
        let len = usize::try_from(self.len).map_err(|_| invalid("too large for memory"))?;
        let mut bytes = vec![0u8; len];
        let Some(frames) = &self.frames else {
            read_exact_at(&self.file, &mut bytes, 0)?;
            return Ok(bytes);
        };
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(6);
        if threads == 1 {
            bytes.chunks_mut(FRAME_BYTES).enumerate().try_for_each(|(index, chunk)| self.decode_frame(frames, index, chunk))?;
            return Ok(bytes);
        }
        let mut lanes: Vec<Vec<(usize, &mut [u8])>> = (0..threads).map(|_| Vec::new()).collect();
        for (index, chunk) in bytes.chunks_mut(FRAME_BYTES).enumerate() {
            lanes[index % threads].push((index, chunk));
        }
        std::thread::scope(|scope| {
            let workers: Vec<_> = lanes
                .into_iter()
                .filter(|lane| !lane.is_empty())
                .map(|lane| {
                    scope.spawn(move || lane.into_iter().try_for_each(|(index, chunk)| self.decode_frame(frames, index, chunk)))
                })
                .collect();
            workers.into_iter().try_for_each(|worker| worker.join().unwrap_or_else(|_| Err(invalid("decoder thread failed"))))
        })?;
        Ok(bytes)
    }
}

/// A payload's bytes, held only while they are copied to the GPU.
pub enum Contents {
    Mapped(Mmap),
    Decoded(Vec<u8>),
}

impl Deref for Contents {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(bytes) => bytes,
            Self::Decoded(bytes) => bytes,
        }
    }
}

/// `plain` as a seekable zstd file (the pack tool and the tests).
#[allow(dead_code)] // the wallpaper itself only reads
pub fn squeeze(plain: &[u8], level: i32, threads: usize) -> io::Result<Vec<u8>> {
    let chunks: Vec<&[u8]> = plain.chunks(FRAME_BYTES).collect();
    let threads = threads.clamp(1, chunks.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let packed: Mutex<Vec<Option<Vec<u8>>>> = Mutex::new(vec![None; chunks.len()]);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| -> io::Result<()> {
                    let mut compressor = zstd::bulk::Compressor::new(level)?;
                    loop {
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(chunk) = chunks.get(index) else { return Ok(()) };
                        let frame = compressor.compress(chunk)?;
                        packed.lock().unwrap_or_else(|p| p.into_inner())[index] = Some(frame);
                    }
                })
            })
            .collect();
        workers.into_iter().try_for_each(|worker| worker.join().unwrap_or_else(|_| Err(invalid("encoder thread failed"))))
    })?;
    let packed = packed.into_inner().unwrap_or_else(|p| p.into_inner());
    let mut out = Vec::new();
    let mut table = Vec::with_capacity(chunks.len() * 8);
    for (chunk, frame) in chunks.iter().zip(packed) {
        let frame = frame.ok_or_else(|| invalid("missing frame"))?;
        table.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        table.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&frame);
    }
    out.extend_from_slice(&SKIPPABLE_MAGIC.to_le_bytes());
    out.extend_from_slice(&((table.len() + FOOTER) as u32).to_le_bytes());
    out.extend_from_slice(&table);
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    out.push(0);
    out.extend_from_slice(&SEEKABLE_MAGIC.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(len: usize) -> Vec<u8> {
        let mut state = 7u32;
        (0..len)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i / 5_000 % 3 == 0 { (state >> 24) as u8 } else { (i / 700) as u8 }
            })
            .collect()
    }

    fn write(label: &str, bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("earth-native-packed-{label}-{}", std::process::id()));
        std::fs::write(compressed_path(&path), bytes).unwrap();
        path
    }

    #[test]
    fn a_compressed_file_reads_like_the_plain_one() {
        let plain = sample(FRAME_BYTES * 5 + 1_234);
        let path = write("reads", &squeeze(&plain, 3, 4).unwrap());
        let file = PackedFile::open(&path).unwrap();
        assert_eq!(file.len(), plain.len() as u64);
        assert!(*file.contents(plain.len() as u64).unwrap() == plain[..]);
        assert!(file.contents(plain.len() as u64 + 1).is_err());
        for (offset, len) in [(0, 10), (FRAME_BYTES - 3, 7), (FRAME_BYTES, FRAME_BYTES), (1_000, FRAME_BYTES * 3), (plain.len() - 5, 5)] {
            let mut bytes = vec![0; len];
            file.read_exact_at(&mut bytes, offset as u64).unwrap();
            assert!(bytes == plain[offset..offset + len], "{offset} {len}");
        }
        assert!(file.read_exact_at(&mut [0; 6], plain.len() as u64 - 5).is_err());
        // The plain file wins when both are there.
        std::fs::write(&path, b"plain").unwrap();
        assert_eq!(*PackedFile::open(&path).unwrap().contents(5).unwrap(), *b"plain");
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(compressed_path(&path)).unwrap();
        assert_eq!(PackedFile::open(&path).err().unwrap().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn damage_is_an_error_not_a_picture() {
        let good = squeeze(&sample(FRAME_BYTES * 2 + 9), 3, 1).unwrap();
        for (label, bytes) in [
            ("cut", good[..good.len() - 1].to_vec()),
            ("empty", Vec::new()),
            ("front", good[10..].to_vec()),
        ] {
            let path = write(label, &bytes);
            assert!(PackedFile::open(&path).is_err(), "{label}");
            std::fs::remove_file(compressed_path(&path)).unwrap();
        }
        let mut flipped = good.clone();
        for byte in &mut flipped[..64] {
            *byte ^= 0xff;
        }
        let path = write("flipped", &flipped);
        assert!(PackedFile::open(&path).unwrap().read_all().is_err());
        std::fs::remove_file(compressed_path(&path)).unwrap();
    }
}
