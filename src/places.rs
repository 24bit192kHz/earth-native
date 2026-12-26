//! Offline gazetteer: place-name search, nearest place, region lookup and a
//! "what is here" summary for a latitude/longitude pair.
//!
//! Reads the files described in SPEC section 3:
//!   places.tsv   UTF-8, tab separated, first line is a header. Columns:
//!                name ascii alt kind lat lon pop cc country admin1 tz rank view_alt_km
//!   regions.u16  little-endian u16 grid, 4096 x 2048, row 0 = 90 N, col 0 = 180 W,
//!                pixel centres. Value 0 = unknown, otherwise an id in regions.tsv.
//!   regions.tsv  `id kind name cc` (kind: country, ocean or sea)
//!
//! Conventions: latitude and longitude are decimal degrees (f64), distances
//! are kilometres (f32 at the public API). Standard library only.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Width and height of the region grid in pixels (equirectangular).
pub const REGION_W: usize = 4096;
pub const REGION_H: usize = 2048;

/// Mean Earth radius in km, used for every great-circle distance.
const EARTH_RADIUS_KM: f64 = 6371.0;
/// How far away a city may be and still describe the area under the camera.
const NEAR_KM: f64 = 300.0;

/// The nearest-place index uses square cells of this many degrees.
const CELL_DEG: f64 = 1.0;
const CELLS_LAT: usize = 180;
const CELLS_LON: usize = 360;

// Match tier scores for `search`. Tiers 1 to 4 are at least one point apart,
// and the rank term adds at most 0.5, so rank never lifts a place over a
// higher tier. The two fuzzy tiers are only 0.1 apart, so rank can reorder
// a distance-1 match against a distance-2 match.
const TIER_EXACT: f32 = 4.0;
const TIER_PREFIX: f32 = 3.0;
const TIER_WORD: f32 = 2.0;
const TIER_SUBSTRING: f32 = 1.0;
const TIER_FUZZY_1: f32 = 0.25;
const TIER_FUZZY_2: f32 = 0.15;

/// One row of places.tsv.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub ascii: String,
    pub alt: Vec<String>,
    pub kind: String,
    pub lat: f64,
    pub lon: f64,
    pub pop: u64,
    pub cc: String,
    pub country: String,
    pub admin1: String,
    pub tz: String,
    /// Importance, 0..1.
    pub rank: f32,
    /// Suggested camera altitude to frame the place, km.
    pub view_alt_km: f32,
}

/// One row of regions.tsv.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub id: u16,
    pub kind: String,
    pub name: String,
    pub cc: String,
}

/// UTC offset in hours of an IANA zone at a moment (any year: DST and
/// historical rules from the system tz database), or None for an unknown zone.
pub fn utc_offset_hours(tz: &str, unix: f64) -> Option<f32> {
    if tz.is_empty() || !unix.is_finite() {
        return None;
    }
    let zone = jiff::tz::TimeZone::get(tz).ok()?;
    let moment = jiff::Timestamp::from_second(unix.floor().clamp(-377_705_116_800.0, 253_402_207_199.0) as i64).ok()?;
    Some(zone.to_offset(moment).seconds() as f32 / 3600.0)
}

/// Summary of a location, as used by the `Here` object in SPEC section 2.
#[derive(Clone, Debug, PartialEq)]
pub struct Describe {
    /// Name of the chosen nearby place, if one lies within the search radius.
    pub place: Option<String>,
    /// Distance to `place`. When `place` is None, the distance to the nearest
    /// place in the whole gazetteer (infinity if there are no places).
    pub place_km: f32,
    /// With no place in the view's radius, the city or town that best
    /// describes the area (within `NEAR_KM`), and how far it is.
    pub near: Option<(String, f32)>,
    /// Name of the region under the point, if the grid knows it.
    pub region: Option<String>,
    /// "sea" over an ocean or sea region, otherwise "land".
    pub kind: &'static str,
    /// ISO country code. Empty over water.
    pub cc: String,
    /// IANA time zone of the chosen place, or empty.
    pub tz: String,
}

/// The loaded gazetteer. Build it once with `Gazetteer::load` and reuse it.
pub struct Gazetteer {
    places: Vec<Place>,
    /// Searchable spellings (name, ascii and each alt), normalised, sorted by text.
    keys: Vec<Key>,
    /// Every later word of every key, as (key, byte offset), sorted by the
    /// key's text from that word on: word-start matches by binary search.
    words: Vec<(u32, u32)>,
    /// Keys the slow substring and typo scans visit: the own names of places
    /// that matter (rank >= 0.15) and every spelling of major ones (>= 0.5),
    /// so a keystroke never scans all ~500 000 spellings.
    scan: Vec<u32>,
    /// Places bucketed by 1-degree cell, row-major, for `nearest` and `within_km`.
    cells: Vec<Vec<u32>>,
    /// Region id per pixel, row-major, or None when regions.u16 is absent.
    region_grid: Option<Vec<u16>>,
    regions: HashMap<u16, Region>,
    skipped_lines: usize,
}

/// One searchable spelling of a place.
struct Key {
    text: String,
    place: u32,
    arabic: bool,
    /// The place's own name or its ASCII form (not an alternate name).
    primary: bool,
}

