//! `earth-native data`: the ready-made texture sets, fetched from the project's
//! GitHub releases instead of being built on every device.
//!
//! `assets/data-manifest.json` (written by `tools/package-data`, compiled in)
//! names every file of every set with its size and the SHA-256 of its parts;
//! a file over 2 GiB, GitHub's limit for one asset, comes in several. The
//! download itself is `curl`'s, which every desktop has: it resumes where it
//! stopped. Nothing is put in place before its checksum matches, and a file
//! somebody made themselves is never replaced without `--replace`, which keeps
//! it as `*.before-data`. The textures of the 1.x releases are known by their
//! checksums and make way for today's.

use std::{
    collections::{HashMap, VecDeque},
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

/// The textures of releases 1.0 to 1.2 (one pack, the same in all three).
const EARLIER: [(&str, u64, &str); 20] = [
    ("cloud-empty.bgra", 64, "f5a5fd42d16a20302798ef6ed309979b43003d2320d9f0e8ea9831a92759fb4b"),
    ("clouds.bc4", 22369616, "253293b58551bf5eee80cc80335ea46bc08e46775ff842d2c122ea6e1941341c"),
    ("day-east.bc3", 22369616, "85cbb7a2f5b8d8137d8f028d4b42887c677311558203a8690c6cba1f8f827f3a"),
    ("day-west.bc3", 22369616, "ed7aed86691807b75a513f7140b19921ffa32e06c316955b65bdb82a418aebea"),
    ("desert.bgra", 64, "8667e718294e9e0df1d30600ba3eeb201f764aad2dad72748643e4a285e1d1f7"),
    ("height.bc4", 5592400, "502483d0c5127b86a4cadf47d58db16eb1fa868dcdd592004cfa6eb8c2bc7d37"),
    ("jupiter.bc1", 5592400, "b45825bb1672dbaccb97cb204d51e2d7f8f5295b7d26fe0228e01aa0edb39d81"),
    ("mars.bc1", 22369616, "854cfea051528ab77d3b35363bb5f1795ba9ca4763c1acb701f9b353a64f62a8"),
    ("mercury.bc1", 22369616, "38de34d54a24b413ebe94ebeb59fb18d35691ce627af1b0e7e3854af13f98d6b"),
    ("moon.bc1", 5592400, "a265a14123eece91b391a6c9e4531704c9520668ab1279b2305f180decd6174c"),
    ("neptune.bc1", 1398096, "9ba96936d7274b00d551f4be1b349a8fbb7797b0438b66504ec9c5d4c8a1871a"),
    ("night.bc4", 22369616, "e49710d4cb655d66b23a438ce6761563d55bba41313f9d3f9e5d6b283ec3f460"),
    ("normal-east.bgra", 4194304, "300b9571f0a98c1ddc0177abc3dd687fa686d7d22be17c8067a326305c4412f9"),
    ("normal-west.bgra", 4194304, "5bb61790d1e1caae26c094f435bda1e7ad7cd6296cda1eb69f90b8c7ff331fe7"),
    ("saturn.bc1", 5592400, "5671d85fded4a13d118d351f3d55f5dd49bb72c80457efd6bcbaebaa63e54b99"),
    ("saturn-ring.bgra", 16384, "9a8e5636d33274344ecb1e738e93d8b04a5df6f97b9d3f632b70286be96aa408"),
    ("stars.bc1", 89478504, "898fccded0054209d240364c2449ed3eb50763e9f8b3aad677b45cb7214705a2"),
    ("tiling-noise.bgra", 262144, "d80efc1a75906eed9fdefcff22997646d0df265bcd7bed37a1c5e1080fcd6992"),
    ("uranus.bc1", 1398096, "ade1a302e5bdeb591ec05b6728518277eae6d1b7ec601c02a39c50e4f4222912"),
    ("venus.bc1", 5592400, "7da60e86db3dba40ee03449b5c62a3e029e0ef6658092d465049c2280a8b6e8c"),
];
/// Those of them whose successor has another name: gone once it is there.
const RENAMED: [(&str, &str); 5] = [
    ("clouds.bc4", "clouds-tail.bc4.zst"),
    ("night.bc4", "night-tail.bc4.zst"),
    ("saturn.bc1", "saturn.bgra.zst"),
    ("uranus.bc1", "uranus.bgra.zst"),
    ("neptune.bc1", "neptune.bgra.zst"),
];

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
            None => data.join(self.path.replace('/', std::path::MAIN_SEPARATOR_STR)),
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
            return if released_earlier(Path::new(plain)) { State::Missing } else { State::Theirs(plain.into()) };
        }
    }
    if let Some(text) = &item.text {
        // The sidecar goes with its texture.
        if own_beside(target) {
            return State::Theirs(target.to_owned());
        }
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

/// Whether the texture that `sidecar` describes is somebody's own.
fn own_beside(sidecar: &Path) -> bool {
    let plain = sidecar.with_extension("");
    plain.is_file() && !released_earlier(&plain)
}

/// Whether `path` is a texture of a 1.x release, byte for byte.
fn released_earlier(path: &Path) -> bool {
    // `data` asks several times about each file.
    static KNOWN: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);
    let Some(&(_, bytes, hash)) = EARLIER.iter().find(|(name, ..)| path.file_name().is_some_and(|here| here == *name)) else {
        return false;
    };
    if !fs::metadata(path).is_ok_and(|metadata| metadata.len() == bytes) {
        return false;
    }
    let mut known = KNOWN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *known.get_or_insert_default().entry(path.to_owned()).or_insert_with(|| sha256(path, 0, bytes).is_ok_and(|here| here == hash))
}

