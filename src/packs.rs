//! `earth-native data`: the ready-made texture sets, fetched from the project's
//! GitHub releases instead of being built on every device.
//!
//! `assets/data-manifest.json` (written by `tools/package-data`, compiled in)
//! names every file of every set with its size and the SHA-256 of its parts;
//! a file over 2 GiB, GitHub's limit for one asset, comes in several. The
//! download itself is `curl`'s, which every desktop has: it resumes where it
//! stopped. Nothing is put in place before its checksum matches, and a file
//! somebody made themselves is never replaced without `--replace`, which keeps
//! it as `*.before-data`.

use std::{
    collections::VecDeque,
    env, fs,
    io::{self, IsTerminal, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
    time::Duration,
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

const MANIFEST: &str = include_str!("../assets/data-manifest.json");
/// Where the parts are fetched from instead: a mirror, or `file:///dir`.
const URL_ENV: &str = "EARTH_NATIVE_DATA_URL";
/// Another manifest, for tests.
const MANIFEST_ENV: &str = "EARTH_NATIVE_DATA_MANIFEST";
const CONNECTIONS: usize = 4;
const ATTEMPTS: usize = 6;

type Fail = Box<dyn std::error::Error>;

#[derive(Deserialize)]
struct Manifest {
    url: String,
    sets: Vec<Set>,
}

#[derive(Deserialize)]
struct Set {
    name: String,
    about: String,
    /// Another set at a lower resolution, in the same places: fetched only
    /// when it is named.
    #[serde(default)]
    instead_of: Option<String>,
    files: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    /// Below the data directory; `textures/` stands for the active set.
    path: String,
    #[serde(default)]
    parts: Vec<Part>,
    /// A small text file, given here instead of being downloaded.
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct Part {
    asset: String,
    bytes: u64,
    sha256: String,
}

impl Item {
    fn bytes(&self) -> u64 {
        match &self.text {
            Some(text) => text.len() as u64,
            None => self.parts.iter().map(|part| part.bytes).sum(),
        }
    }

    fn target(&self, data: &Path, textures: &Path) -> PathBuf {
        match self.path.strip_prefix("textures/") {
            Some(name) => textures.join(name),
            None => data.join(&self.path),
        }
    }
}

impl Set {
    fn bytes(&self) -> u64 {
        self.files.iter().map(Item::bytes).sum()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Here,
    /// The plain texture beside our `.zst`, or a file of another size where
    /// ours goes: made by somebody else (the pipeline, an earlier release).
    Theirs(PathBuf),
    Missing,
}

impl Manifest {
    /// The sets of a complete installation.
    fn complete(&self) -> Vec<&Set> {
        self.sets.iter().filter(|set| set.instead_of.is_none()).collect()
    }

    /// Whether some set has a file of this size at `path`: then what lies
    /// there is ours, at another resolution.
    fn releases(&self, path: &str, bytes: u64) -> bool {
        self.sets.iter().flat_map(|set| &set.files).any(|item| item.path == path && item.bytes() == bytes)
    }
}

fn state(manifest: &Manifest, item: &Item, target: &Path) -> State {
    if let Some(plain) = target.to_str().and_then(|name| name.strip_suffix(".zst")) {
        if Path::new(plain).is_file() {
            return State::Theirs(plain.into());
        }
    }
    if let Some(text) = &item.text {
        let same = fs::read(target).is_ok_and(|bytes| bytes == text.as_bytes());
        return if same { State::Here } else { State::Missing };
    }
    match fs::metadata(target) {
        Ok(metadata) if metadata.len() == item.bytes() => State::Here,
        // A `.zst` of another size is an older one of ours.
        Ok(metadata) if !item.path.ends_with(".zst") && !manifest.releases(&item.path, metadata.len()) => {
            State::Theirs(target.to_owned())
        }
        _ => State::Missing,
    }
}

fn load() -> Result<Manifest, Fail> {
    let manifest: Manifest = match env::var_os(MANIFEST_ENV) {
        Some(path) => serde_json::from_slice(&fs::read(path)?)?,
        None => serde_json::from_str(MANIFEST)?,
    };
    for item in manifest.sets.iter().flat_map(|set| &set.files) {
        if !Path::new(&item.path).components().all(|part| matches!(part, Component::Normal(_)))
            || item.parts.iter().any(|part| part.asset.contains(['/', '\\']) || part.asset.starts_with('.'))
        {
            return Err(format!("bad path in the data manifest: {}", item.path).into());
        }
    }
    Ok(manifest)
}

fn size(bytes: u64) -> String {
    match bytes {
        0..=999_999 => format!("{} kB", bytes.div_ceil(1000)),
        1_000_000..=999_999_999 => format!("{} MB", bytes.div_ceil(1_000_000)),
        _ => format!("{:.1} GB", bytes as f64 / 1.0e9),
    }
}

/// `earth-native data ...`
pub fn run(args: Vec<String>) -> Result<(), Fail> {
    let manifest = load()?;
    let data = crate::data_dir::user_data_dir().ok_or("no home directory: set EARTH_NATIVE_DATA_DIR")?;
    let textures = crate::data_dir::texture_dir(&data);
    let (flags, names): (Vec<&str>, Vec<&str>) = args.iter().map(String::as_str).partition(|arg| arg.starts_with("--"));
    let replace = flags.contains(&"--replace");
    if flags.iter().any(|flag| *flag != "--replace") {
        return Err(USAGE.into());
    }
    let chosen = |names: &[&str]| -> Result<Vec<&Set>, Fail> {
        if names.is_empty() || names.contains(&"all") {
            return Ok(manifest.complete());
        }
        names
            .iter()
            .map(|name| {
                manifest.sets.iter().find(|set| set.name == *name).ok_or_else(|| {
                    let known = manifest.sets.iter().map(|set| set.name.as_str()).collect::<Vec<_>>().join(", ");
                    format!("there is no set called {name} (there are: {known}, all)").into()
                })
            })
            .collect()
    };
    match names.split_first() {
        None => {
            list(&manifest, &data, &textures);
            Ok(())
        }
        Some((&"get", names)) => get(&manifest, &chosen(names)?, &data, &textures, replace),
        Some((&"check", names)) => check(&manifest, &chosen(names)?, &data, &textures),
        Some((&"remove", names)) if !names.is_empty() => remove(&manifest, &chosen(names)?, &data, &textures),
        _ => Err(USAGE.into()),
    }
}

const USAGE: &str = "usage: earth-native data [get [SET...] [--replace] | check [SET...] | remove SET...]";

fn list(manifest: &Manifest, data: &Path, textures: &Path) {
    println!("Texture sets in {}", data.display());
    let whole = |set: &Set| set.files.iter().all(|item| state(manifest, item, &item.target(data, textures)) != State::Missing);
    let shared = |a: &Set, b: &Set| a.files.iter().any(|x| b.files.iter().any(|y| x.path == y.path));
    let replaced = |set: &Set| !whole(set) && manifest.sets.iter().any(|other| other.instead_of.is_some() && other.name != set.name && shared(other, set) && whole(other));
    for set in &manifest.sets {
        let here = set.files.iter().filter(|item| state(manifest, item, &item.target(data, textures)) != State::Missing).count();
        let status = match here {
            _ if replaced(set) => "a lighter one".to_owned(),
            0 => "not here".to_owned(),
            n if n == set.files.len() => "installed".to_owned(),
            n => format!("{n} of {} files", set.files.len()),
        };
        println!("  {:<8} {:>7}  {:<16} {}", set.name, size(set.bytes()), status, set.about);
    }
    println!("Fetch with: earth-native data get SET...   (`get` alone: base, earth and planets)");
}

fn get(manifest: &Manifest, sets: &[&Set], data: &Path, textures: &Path, replace: bool) -> Result<(), Fail> {
    let url = env::var(URL_ENV).unwrap_or_else(|_| manifest.url.clone());
    let mut kept = Vec::new();
    let mut wanted = VecDeque::new();
    for item in sets.iter().flat_map(|set| &set.files) {
        let target = item.target(data, textures);
        match state(manifest, item, &target) {
            State::Here => {}
            State::Theirs(theirs) if !replace => {
                kept.push(theirs);
                continue;
            }
            _ => wanted.push_back((item, target)),
        }
    }
    // A sidecar goes with its texture: with somebody's own, theirs stays.
    let sidecar_of_kept = |target: &Path| kept.iter().any(|theirs| target.as_os_str().to_str() == Some(&format!("{}.json", theirs.display())));
    wanted.retain(|(_, target)| !sidecar_of_kept(target));
    let total: u64 = wanted.iter().map(|(item, _)| item.bytes()).sum();
    if wanted.is_empty() {
        println!("Nothing to fetch: the chosen sets are installed.");
        report_kept(&kept);
        return Ok(());
    }

    let work = data.join(".download");
    fs::create_dir_all(&work)?;
    let started: u64 = wanted
        .iter()
        .flat_map(|(item, _)| &item.parts)
        .map(|part| fs::metadata(work.join(&part.asset)).map_or(0, |m| m.len().min(part.bytes)))
        .sum();
    if let Some(free) = free_space(&work) {
        // The parts of a split file are joined, so one part is there twice.
        let spare = wanted.iter().filter(|(item, _)| item.parts.len() > 1).flat_map(|(item, _)| &item.parts).map(|part| part.bytes).max().unwrap_or(0);
        let needed = total - started + spare + 100_000_000;
        if free < needed {
            return Err(format!("{} needed in {}, {} free", size(needed), data.display(), size(free)).into());
        }
    }
    println!("Fetching {} into {}", size(total - started), data.display());

    let queue = Mutex::new(wanted);
    let done = AtomicU64::new(0);
    let busy: [AtomicU64; CONNECTIONS] = Default::default();
    let stop = AtomicBool::new(false);
    let failures = Mutex::new(Vec::<String>::new());
    std::thread::scope(|scope| {
        let workers: Vec<_> = busy
            .iter()
            .map(|progress| {
                let (queue, done, failures, url, work) = (&queue, &done, &failures, &url, &work);
                scope.spawn(move || loop {
                    let Some((item, target)) = queue.lock().unwrap().pop_front() else { break };
                    if let Err(error) = install(manifest, item, &target, url, work, replace, progress) {
                        failures.lock().unwrap().push(format!("{}: {error}", item.path));
                    }
                    done.fetch_add(item.bytes(), Ordering::Relaxed);
                    progress.store(0, Ordering::Relaxed);
                })
            })
            .collect();
        let shown = (&done, &busy, &stop);
        let printer = scope.spawn(move || show_progress(total, shown.0, shown.1, shown.2));
        for worker in workers {
            let _ = worker.join();
        }
        stop.store(true, Ordering::Relaxed);
        printer.thread().unpark();
        let _ = printer.join();
    });
    let failures = failures.into_inner().unwrap();
    if !failures.is_empty() {
        return Err(format!("{}\nRun the same command again: it continues where it stopped.", failures.join("\n")).into());
    }
    let _ = fs::remove_dir(&work);
    println!("Done. A wallpaper that is already running shows them after: earth-native restart");
    report_kept(&kept);
    Ok(())
}

fn report_kept(kept: &[PathBuf]) {
    if kept.is_empty() {
        return;
    }
    println!("Kept your own {} (--replace takes the released ones and keeps yours as *.before-data):", if kept.len() == 1 { "file" } else { "files" });
    for path in kept {
        println!("  {}", path.display());
    }
}

fn show_progress(total: u64, done: &AtomicU64, busy: &[AtomicU64], stop: &AtomicBool) {
    let terminal = io::stderr().is_terminal();
    let mut told = 0;
    loop {
        let now = done.load(Ordering::Relaxed) + busy.iter().map(|part| part.load(Ordering::Relaxed)).sum::<u64>();
        let percent = (now.min(total) * 100).checked_div(total).unwrap_or(100);
        let mut out = io::stderr();
        if terminal {
            let _ = write!(out, "\r  {percent:3} %  {} of {}   ", size(now.min(total)), size(total));
        } else if percent >= told + 10 {
            told = percent - percent % 10;
            let _ = writeln!(out, "  {told} %");
        }
        if stop.load(Ordering::Relaxed) {
            if terminal {
                let _ = writeln!(out);
            }
            return;
        }
        std::thread::park_timeout(Duration::from_millis(500));
    }
}

fn install(manifest: &Manifest, item: &Item, target: &Path, url: &str, work: &Path, replace: bool, progress: &AtomicU64) -> Result<(), Fail> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(text) = &item.text {
        let temporary = with_suffix(target, ".new");
        fs::write(&temporary, text)?;
        fs::rename(&temporary, target)?;
        return Ok(());
    }
    let mut before = 0;
    let mut whole: Option<PathBuf> = None;
    for part in &item.parts {
        let file = work.join(&part.asset);
        fetch(part, url, &file, |bytes| progress.store(before + bytes, Ordering::Relaxed))?;
        before += part.bytes;
        match &whole {
            None => whole = Some(file),
            // Joined to the first; an interrupted join is caught by the size.
            Some(first) => {
                let joined = with_suffix(first, ".joined");
                if !joined.is_file() {
                    fs::rename(first, &joined)?;
                }
                let mut out = fs::OpenOptions::new().write(true).open(&joined)?;
                out.set_len(before - part.bytes)?;
                out.seek(SeekFrom::End(0))?;
                io::copy(&mut fs::File::open(&file)?, &mut out)?;
                out.sync_all()?;
                fs::remove_file(&file)?;
            }
        }
    }
    let first = whole.ok_or("no parts")?;
    let ready = if item.parts.len() > 1 { with_suffix(&first, ".joined") } else { first };
    if fs::metadata(&ready)?.len() != item.bytes() {
        return Err("the joined file has the wrong size".into());
    }
    if let State::Theirs(theirs) = state(manifest, item, target) {
        if !replace {
            return Ok(());
        }
        fs::rename(&theirs, with_suffix(&theirs, ".before-data"))?;
        let sidecar = with_suffix(&theirs, ".json");
        if sidecar.is_file() {
            fs::copy(&sidecar, with_suffix(&sidecar, ".before-data"))?;
        }
    }
    // The download folder is on the data's own file system.
    fs::rename(&ready, target)?;
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// One part into `file`, continuing what an earlier run left there.
fn fetch(part: &Part, url: &str, file: &Path, progress: impl Fn(u64)) -> Result<(), Fail> {
    // The first part of a split file, already joined by an earlier run.
    let joined = with_suffix(file, ".joined");
    if !file.is_file() && fs::metadata(&joined).is_ok_and(|m| m.len() >= part.bytes) && sha256(&joined, 0, part.bytes)? == part.sha256 {
        progress(part.bytes);
        return Ok(());
    }
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        let have = fs::metadata(file).map_or(0, |metadata| metadata.len());
        if have > part.bytes {
            fs::remove_file(file)?;
        }
        if have != part.bytes {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(1 << attempt.min(4)));
            }
            let mut child = Command::new("curl")
                .args(["--fail", "--location", "--silent", "--show-error", "--connect-timeout", "30"])
                // A stalled connection is dropped and continued.
                .args(["--speed-limit", "1000", "--speed-time", "60", "--continue-at", "-", "--output"])
                .arg(file)
                .arg(format!("{}/{}", url.trim_end_matches('/'), part.asset))
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| format!("curl does not start ({error}); install curl"))?;
            while child.try_wait()?.is_none() {
                progress(fs::metadata(file).map_or(0, |metadata| metadata.len()).min(part.bytes));
                std::thread::sleep(Duration::from_millis(200));
            }
            let output = child.wait_with_output()?;
            if !output.status.success() {
                last = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                // 22: the server says no (404...): asking again changes nothing.
                if output.status.code() == Some(22) && last.contains("404") {
                    break;
                }
                continue;
            }
        }
        progress(part.bytes);
        if fs::metadata(file)?.len() == part.bytes && sha256(file, 0, part.bytes)? == part.sha256 {
            return Ok(());
        }
        last = "the download does not match its checksum".to_owned();
        fs::remove_file(file)?;
    }
    Err(last.into())
}