impl Gazetteer {
    /// Loads places.tsv and, when present, regions.u16 and regions.tsv from `dir`.
    ///
    /// places.tsv is required and must contain at least one usable row.
    /// Malformed rows (missing or non-numeric lat/lon) are skipped and counted
    /// in `skipped_lines`. A regions.u16 file that is the wrong size is an error.
    /// regions.u16 without regions.tsv is also an error. If both are absent,
    /// `region_at` returns None.
    pub fn load(dir: &Path) -> Result<Gazetteer, String> {
        let places_path = dir.join("places.tsv");
        let text = fs::read_to_string(&places_path)
            .map_err(|e| format!("{}: {e}", places_path.display()))?;
        let (places, skipped) = parse_places(&text);
        if places.is_empty() {
            return Err(format!("{}: no usable place rows", places_path.display()));
        }

        let grid_path = dir.join("regions.u16");
        let (region_grid, regions) = if grid_path.exists() {
            let bytes = fs::read(&grid_path).map_err(|e| format!("{}: {e}", grid_path.display()))?;
            let want = REGION_W * REGION_H * 2;
            if bytes.len() != want {
                return Err(format!(
                    "{}: expected {want} bytes, found {}",
                    grid_path.display(),
                    bytes.len()
                ));
            }
            let grid: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            let tsv_path = dir.join("regions.tsv");
            let table = fs::read_to_string(&tsv_path)
                .map_err(|e| format!("{}: {e}", tsv_path.display()))?;
            (Some(grid), parse_regions(&table))
        } else {
            (None, HashMap::new())
        };

        Ok(Gazetteer::build(places, skipped, region_grid, regions))
    }

    fn build(
        places: Vec<Place>,
        skipped_lines: usize,
        region_grid: Option<Vec<u16>>,
        regions: HashMap<u16, Region>,
    ) -> Gazetteer {
        let mut keys = Vec::new();
        for (idx, p) in places.iter().enumerate() {
            let mut seen: HashSet<String> = HashSet::new();
            let spellings = std::iter::once(p.name.as_str())
                .chain(std::iter::once(p.ascii.as_str()))
                .chain(p.alt.iter().map(String::as_str));
            for (n, raw) in spellings.enumerate() {
                let text = normalize(raw);
                if text.is_empty() || !seen.insert(text.clone()) {
                    continue;
                }
                let arabic = has_arabic(&text);
                keys.push(Key { text, place: idx as u32, arabic, primary: n < 2 });
            }
        }
        keys.sort_unstable_by(|a, b| a.text.cmp(&b.text).then(a.place.cmp(&b.place)));
        let mut words = Vec::new();
        for (k, key) in keys.iter().enumerate() {
            let mut previous_alnum = true;
            for (offset, c) in key.text.char_indices() {
                if offset > 0 && !previous_alnum && c.is_alphanumeric() {
                    words.push((k as u32, offset as u32));
                }
                previous_alnum = c.is_alphanumeric();
            }
        }
        words.sort_unstable_by(|a, b| keys[a.0 as usize].text[a.1 as usize..].cmp(&keys[b.0 as usize].text[b.1 as usize..]));
        let scan = keys.iter().enumerate()
            .filter(|(_, k)| {
                let rank = places[k.place as usize].rank;
                rank >= 0.5 || (k.primary && rank >= 0.15)
            })
            .map(|(i, _)| i as u32)
            .collect();

        let mut cells = vec![Vec::new(); CELLS_LAT * CELLS_LON];
        for (idx, p) in places.iter().enumerate() {
            let (i, j) = cell_of(p.lat, p.lon);
            cells[i * CELLS_LON + j].push(idx as u32);
        }

        Gazetteer { places, keys, words, scan, cells, region_grid, regions, skipped_lines }
    }

    /// Default gazetteer directory: $EARTH_NATIVE_PLACES_DIR, else
    /// ~/.local/share/earth-native/places.
    pub fn default_dir() -> PathBuf {
        if let Some(p) = std::env::var_os("EARTH_NATIVE_PLACES_DIR") {
            return PathBuf::from(p);
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".local/share/earth-native/places")
    }