/// Removes the 1.x textures whose successors, under other names, have arrived.
fn remove_renamed(textures: &Path) {
    for (old, new) in RENAMED {
        let old = textures.join(old);
        if textures.join(new).is_file() && released_earlier(&old) && fs::remove_file(&old).is_ok() {
            let _ = fs::remove_file(with_suffix(&old, ".json"));
        }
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
        Some((&"check", [])) => check(&manifest, &installed(&manifest, &data, &textures), &data, &textures),
        Some((&"check", names)) => check(&manifest, &chosen(names)?, &data, &textures),
        Some((&"remove", names)) if !names.is_empty() => remove(&manifest, &chosen(names)?, &data, &textures),
        _ => Err(USAGE.into()),
    }
}

const USAGE: &str = "usage: earth-native data [get [SET...] [--replace] | check [SET...] | remove SET...]";

/// How many files of a set are here.
fn here(manifest: &Manifest, set: &Set, data: &Path, textures: &Path) -> usize {
    set.files.iter().filter(|item| state(manifest, item, &item.target(data, textures)) != State::Missing).count()
}

/// The set that is here whole and takes the place of this one, which is not.
fn in_place_of<'a>(manifest: &'a Manifest, set: &Set, data: &Path, textures: &Path) -> Option<&'a Set> {
    let whole = |set: &Set| here(manifest, set, data, textures) == set.files.len();
    let shared = |other: &Set| other.files.iter().any(|x| set.files.iter().any(|y| x.path == y.path));
    if whole(set) {
        return None;
    }
    manifest.sets.iter().find(|other| other.name != set.name && shared(other) && whole(other))
}

/// The sets to check when none are named: those that were fetched, whole or
/// in part, or else all that belong here.
fn installed<'a>(manifest: &'a Manifest, data: &Path, textures: &Path) -> Vec<&'a Set> {
    let sets: Vec<&Set> = manifest
        .sets
        .iter()
        .filter(|set| here(manifest, set, data, textures) > 0 && in_place_of(manifest, set, data, textures).is_none())
        .collect();
    if sets.is_empty() { manifest.complete() } else { sets }
}