fn sha256(path: &Path, from: u64, bytes: u64) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(from))?;
    let mut reader = file.take(bytes);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        match reader.read(&mut buffer)? {
            0 => return Ok(format!("{:x}", hasher.finalize())),
            count => hasher.update(&buffer[..count]),
        }
    }
}

fn check(manifest: &Manifest, sets: &[&Set], data: &Path, textures: &Path) -> Result<(), Fail> {
    let mut bad = 0;
    for item in sets.iter().flat_map(|set| &set.files) {
        let target = item.target(data, textures);
        let verdict = match state(manifest, item, &target) {
            State::Missing => "missing",
            State::Theirs(_) => "your own",
            State::Here => {
                let mut from = 0;
                let mut same = item.text.as_ref().is_none_or(|text| fs::read(&target).is_ok_and(|bytes| bytes == text.as_bytes()));
                for part in &item.parts {
                    same = same && sha256(&target, from, part.bytes)? == part.sha256;
                    from += part.bytes;
                }
                if same { continue } else { "damaged" }
            }
        };
        if verdict != "your own" {
            bad += 1;
        }
        println!("{verdict}: {}", target.display());
    }
    if bad > 0 {
        return Err(format!("{bad} files are missing or damaged. Delete the damaged ones, then: earth-native data get").into());
    }
    println!("All files are as released.");
    Ok(())
}