    /// Number of usable places.
    pub fn len(&self) -> usize {
        self.places.len()
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    pub fn places(&self) -> &[Place] {
        &self.places
    }

    /// Number of places.tsv lines that were skipped as malformed.
    pub fn skipped_lines(&self) -> usize {
        self.skipped_lines
    }

    /// True when regions.u16 was loaded.
    pub fn has_regions(&self) -> bool {
        self.region_grid.is_some()
    }

    /// Finds places whose name, ascii name or any alternate name matches
    /// `query`. Matching ignores case, accents and Arabic diacritics.
    ///
    /// Match tiers, best first: exact, prefix, word start (or a match after a
    /// space or punctuation), substring, then typo tolerance (edit distance 1
    /// for queries of up to 5 characters, 2 for longer ones; queries shorter
    /// than 4 characters get no typo matching, since short words would match
    /// too much). Within a tier, places with a higher `rank` come first, then
    /// larger `pop`.
    ///
    /// Returns at most `limit` pairs of (score, place), best first. The score
    /// is the tier value plus half the rank, so higher is better.
    pub fn search(&self, query: &str, limit: usize) -> Vec<(f32, &Place)> {
        let q = normalize(query);
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut best: HashMap<u32, f32> = HashMap::new();

        // Tiers 1 and 2: exact and prefix. Keys are sorted, so the run of
        // keys that start with the query is found by binary search.
        let start = self.keys.partition_point(|k| k.text.as_str() < q.as_str());
        for k in &self.keys[start..] {
            if !k.text.starts_with(q.as_str()) {
                break;
            }
            let tier = if k.text == q { TIER_EXACT } else { TIER_PREFIX };
            raise(&mut best, k.place, tier);
        }

        // Tier 3: a later word of a spelling starts with the query.
        let suffix = |w: &(u32, u32)| &self.keys[w.0 as usize].text[w.1 as usize..];
        let start = self.words.partition_point(|w| suffix(w) < q.as_str());
        for w in &self.words[start..] {
            if !suffix(w).starts_with(q.as_str()) {
                break;
            }
            raise(&mut best, self.keys[w.0 as usize].place, TIER_WORD);
        }

        // Tier 4: substring, only when the higher tiers did not fill the
        // list (a lower tier never outranks a higher one).
        if best.len() < limit {
            for &i in &self.scan {
                let k = &self.keys[i as usize];
                if best.get(&k.place).map_or(false, |&s| s >= TIER_WORD) {
                    continue;
                }
                if let Some(tier) = word_or_substring(&k.text, &q) {
                    raise(&mut best, k.place, tier);
                }
            }
        }

        // Tier 5: typo tolerance. Only Arabic keys are compared with an
        // Arabic query, and only Latin keys with a Latin one.
        let qlen = q.chars().count();
        if best.len() < limit && qlen >= 4 {
            let max_d = if qlen <= 5 { 1 } else { 2 };
            let qc: Vec<char> = q.chars().collect();
            let q_arabic = has_arabic(&q);
            let mut scratch = FuzzyScratch::default();
            for &i in &self.scan {
                let k = &self.keys[i as usize];
                if k.arabic != q_arabic || best.contains_key(&k.place) {
                    continue;
                }
                if let Some(d) = fuzzy_distance(&qc, &k.text, max_d, &mut scratch) {
                    raise(&mut best, k.place, if d == 1 { TIER_FUZZY_1 } else { TIER_FUZZY_2 });
                }
            }
        }

        let mut hits: Vec<(f32, u32)> = best
            .into_iter()
            .map(|(p, tier)| {
                let rank = self.places[p as usize].rank.clamp(0.0, 1.0);
                (tier + 0.5 * rank, p)
            })
            .collect();
        hits.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| self.places[b.1 as usize].pop.cmp(&self.places[a.1 as usize].pop))
                .then_with(|| a.1.cmp(&b.1))
        });
        // Typo matches only when nothing spelled right was found: "jeddah"
        // should not list a region whose Bengali name is two edits away.
        if hits.first().is_some_and(|h| h.0 >= TIER_SUBSTRING) {
            hits.retain(|h| h.0 >= TIER_SUBSTRING);
        }
        hits.truncate(limit);
        hits.into_iter()
            .map(|(score, p)| (score, &self.places[p as usize]))
            .collect()
    }

    /// The place closest to (lat, lon) within `max_km`, with its distance in km.
    /// Returns None when no place is that close, or when `max_km` is negative or NaN.
    pub fn nearest(&self, lat: f64, lon: f64, max_km: f32) -> Option<(&Place, f32)> {
        if !lat.is_finite() || !lon.is_finite() || !(max_km >= 0.0) {
            return None;
        }
        self.nearest_index(lat, lon, max_km as f64)
            .map(|(p, km)| (&self.places[p as usize], km as f32))
    }

    /// Region under (lat, lon), or None when the grid has no region there, the
    /// grid is absent, or the id is not in regions.tsv.
    pub fn region_at(&self, lat: f64, lon: f64) -> Option<&Region> {
        let grid = self.region_grid.as_ref()?;
        if !lat.is_finite() || !lon.is_finite() {
            return None;
        }
        let id = grid[region_row(lat) * REGION_W + region_col(lon)];
        if id == 0 {
            None
        } else {
            self.regions.get(&id)
        }
    }

    /// Summary of what is at (lat, lon). `view_km` is the visible width of the
    /// view. The search radius is clamp(view_km * 0.05, 15, 300) km.
    ///
    /// Among the places inside that radius, the one with the best
    /// `rank - 0.5 * distance / radius` is chosen, so an important place can
    /// win over a slightly nearer minor one.
    pub fn describe(&self, lat: f64, lon: f64, view_km: f32) -> Describe {
        let view = if view_km.is_finite() { view_km.max(0.0) } else { 0.0 };
        let radius_km = (view * 0.05).clamp(15.0, 300.0) as f64;
        let region = self.region_at(lat, lon);

        let (place, place_km): (Option<&Place>, f32) = match self.best_within(lat, lon, radius_km) {
            Some((idx, km)) => (Some(&self.places[idx as usize]), km),
            None => {
                let km = self
                    .nearest_index(lat, lon, f64::INFINITY)
                    .map_or(f32::INFINITY, |(_, d)| d as f32);
                (None, km)
            }
        };

        let near = if place.is_none() { self.best_town_within(lat, lon, NEAR_KM) } else { None };

        let sea = region.map_or(false, |r| is_sea_kind(&r.kind));
        let kind: &'static str = if sea { "sea" } else { "land" };
        let cc = match region {
            Some(_) if sea => String::new(),
            Some(r) if !r.cc.is_empty() => r.cc.clone(),
            _ => place.map(|p| p.cc.clone()).unwrap_or_default(),
        };
        let tz = place.map(|p| p.tz.clone()).unwrap_or_default();

        Describe {
            place: place.map(|p| p.name.clone()),
            place_km,
            near,
            region: region.map(|r| r.name.clone()),
            kind,
            cc,
            tz,
        }
    }

    /// Closest place within `max_km`, as (index, km). Scans latitude bands
    /// outward from the query point and stops once a band is too far away
    /// to hold anything closer than the best place found so far.
    fn nearest_index(&self, lat: f64, lon: f64, max_km: f64) -> Option<(u32, f64)> {
        let (ci, _) = cell_of(lat, lon);
        let mut best: Option<(u32, f64)> = None;
        for k in 0..CELLS_LAT {
            let limit = best.map_or(max_km, |(_, d)| d);
            if band_min_km(k) > limit {
                break;
            }
            for row in band_rows(ci, k) {
                for col in 0..CELLS_LON {
                    for &p in &self.cells[row * CELLS_LON + col] {
                        let pl = &self.places[p as usize];
                        let d = great_circle_km(lat, lon, pl.lat, pl.lon);
                        if d <= max_km && best.map_or(true, |(_, bd)| d < bd) {
                            best = Some((p, d));
                        }
                    }
                }
            }
        }
        best
    }

    /// Every place within `radius_km`, as (index, km).
    fn within_km(&self, lat: f64, lon: f64, radius_km: f64) -> Vec<(u32, f64)> {
        let (ci, _) = cell_of(lat, lon);
        let mut out = Vec::new();
        for k in 0..CELLS_LAT {
            if band_min_km(k) > radius_km {
                break;
            }
            for row in band_rows(ci, k) {
                for col in 0..CELLS_LON {
                    for &p in &self.cells[row * CELLS_LON + col] {
                        let pl = &self.places[p as usize];
                        let d = great_circle_km(lat, lon, pl.lat, pl.lon);
                        if d <= radius_km {
                            out.push((p, d));
                        }
                    }
                }
            }
        }
        out
    }

    /// The place inside `radius_km` with the best rank-minus-distance score.
    /// The city or town with the best `rank - 0.5 * distance / radius`, so a
    /// big city a little further away beats a village next door. Regions and
    /// other non-settlements are left out: "near Medina Region" says nothing.
    fn best_town_within(&self, lat: f64, lon: f64, radius_km: f64) -> Option<(String, f32)> {
        let mut best: Option<(f64, u32, f64)> = None;
        for (idx, km) in self.within_km(lat, lon, radius_km) {
            let place = &self.places[idx as usize];
            if !matches!(place.kind.as_str(), "city" | "town" | "capital") {
                continue;
            }
            let score = place.rank as f64 - 0.5 * km / radius_km;
            if best.map_or(true, |(s, _, _)| score > s) {
                best = Some((score, idx, km));
            }
        }
        best.map(|(_, idx, km)| (self.places[idx as usize].name.clone(), km as f32))
    }

    fn best_within(&self, lat: f64, lon: f64, radius_km: f64) -> Option<(u32, f32)> {
        let mut best: Option<(f64, u32, f64)> = None;
        for (idx, km) in self.within_km(lat, lon, radius_km) {
            let score = self.places[idx as usize].rank as f64 - 0.5 * km / radius_km;
            if best.map_or(true, |(s, _, _)| score > s) {
                best = Some((score, idx, km));
            }
        }
        best.map(|(_, idx, km)| (idx, km as f32))
    }
}