fn list(manifest: &Manifest, data: &Path, textures: &Path) {
    println!("Texture sets in {}", data.display());
    for set in &manifest.sets {
        let status = match here(manifest, set, data, textures) {
            _ if in_place_of(manifest, set, data, textures).is_some() => if set.instead_of.is_some() { "not needed" } else { "a lighter one" }.to_owned(),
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
            State::Theirs(_) if !replace && item.text.is_some() => {}
            State::Theirs(theirs) if !replace => kept.push(theirs),
            _ => wanted.push_back((item, target)),
        }
    }
    let total: u64 = wanted.iter().map(|(item, _)| item.bytes()).sum();
    if wanted.is_empty() {
        remove_renamed(textures);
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

    let (texts, files): (VecDeque<_>, VecDeque<_>) = wanted.into_iter().partition(|(item, _)| item.text.is_some());
    let queue = Mutex::new(files);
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
    let mut failures = failures.into_inner().unwrap();
    // The sidecars come last: until its texture is replaced, the one there
    // describes what is there.
    for (item, target) in texts {
        if !target.with_extension("").is_file() {
            if let Err(error) = install_text(item, &target) {
                failures.push(format!("{}: {error}", item.path));
            }
        }
    }
    if !failures.is_empty() {
        return Err(format!("{}\nRun the same command again: it continues where it stopped.", failures.join("\n")).into());
    }
    let _ = fs::remove_dir(&work);
    remove_renamed(textures);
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

fn install_text(item: &Item, target: &Path) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = with_suffix(target, ".new");
    fs::write(&temporary, item.text.as_deref().unwrap_or_default())?;
    fs::rename(&temporary, target)
}

fn install(manifest: &Manifest, item: &Item, target: &Path, url: &str, work: &Path, replace: bool, progress: &AtomicU64) -> Result<(), Fail> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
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
    if let Some(plain) = target.to_str().and_then(|name| name.strip_suffix(".zst")).map(Path::new) {
        // The texture of a 1.x release would win over ours.
        if released_earlier(plain) {
            fs::remove_file(plain)?;
        }
    }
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
                // Not there (22 with 404; 37 for a file://): asking again changes nothing.
                if output.status.code() == Some(37) || output.status.code() == Some(22) && last.contains("404") {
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
        if state(manifest, item, &target) == State::Here {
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

#[cfg(target_family = "wasm")]
fn free_space(_: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: a NUL-terminated path and a number the call fills in.
    let known = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(path.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
    };
    (known != 0).then_some(free)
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
    fn a_check_without_names_is_of_what_was_fetched() {
        let item = |path: &str, bytes| Item { path: path.into(), parts: vec![Part { asset: path.into(), bytes, sha256: String::new() }], text: None };
        let set = |name: &str, instead_of: Option<&str>, files| Set { name: name.into(), about: String::new(), instead_of: instead_of.map(Into::into), files };
        let manifest = Manifest { url: String::new(), sets: vec![
            set("base", None, vec![item("textures/moon", 1)]),
            set("earth", None, vec![item("textures/ground", 20), item("textures/relief", 10)]),
            set("light", Some("earth"), vec![item("textures/ground", 2)]),
        ] };
        let root = env::temp_dir().join(format!("earth-native-packs-installed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let textures = root.join("textures");
        fs::create_dir_all(&textures).unwrap();
        let names = || installed(&manifest, &root, &textures).iter().map(|set| set.name.clone()).collect::<Vec<_>>().join(" ");
        let write = |name: &str, bytes| fs::write(textures.join(name), vec![0u8; bytes]).unwrap();
        assert_eq!(names(), "base earth", "nothing here: all that belongs here is missing");
        write("moon", 1);
        write("ground", 2);
        assert_eq!(names(), "base light");
        write("ground", 20);
        assert_eq!(names(), "base earth", "an interrupted fetch is not whole");
        write("relief", 10);
        assert_eq!(names(), "base earth");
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
        check(&released, &sets, &data, &textures).unwrap();
        // Removing the set leaves it too.
        remove(&released, &sets, &data, &textures).unwrap();
        assert!(textures.join("mars.bc1").exists() && textures.join("mars.bc1.json").exists());
        get(&released, &sets, &data, &textures, true).unwrap();
        assert_eq!(fs::read(textures.join("mars.bc1.before-data")).unwrap(), b"mine");
        assert_eq!(fs::read(textures.join("mars.bc1.json.before-data")).unwrap(), b"[1]");
        assert_eq!(fs::read(textures.join("mars.bc1.json")).unwrap(), b"{}");
        assert!(textures.join("mars.bc1.zst").exists() && !textures.join("mars.bc1").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_texture_of_a_1x_release_makes_way() {
        if Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let (root, data, mut released) = release("earlier");
        let textures = data.join("textures");
        released.sets[0].files[1].path = "textures/cloud-empty.bgra.zst".into();
        released.sets[0].files[2].path = "textures/cloud-empty.bgra.json".into();
        fs::create_dir_all(&textures).unwrap();
        // The whole of that texture was 64 zero bytes.
        fs::write(textures.join("cloud-empty.bgra"), [0u8; 64]).unwrap();
        fs::write(textures.join("cloud-empty.bgra.json"), b"[1]").unwrap();
        let sets = released.complete();
        assert!(check(&released, &sets, &data, &textures).is_err());
        get(&released, &sets, &data, &textures, false).unwrap();
        assert!(!textures.join("cloud-empty.bgra").exists() && textures.join("cloud-empty.bgra.zst").exists());
        assert_eq!(fs::read(textures.join("cloud-empty.bgra.json")).unwrap(), b"{}");
        check(&released, &sets, &data, &textures).unwrap();
        // One changed byte makes it somebody's own.
        let mut edited = [0u8; 64];
        edited[5] = 1;
        fs::create_dir_all(data.join("edited")).unwrap();
        fs::write(data.join("edited/cloud-empty.bgra"), edited).unwrap();
        assert!(!released_earlier(&data.join("edited/cloud-empty.bgra")));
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