/// Removes the released files only: somebody's own stay.
fn remove(manifest: &Manifest, sets: &[&Set], data: &Path, textures: &Path) -> Result<(), Fail> {
    let mut freed = 0;
    for item in sets.iter().flat_map(|set| &set.files) {
        let target = item.target(data, textures);
        let sidecar_in_use = item.text.is_some() && target.with_extension("").is_file();
        if state(manifest, item, &target) == State::Here && !sidecar_in_use {
            fs::remove_file(&target)?;
            freed += item.bytes();
        }
    }
    println!("Removed {}.", size(freed));
    Ok(())
}

#[cfg(unix)]
fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a NUL-terminated path and a zeroed struct the call fills in.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(path.as_ptr(), &mut stat) } == 0).then(|| stat.f_bavail as u64 * stat.f_frsize as u64)
}

#[cfg(not(unix))]
fn free_space(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// A release in a folder: one split file, one texture with its sidecar.
    fn release(label: &str) -> (PathBuf, PathBuf, Manifest) {
        let root = env::temp_dir().join(format!("earth-native-packs-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (server, data) = (root.join("server"), root.join("data"));
        fs::create_dir_all(&server).unwrap();
        fs::create_dir_all(&data).unwrap();
        let (one, two, map) = (vec![1u8; 70_000], vec![2u8; 30_000], vec![3u8; 5_000]);
        for (name, bytes) in [("big.0", &one), ("big.1", &two), ("mars.bc1.zst", &map)] {
            fs::write(server.join(name), bytes).unwrap();
        }
        let part = |asset: &str, bytes: &[u8]| Part { asset: asset.into(), bytes: bytes.len() as u64, sha256: digest(bytes) };
        let set = Set {
            name: "base".into(),
            about: String::new(),
            instead_of: None,
            files: vec![
                Item { path: "vt/big".into(), parts: vec![part("big.0", &one), part("big.1", &two)], text: None },
                Item { path: "textures/mars.bc1.zst".into(), parts: vec![part("mars.bc1.zst", &map)], text: None },
                Item { path: "textures/mars.bc1.json".into(), parts: vec![], text: Some("{}".into()) },
            ],
        };
        (root, data, Manifest { url: format!("file://{}", server.display()), sets: vec![set] })
    }

    #[test]
    fn the_shipped_manifest_loads_and_names_each_file_once() {
        let manifest = load().unwrap();
        let mut seen = std::collections::HashSet::new();
        for item in manifest.complete().into_iter().flat_map(|set| &set.files) {
            assert!(seen.insert(&item.path), "{} twice", item.path);
        }
        for item in manifest.sets.iter().flat_map(|set| &set.files) {
            assert!(item.text.is_some() != !item.parts.is_empty(), "{}", item.path);
            assert!(item.parts.iter().all(|part| part.bytes < 2 << 30 && part.sha256.len() == 64), "{}", item.path);
        }
        assert!(manifest.url.starts_with("https://github.com/"));
    }

    #[test]
    fn a_set_is_fetched_joined_checked_and_removed() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let (root, data, released) = release("get");
        let sets = released.complete();
        let textures = data.join("textures");
        // What an interrupted run left: half of the first part.
        fs::create_dir_all(data.join(".download")).unwrap();
        fs::write(data.join(".download/big.0"), vec![1u8; 35_000]).unwrap();
        get(&released, &sets, &data, &textures, false).unwrap();
        let big = fs::read(data.join("vt/big")).unwrap();
        assert_eq!((big.len(), big[69_999], big[70_000]), (100_000, 1, 2));
        assert_eq!(fs::read_to_string(textures.join("mars.bc1.json")).unwrap(), "{}");
        assert!(!data.join(".download").exists());
        check(&released, &sets, &data, &textures).unwrap();
        // Damage of the same size is found.
        fs::write(textures.join("mars.bc1.zst"), vec![4u8; 5_000]).unwrap();
        assert!(check(&released, &sets, &data, &textures).is_err());
        remove(&released, &sets, &data, &textures).unwrap();
        assert!(!data.join("vt/big").exists() && !textures.join("mars.bc1.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_damaged_download_is_never_put_in_place() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let (root, data, released) = release("damaged");
        let part = &released.sets[0].files[1].parts[0];
        let file = root.join("part");
        fs::write(&file, vec![9u8; 5_000]).unwrap();
        // The right size, the wrong bytes, and nothing better to be had.
        assert!(fetch(&Part { asset: "gone".into(), bytes: part.bytes, sha256: part.sha256.clone() }, &format!("file://{}", data.display()), &file, |_| {}).is_err());
        assert!(!file.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn somebodys_own_texture_stays_unless_told_otherwise() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let (root, data, released) = release("own");
        let sets = released.complete();
        let textures = data.join("textures");
        fs::create_dir_all(&textures).unwrap();
        fs::write(textures.join("mars.bc1"), b"mine").unwrap();
        fs::write(textures.join("mars.bc1.json"), b"[1]").unwrap();
        get(&released, &sets, &data, &textures, false).unwrap();
        assert_eq!(fs::read(textures.join("mars.bc1")).unwrap(), b"mine");
        assert_eq!(fs::read(textures.join("mars.bc1.json")).unwrap(), b"[1]");
        assert!(!textures.join("mars.bc1.zst").exists());
        // Removing the set leaves it too.
        remove(&released, &sets, &data, &textures).unwrap();
        assert!(textures.join("mars.bc1").exists() && textures.join("mars.bc1.json").exists());
        get(&released, &sets, &data, &textures, true).unwrap();
        assert_eq!(fs::read(textures.join("mars.bc1.before-data")).unwrap(), b"mine");
        assert_eq!(fs::read(textures.join("mars.bc1.json")).unwrap(), b"{}");
        assert!(textures.join("mars.bc1.zst").exists() && !textures.join("mars.bc1").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_lighter_set_gives_way_to_the_full_one_and_back() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let (root, data, mut released) = release("light");
        let textures = data.join("textures");
        let small = vec![7u8; 900];
        fs::write(root.join("server/light-big"), &small).unwrap();
        released.sets.push(Set {
            name: "light".into(),
            about: String::new(),
            instead_of: Some("base".into()),
            files: vec![Item {
                path: "vt/big".into(),
                parts: vec![Part { asset: "light-big".into(), bytes: 900, sha256: digest(&small) }],
                text: None,
            }],
        });
        assert_eq!(released.complete().len(), 1);
        let size = || fs::metadata(data.join("vt/big")).unwrap().len();
        get(&released, &[&released.sets[1]], &data, &textures, false).unwrap();
        assert_eq!(size(), 900);
        get(&released, &released.complete(), &data, &textures, false).unwrap();
        assert_eq!(size(), 100_000);
        get(&released, &[&released.sets[1]], &data, &textures, false).unwrap();
        assert_eq!(size(), 900);
        // A file of any other size is somebody's own.
        fs::write(data.join("vt/big"), b"mine").unwrap();
        get(&released, &released.complete(), &data, &textures, false).unwrap();
        assert_eq!(size(), 4);
        fs::remove_dir_all(root).unwrap();
    }
}