/// Adds `score` to the place's entry, keeping the best tier it has reached.
fn raise(best: &mut HashMap<u32, f32>, place: u32, score: f32) {
    let entry = best.entry(place).or_insert(0.0);
    if score > *entry {
        *entry = score;
    }
}

/// Word-start or substring tier for a normalised key, or None if the query
/// does not occur in it. A match counts as a word start when it begins the
/// key or follows a non-alphanumeric character.
fn word_or_substring(key: &str, q: &str) -> Option<f32> {
    let mut found = false;
    for (idx, _) in key.match_indices(q) {
        let starts_word = key[..idx]
            .chars()
            .next_back()
            .map_or(true, |c| !c.is_alphanumeric());
        if starts_word {
            return Some(TIER_WORD);
        }
        found = true;
    }
    found.then_some(TIER_SUBSTRING)
}

/// Smallest edit distance between the query and the whole key or any of its
/// words, if it is at most `max_d`. Keys are normalised, so words are split on
/// single spaces.
fn fuzzy_distance(
    q: &[char],
    key: &str,
    max_d: usize,
    scratch: &mut FuzzyScratch,
) -> Option<usize> {
    let FuzzyScratch { cand, prev, cur } = scratch;
    let mut best: Option<usize> = None;
    for word in std::iter::once(key).chain(key.split(' ')) {
        cand.clear();
        cand.extend(word.chars());
        if let Some(d) = bounded_levenshtein(q, cand, max_d, prev, cur) {
            if best.map_or(true, |b| d < b) {
                best = Some(d);
            }
        }
    }
    best
}

/// Reusable buffers for `fuzzy_distance`, so the typo scan does not allocate
/// per key.
#[derive(Default)]
struct FuzzyScratch {
    cand: Vec<char>,
    prev: Vec<usize>,
    cur: Vec<usize>,
}

/// Levenshtein distance between `a` and `b` if it is at most `max_d`, else None.
/// Stops as soon as a whole row of the DP table exceeds `max_d`, because no
/// later row can come back under it.
fn bounded_levenshtein(
    a: &[char],
    b: &[char],
    max_d: usize,
    prev: &mut Vec<usize>,
    cur: &mut Vec<usize>,
) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max_d {
        return None;
    }
    prev.clear();
    prev.extend(0..=b.len());
    cur.clear();
    cur.resize(b.len() + 1, 0);
    for i in 1..=a.len() {
        cur[0] = i;
        let mut row_min = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            let v = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
            cur[j] = v;
            row_min = row_min.min(v);
        }
        if row_min > max_d {
            return None;
        }
        std::mem::swap(prev, cur);
    }
    let d = prev[b.len()];
    (d <= max_d).then_some(d)
}

/// Normalises text for matching: lowercase, accents and Arabic diacritics
/// removed, every other punctuation mark turned into a space, and runs of
/// spaces collapsed. Arabic letters are kept as they are.
pub fn normalize(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        push_folded(c, &mut folded);
    }
    let mut out = String::with_capacity(folded.len());
    for word in folded.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn push_folded(c: char, out: &mut String) {
    // Arabic harakat, superscript alef and tatweel carry no letter: drop them.
    if ('\u{064B}'..='\u{065F}').contains(&c) || c == '\u{0670}' || c == '\u{0640}' {
        return;
    }
    // Latin combining marks (from decomposed accents) are dropped too.
    if ('\u{0300}'..='\u{036F}').contains(&c) {
        return;
    }
    if !c.is_alphanumeric() {
        out.push(' ');
        return;
    }
    for lc in c.to_lowercase() {
        let mapped: &str = match lc {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'ç' | 'ć' | 'č' | 'ĉ' | 'ċ' => "c",
            'ď' | 'đ' => "d",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
            'ğ' | 'ģ' | 'ĝ' | 'ġ' => "g",
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
            'ł' | 'ľ' | 'ĺ' => "l",
            'ñ' | 'ń' | 'ň' | 'ņ' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
            'ŕ' | 'ř' => "r",
            'ś' | 'š' | 'ş' | 'ș' => "s",
            'ť' | 'ţ' | 'ț' => "t",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
            'ý' | 'ÿ' => "y",
            'ź' | 'ż' | 'ž' => "z",
            'ß' => "ss",
            'æ' => "ae",
            'œ' => "oe",
            'أ' | 'إ' | 'آ' | 'ٱ' => "ا",
            'ى' => "ي",
            _ => {
                out.push(lc);
                continue;
            }
        };
        out.push_str(mapped);
    }
}

fn has_arabic(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{0600}'..='\u{06FF}').contains(&c)
            || ('\u{0750}'..='\u{077F}').contains(&c)
            || ('\u{08A0}'..='\u{08FF}').contains(&c)
            || ('\u{FB50}'..='\u{FDFF}').contains(&c)
            || ('\u{FE70}'..='\u{FEFF}').contains(&c)
    })
}

fn is_sea_kind(kind: &str) -> bool {
    // Water of any kind ("sea" in the Here object means water).
    kind == "ocean" || kind == "sea" || kind == "lake"
}

pub(crate) fn parse_places(text: &str) -> (Vec<Place>, usize) {
    let mut places = Vec::new();
    let mut skipped = 0;
    for (n, line) in text.lines().enumerate() {
        if n == 0 || line.trim().is_empty() {
            continue; // header, or blank line
        }
        match parse_place_line(line) {
            Some(p) => places.push(p),
            None => skipped += 1,
        }
    }
    (places, skipped)
}

/// Parses one places.tsv row. Missing trailing columns take defaults. Returns
/// None when the name is empty or lat/lon are missing or not numbers.
fn parse_place_line(line: &str) -> Option<Place> {
    let f: Vec<&str> = line.split('\t').map(str::trim).collect();
    let field = |i: usize| f.get(i).copied().unwrap_or("");

    let name = field(0);
    if name.is_empty() {
        return None;
    }
    let lat: f64 = field(4).parse().ok()?;
    let lon: f64 = field(5).parse().ok()?;
    if !lat.is_finite() || !lon.is_finite() || lat.abs() > 90.0 {
        return None;
    }
    let ascii = if field(1).is_empty() { name } else { field(1) };
    let alt = field(2)
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let rank = field(11)
        .parse::<f32>()
        .ok()
        .filter(|r| r.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let view_alt_km = field(12)
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);

    Some(Place {
        name: name.to_string(),
        ascii: ascii.to_string(),
        alt,
        kind: field(3).to_lowercase(),
        lat,
        lon: wrap_lon(lon),
        pop: field(6).parse().unwrap_or(0),
        cc: field(7).to_uppercase(),
        country: field(8).to_string(),
        admin1: field(9).to_string(),
        tz: field(10).to_string(),
        rank,
        view_alt_km,
    })
}

/// Parses regions.tsv. Lines that are not `id kind name [cc]` are ignored, so
/// a header line is skipped automatically.
pub(crate) fn parse_regions(text: &str) -> HashMap<u16, Region> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        if f.len() < 3 {
            continue;
        }
        let Ok(id) = f[0].parse::<u16>() else {
            continue;
        };
        out.insert(
            id,
            Region {
                id,
                kind: f[1].to_lowercase(),
                name: f[2].to_string(),
                cc: f.get(3).copied().unwrap_or("").to_uppercase(),
            },
        );
    }
    out
}

/// Maps a longitude to [-180, 180).
fn wrap_lon(lon: f64) -> f64 {
    (lon + 180.0).rem_euclid(360.0) - 180.0
}

/// Nearest-place index cell for a point, clamped to the grid.
fn cell_of(lat: f64, lon: f64) -> (usize, usize) {
    let i = (lat + 90.0).floor().clamp(0.0, (CELLS_LAT - 1) as f64) as usize;
    let j = (wrap_lon(lon) + 180.0).floor().clamp(0.0, (CELLS_LON - 1) as f64) as usize;
    (i, j)
}

/// Lower bound, in km, on the distance from a point to any cell `k` latitude
/// bands away. The point sits inside its own band, so a band k away is at
/// least k-1 whole cells away in latitude, whatever its longitude.
fn band_min_km(k: usize) -> f64 {
    k.saturating_sub(1) as f64 * CELL_DEG.to_radians() * EARTH_RADIUS_KM
}

/// Latitude rows exactly `k` bands away from row `ci` (one or two rows).
fn band_rows(ci: usize, k: usize) -> Vec<usize> {
    if k == 0 {
        return vec![ci];
    }
    let mut rows = Vec::with_capacity(2);
    if ci >= k {
        rows.push(ci - k);
    }
    if ci + k < CELLS_LAT {
        rows.push(ci + k);
    }
    rows
}

fn great_circle_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * a.clamp(0.0, 1.0).sqrt().asin()
}

/// Pixel row for a latitude (row 0 = 90 N).
fn region_row(lat: f64) -> usize {
    let y = (90.0 - lat) / 180.0 * REGION_H as f64;
    (y.floor().max(0.0) as usize).min(REGION_H - 1)
}

/// Pixel column for a longitude (col 0 = 180 W).
fn region_col(lon: f64) -> usize {
    let x = (lon + 180.0).rem_euclid(360.0) / 360.0 * REGION_W as f64;
    (x.floor().max(0.0) as usize).min(REGION_W - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    #[test]
    fn utc_offsets_follow_the_zone_and_the_date() {
        assert_eq!(utc_offset_hours("Asia/Riyadh", 1_794_055_000.0), Some(3.0));
        // Berlin: CET in January, CEST in July (2027, past any table end).
        assert_eq!(utc_offset_hours("Europe/Berlin", 1_800_000_000.0), Some(1.0)); // 2027-01-15
        assert_eq!(utc_offset_hours("Europe/Berlin", 1_814_000_000.0), Some(2.0));
        assert_eq!(utc_offset_hours("Asia/Kolkata", 0.0), Some(5.5));
        assert_eq!(utc_offset_hours("Not/AZone", 0.0), None);
        assert_eq!(utc_offset_hours("", 0.0), None);
    }
    use std::time::{Duration, Instant};

    /// Fixture places. Fields are separated by ';' and turned into tabs.
    const PLACE_TSV: &str = "name;ascii;alt;kind;lat;lon;pop;cc;country;admin1;tz;rank;view_alt_km
Jeddah;Jeddah;Jiddah|جدة|جدّة|Jedda;city;21.5433;39.1728;4700000;SA;Saudi Arabia;Makkah;Asia/Riyadh;0.6;420
Riyadh;Riyadh;الرياض|Ar Riyad;capital;24.6877;46.7219;7000000;SA;Saudi Arabia;Riyadh;Asia/Riyadh;0.9;420
Paris;Paris;Parigi|باريس;capital;48.8566;2.3522;2100000;FR;France;Ile-de-France;Europe/Paris;0.95;420
Parana;Parana;;town;-31.7319;-60.5238;250000;AR;Argentina;Entre Rios;America/Argentina/Cordoba;0.3;420
Zürich;Zurich;Zuerich;city;47.3769;8.5417;420000;CH;Switzerland;Zurich;Europe/Zurich;0.7;420
Chicago;Chicago;;city;41.8781;-87.6298;2700000;US;United States;Illinois;America/Chicago;0.8;420
Kuwait City;Kuwait City;Al Kuwayt;city;29.3759;47.9774;3000000;KW;Kuwait;Al Asimah;Asia/Kuwait;0.7;420
Red Sea;Red Sea;البحر الأحمر;sea;20.0;38.5;0;;;;;0.5;2000
Broken;Broken;;city;not-a-number;0;0;XX;;;;0.1;420
";

    const REGION_TSV: &str = "id\tkind\tname\tcc
1\tcountry\tSaudi Arabia\tSA
2\tsea\tRed Sea\t
3\tocean\tPacific Ocean\t
4\tcountry\tFrance\tFR
";

    /// Writes a fixture gazetteer under the temp dir, loads it and removes it.
    fn fixture(name: &str, with_regions: bool) -> Gazetteer {
        let dir = std::env::temp_dir().join(format!("earth-native-places-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("places.tsv"), PLACE_TSV.replace(';', "\t")).unwrap();
        if with_regions {
            let mut grid = vec![0u16; REGION_W * REGION_H];
            // Painted in order, so later boxes overwrite earlier ones.
            paint(&mut grid, -10.0, 10.0, -170.0, -150.0, 3); // Pacific Ocean
            paint(&mut grid, 14.0, 30.0, 32.0, 39.0, 2); // Red Sea
            paint(&mut grid, 16.0, 32.0, 39.0, 56.0, 1); // Saudi Arabia
            paint(&mut grid, 42.0, 51.0, -5.0, 8.0, 4); // France
            let bytes: Vec<u8> = grid.iter().flat_map(|v| v.to_le_bytes()).collect();
            fs::write(dir.join("regions.u16"), bytes).unwrap();
            fs::write(dir.join("regions.tsv"), REGION_TSV).unwrap();
        }
        let gazetteer = Gazetteer::load(&dir).expect("load fixture");
        fs::remove_dir_all(&dir).unwrap();
        gazetteer
    }

    fn paint(grid: &mut [u16], lat_s: f64, lat_n: f64, lon_w: f64, lon_e: f64, id: u16) {
        for r in region_row(lat_n)..=region_row(lat_s) {
            for c in region_col(lon_w)..=region_col(lon_e) {
                grid[r * REGION_W + c] = id;
            }
        }
    }

    /// The fixture gazetteer with regions, loaded once and shared by the tests.
    fn gaz() -> &'static Gazetteer {
        static G: OnceLock<Gazetteer> = OnceLock::new();
        G.get_or_init(|| fixture("main", true))
    }

    fn names(hits: &[(f32, &Place)]) -> Vec<String> {
        hits.iter().map(|(_, p)| p.name.clone()).collect()
    }

    #[test]
    fn load_skips_header_and_bad_rows() {
        let g = gaz();
        assert_eq!(g.len(), 8);
        assert_eq!(g.skipped_lines(), 1);
        assert!(g.has_regions());
    }

    #[test]
    fn load_missing_dir_is_an_error() {
        let dir = std::env::temp_dir().join("earth-native-places-test/does_not_exist");
        assert!(Gazetteer::load(&dir).is_err());
    }

    #[test]
    fn load_without_region_files_still_searches() {
        let g = fixture("no_regions", false);
        assert!(!g.has_regions());
        assert!(g.region_at(21.5, 39.2).is_none());
        assert_eq!(names(&g.search("jed", 3)), vec!["Jeddah"]);
    }

    #[test]
    fn search_prefix_orders_by_rank() {
        // "par" matches Paris (rank 0.95) and Parana (rank 0.3) as prefixes.
        let hits = gaz().search("par", 5);
        assert_eq!(names(&hits), vec!["Paris", "Parana"]);
        assert!(hits[0].0 > hits[1].0);
    }

    #[test]
    fn search_prefix_on_alt_name() {
        let hits = gaz().search("jed", 5);
        assert_eq!(names(&hits), vec!["Jeddah"]);
    }

    #[test]
    fn search_exact_beats_prefix() {
        let hits = gaz().search("chicago", 5);
        assert_eq!(names(&hits), vec!["Chicago"]);
        assert!(hits[0].0 >= TIER_EXACT);
    }

    #[test]
    fn search_word_start_inside_multiword_name() {
        // "city" starts a word inside "Kuwait City" only.
        let hits = gaz().search("city", 10);
        assert_eq!(names(&hits)[0], "Kuwait City");
        assert_eq!(hits.len(), 1);
        assert_eq!(names(&gaz().search("kuwait", 5)), vec!["Kuwait City"]);
    }

    #[test]
    fn search_ignores_case_and_accents() {
        assert_eq!(names(&gaz().search("ZÜRICH", 5)), vec!["Zürich"]);
        assert_eq!(names(&gaz().search("zuerich", 5)), vec!["Zürich"]);
        assert_eq!(names(&gaz().search("Zurich", 5)), vec!["Zürich"]);
    }

    #[test]
    fn search_arabic_names() {
        assert_eq!(names(&gaz().search("الرياض", 5)), vec!["Riyadh"]);
        assert_eq!(names(&gaz().search("باريس", 5)), vec!["Paris"]);
        assert_eq!(names(&gaz().search("جدة", 5)), vec!["Jeddah"]);
        // Diacritics in the query (shadda) are ignored.
        assert_eq!(names(&gaz().search("جدّة", 5)), vec!["Jeddah"]);
    }

    #[test]
    fn search_typo_tolerance() {
        // One missing letter in a 5-character query, one in a 6-character query.
        assert_eq!(names(&gaz().search("jeddh", 5)), vec!["Jeddah"]);
        assert_eq!(names(&gaz().search("chicgo", 5)), vec!["Chicago"]);
        assert_eq!(names(&gaz().search("parris", 5))[0], "Paris");
    }

    #[test]
    fn search_empty_and_limit() {
        assert!(gaz().search("", 5).is_empty());
        assert!(gaz().search("   ", 5).is_empty());
        assert!(gaz().search("a", 0).is_empty());
        assert!(gaz().search("a", 2).len() <= 2);
    }

    #[test]
    fn near_names_a_settlement_only_when_no_place_is_in_range() {
        let g = gaz();
        // On Jeddah: it is the place, so there is no separate "near".
        let on = g.describe(21.5433, 39.1728, 100.0);
        assert_eq!(on.place.as_deref(), Some("Jeddah"));
        assert!(on.near.is_none());
        // 1.5 degrees north of Jeddah (167 km): outside the view's radius, within NEAR_KM.
        let off = g.describe(23.0433, 39.1728, 100.0);
        assert!(off.place.is_none());
        let (name, km) = off.near.expect("a town within NEAR_KM");
        assert_eq!(name, "Jeddah");
        assert!((km - 167.0).abs() < 2.0, "{km}");
        // Mid-Pacific: nothing to name.
        assert!(g.describe(0.0, -140.0, 100.0).near.is_none());
    }

    #[test]
    fn nearest_fixture_points() {
        let (p, d) = gaz().nearest(21.50, 39.20, 50.0).expect("Jeddah in range");
        assert_eq!(p.name, "Jeddah");
        assert!(d < 10.0);
        assert!(gaz().nearest(-40.0, 150.0, 100.0).is_none());
        let (p, _) = gaz().nearest(48.0, 3.0, 1000.0).unwrap();
        assert_eq!(p.name, "Paris");
        assert!(gaz().nearest(0.0, 0.0, f32::NAN).is_none());
    }

    struct Lcg(u64);

    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 11
        }

        /// Uniform in [0, 1).
        fn unit(&mut self) -> f64 {
            self.next_u64() as f64 / (1u64 << 53) as f64
        }
    }

    fn synthetic_name(rng: &mut Lcg) -> String {
        const SYL: [&str; 12] = ["ka", "ro", "mi", "tel", "su", "an", "dor", "vi", "ne", "sha", "bar", "el"];
        let n = 2 + (rng.next_u64() % 2) as usize;
        let mut s = String::new();
        for _ in 0..n {
            s.push_str(SYL[(rng.next_u64() % SYL.len() as u64) as usize]);
        }
        let mut out: String = s.chars().take(1).flat_map(char::to_uppercase).collect();
        out.push_str(&s[1..]);
        out
    }

    fn synthetic_places(n: usize, rng: &mut Lcg) -> Vec<Place> {
        (0..n)
            .map(|_| {
                let name = synthetic_name(rng);
                let lat = -85.0 + 170.0 * rng.unit();
                let lon = -180.0 + 360.0 * rng.unit();
                Place {
                    ascii: name.clone(),
                    alt: vec![format!("{name} City")],
                    name,
                    kind: "town".into(),
                    lat,
                    lon,
                    pop: rng.next_u64() % 1_000_000,
                    cc: "XX".into(),
                    country: "Testland".into(),
                    admin1: String::new(),
                    tz: String::new(),
                    rank: rng.unit() as f32,
                    view_alt_km: 420.0,
                }
            })
            .collect()
    }

    #[test]
    fn nearest_matches_brute_force() {
        let mut rng = Lcg(7);
        let places = synthetic_places(3000, &mut rng);
        let g = Gazetteer::build(places.clone(), 0, None, HashMap::new());
        for _ in 0..300 {
            let lat = -90.0 + 180.0 * rng.unit();
            let lon = -180.0 + 360.0 * rng.unit();
            let max_km = [50.0f32, 800.0, f32::INFINITY][(rng.next_u64() % 3) as usize];
            let brute = places
                .iter()
                .map(|p| great_circle_km(lat, lon, p.lat, p.lon))
                .fold(f64::INFINITY, f64::min);
            match g.nearest(lat, lon, max_km) {
                Some((p, d)) => {
                    assert!(brute <= max_km as f64, "returned a place beyond max_km");
                    assert!((d as f64 - brute).abs() < 0.01, "lat {lat} lon {lon}: {d} vs {brute}");
                    assert!((great_circle_km(lat, lon, p.lat, p.lon) - brute).abs() < 0.01);
                }
                None => assert!(brute > max_km as f64, "missed a place at {brute} km"),
            }
        }
    }

    #[test]
    fn region_lookup() {
        let g = gaz();
        let r = g.region_at(21.5433, 39.1728).expect("Jeddah pixel");
        assert_eq!((r.id, r.name.as_str(), r.kind.as_str(), r.cc.as_str()), (1, "Saudi Arabia", "country", "SA"));
        assert_eq!(g.region_at(20.0, 35.0).map(|r| r.name.as_str()), Some("Red Sea"));
        assert_eq!(g.region_at(0.0, -160.0).map(|r| r.kind.as_str()), Some("ocean"));
        assert_eq!(g.region_at(47.0, 2.0).map(|r| r.name.as_str()), Some("France"));
        assert!(g.region_at(-40.0, 100.0).is_none());
        // Longitude wraps: 540 E is the same meridian as 180 E.
        assert_eq!(region_col(540.0), region_col(180.0));
    }

    #[test]
    fn describe_land_with_nearby_place() {
        let d = gaz().describe(21.5433, 39.1728, 300.0);
        assert_eq!(d.place.as_deref(), Some("Jeddah"));
        assert!(d.place_km < 0.1);
        assert_eq!(d.region.as_deref(), Some("Saudi Arabia"));
        assert_eq!(d.kind, "land");
        assert_eq!(d.cc, "SA");
        assert_eq!(d.tz, "Asia/Riyadh");
    }

    #[test]
    fn describe_sea_with_place() {
        // About 10 km from the Red Sea label point, which is inside a 50 km radius.
        let d = gaz().describe(20.0, 38.4, 1000.0);
        assert_eq!(d.place.as_deref(), Some("Red Sea"));
        assert!(d.place_km > 5.0 && d.place_km < 15.0, "{}", d.place_km);
        assert_eq!(d.region.as_deref(), Some("Red Sea"));
        assert_eq!(d.kind, "sea");
        assert_eq!(d.cc, "");
        assert_eq!(d.tz, "");
    }

    #[test]
    fn describe_open_ocean_has_no_place_in_radius() {
        let d = gaz().describe(0.0, -160.0, 5000.0);
        assert!(d.place.is_none());
        assert!(d.place_km > 1000.0, "distance to nearest place: {}", d.place_km);
        assert_eq!(d.region.as_deref(), Some("Pacific Ocean"));
        assert_eq!(d.kind, "sea");
        assert_eq!(d.cc, "");
    }

    #[test]
    fn describe_unknown_region_defaults_to_land() {
        let d = gaz().describe(60.0, 100.0, 100.0);
        assert!(d.place.is_none());
        assert!(d.region.is_none());
        assert_eq!(d.kind, "land");
        assert_eq!(d.cc, "");
    }

    #[test]
    fn describe_radius_is_clamped() {
        // view 0 gives the 15 km minimum, so Jeddah (about 170 km away) is out of range.
        let d = gaz().describe(21.5433, 39.1728 + 1.6, 0.0);
        assert!(d.place.is_none());
        assert!(d.place_km.is_finite());
    }

    #[test]
    fn synthetic_30k_timing() {
        // Timing is measured in the ignored test below. Here the build must not panic.
        let mut rng = Lcg(3);
        let g = Gazetteer::build(synthetic_places(500, &mut rng), 0, None, HashMap::new());
        assert_eq!(g.len(), 500);
    }

    /// Timing on a synthetic 30,000-place gazetteer. Run with:
    ///   rustc -O --edition 2021 --test places.rs -o t && ./t --ignored --nocapture bench_synthetic_30k
    #[test]
    #[ignore]
    fn bench_synthetic_30k() {
        let mut rng = Lcg(42);
        let places = synthetic_places(30_000, &mut rng);
        let t = Instant::now();
        let g = Gazetteer::build(places, 0, None, HashMap::new());
        println!("build 30000 places: {:?}", t.elapsed());

        for q in ["ka", "kar", "karo mi", "karomi", "kro", "zzqx", "tel su", "ka city"] {
            let (mut total, mut worst, mut hits) = (Duration::ZERO, Duration::ZERO, 0);
            let n = 20u32;
            for _ in 0..n {
                let t = Instant::now();
                hits = g.search(q, 10).len();
                let e = t.elapsed();
                total += e;
                worst = worst.max(e);
            }
            println!("search {q:?}: avg {:?} worst {:?} hits {hits}", total / n, worst);
        }

        let mut total = Duration::ZERO;
        let mut worst = Duration::ZERO;
        let n = 1000u32;
        for _ in 0..n {
            let lat = -85.0 + 170.0 * rng.unit();
            let lon = -180.0 + 360.0 * rng.unit();
            let t = Instant::now();
            let _ = g.nearest(lat, lon, 500.0);
            let e = t.elapsed();
            total += e;
            worst = worst.max(e);
        }
        println!("nearest (500 km): avg {:?} worst {:?}", total / n, worst);
    }

    /// Timing on the installed gazetteer. Set PLACES_BENCH_DIR, or the default
    /// control-directory copy is used. Skips when no places.tsv exists there.
    #[test]
    #[ignore]
    fn bench_real_dir() {
        let dir = std::env::var_os("PLACES_BENCH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Gazetteer::default_dir());
        if !dir.join("places.tsv").exists() {
            println!("skipped: no places.tsv in {}", dir.display());
            return;
        }
        let t = Instant::now();
        let g = Gazetteer::load(&dir).expect("load real gazetteer");
        println!("load {} places from {}: {:?}", g.len(), dir.display(), t.elapsed());
        for q in ["paris", "jeddah", "new york", "tokyo", "zzqx", "riyad", "الرياض", "red sea", "sahra", "lake vic", "mecca", "himalaya"] {
            let t = Instant::now();
            let hits = g.search(q, 5);
            let top: Vec<String> = hits.iter().take(3).map(|(s, p)| format!("{} ({}, {:.2})", p.name, p.kind, s)).collect();
            println!("search {q:?}: {:?} {top:?}", t.elapsed());
        }
        for (lat, lon, view) in [(24.7, 46.7, 400.0), (21.5, 39.18, 200.0), (20.0, 38.5, 2000.0), (0.0, -150.0, 6000.0), (-1.0, 33.0, 800.0)] {
            println!("describe {lat},{lon} @{view} km: {:?}", g.describe(lat, lon, view));
        }
    }
}
