//! usage: earthvt-pack MANIFEST.json OUTPUT.earthvt
//!        earthvt-pack compress IN.earthvt OUT.earthvt [--drop-mips N]
//!        earthvt-pack squeeze FILE...          (writes FILE.zst beside each)
//!        earthvt-pack verify A.earthvt B.earthvt [--drop-mips N]
//!
//! `compress` and `squeeze` make the texture pack: the same pixels in less
//! space. `--drop-mips 1` leaves the finest level out (a quarter of the size,
//! half the resolution). `verify` decodes every tile of B and compares it
//! with A's.
#![allow(dead_code)] // Shares the runtime format parser for pack-time validation.

#[path = "../earthvt.rs"]
mod earthvt;
#[path = "../packed_file.rs"]
mod packed_file;

use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use earthvt::{
    full_mip_count, EarthVt, LayerDescriptor, PixelFormat, TextureChannel, TileKey, GUTTER_SIZE,
    HEADER_BYTES, INDEX_ENTRY_BYTES, LAYER_ENTRY_BYTES, LAYER_FLAG_CLAMP_Y, LAYER_FLAG_SRGB,
    LAYER_FLAG_WRAP_X, MAGIC, PAYLOAD_ALIGNMENT, TILE_FLAG_ZSTD, TILE_SIZE, VERSION, VERSION_COMPRESSED,
};
use memmap2::{Mmap, MmapOptions};
use serde::Deserialize;
use sha2::{Digest, Sha256};

type Failure = Box<dyn std::error::Error>;

/// zstd's highest regular level: packing is done once, decoding costs the same.
const LEVEL: i32 = 19;
/// Tiles read, compressed and written at a time (up to 285 MB of BC7).
const BATCH: usize = 4_096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    layers: Vec<ManifestLayer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestLayer {
    id: u16,
    channel: String,
    format: String,
    base_width: u32,
    base_height: u32,
    #[serde(default)]
    srgb: bool,
    #[serde(default)]
    wrap_x: bool,
    #[serde(default)]
    clamp_y: bool,
    tiles: Vec<ManifestTile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestTile {
    mip: u16,
    x: u32,
    y: u32,
    path: PathBuf,
    #[serde(default)]
    content_hash: u32,
}

struct PreparedLayer {
    descriptor: LayerDescriptor,
    tiles: Vec<PreparedTile>,
}

struct PreparedTile {
    key: TileKey,
    path: PathBuf,
    bytes: u64,
    content_hash: u32,
    payload_offset: u64,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("earthvt-pack: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Failure> {
    const USAGE: &str = "usage: earthvt-pack {MANIFEST.json OUTPUT.earthvt | compress IN OUT [--drop-mips N] | squeeze FILE... | verify A B [--drop-mips N]}";
    let mut arguments: Vec<OsString> = env::args_os().skip(1).collect();
    let mut drop_mips = 0;
    if let Some(at) = arguments.iter().position(|argument| argument == "--drop-mips") {
        drop_mips = arguments.get(at + 1).and_then(|value| value.to_str()).ok_or(USAGE)?.parse()?;
        arguments.drain(at..at + 2);
    }
    let paths: Vec<&Path> = arguments.iter().map(Path::new).collect();
    match (arguments.first().and_then(|first| first.to_str()), paths.as_slice()) {
        (Some("compress"), [_, input, output]) => compress(input, output, drop_mips),
        (Some("verify"), [_, a, b]) => verify(a, b, drop_mips),
        (Some("squeeze"), [_, files @ ..]) if !files.is_empty() => files.iter().try_for_each(|file| squeeze(file)),
        (Some(_), [manifest, output]) => pack(manifest, output),
        _ => Err(USAGE.into()),
    }
}

fn map(path: &Path) -> Result<(File, Mmap), Failure> {
    let file = File::open(path)?;
    let bytes = unsafe { MmapOptions::new().map(&file)? };
    Ok((file, bytes))
}

/// Worker threads: a quarter of the logical cores, so a pack build of many
/// minutes leaves the machine usable; EARTHVT_PACK_THREADS overrides it.
fn threads() -> usize {
    let set = std::env::var("EARTHVT_PACK_THREADS").ok().and_then(|value| value.parse().ok());
    set.unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()) / 4).max(1)
}

/// Runs `work` for 0..count on the worker threads, results in order.
fn parallel<T: Send>(count: usize, work: impl Fn(usize) -> Result<T, String> + Sync) -> Result<Vec<T>, Failure> {
    let threads = threads();
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, T)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            return Ok::<_, String>(done);
                        }
                        done.push((index, work(index)?));
                    }
                })
            })
            .collect();
        let mut all = Vec::with_capacity(count);
        for worker in workers {
            all.extend(worker.join().map_err(|_| "worker thread failed".to_owned())??);
        }
        Ok::<_, String>(all)
    })?;
    results.sort_by_key(|(index, _)| *index);
    Ok(results.into_iter().map(|(_, result)| result).collect())
}

/// One tile's GPU payload, from either version of the container.
fn plain_tile(file: &File, entry: earthvt::TileIndexEntry, format: PixelFormat) -> Result<Vec<u8>, String> {
    let mut stored = vec![0; entry.payload_bytes as usize];
    packed_file::read_exact_at(file, &mut stored, entry.payload_offset).map_err(|error| error.to_string())?;
    if !entry.is_compressed() {
        return Ok(stored);
    }
    let plain = zstd::bulk::decompress(&stored, format.encoded_tile_bytes() as usize).map_err(|error| error.to_string())?;
    if plain.len() as u64 != format.encoded_tile_bytes() {
        return Err(format!("tile {:?} decodes to {} bytes", entry.key, plain.len()));
    }
    Ok(plain)
}

/// A layer without its `drop` finest levels: level `drop` becomes level 0.
fn coarser(layer: LayerDescriptor, drop: u16) -> Result<LayerDescriptor, Failure> {
    let (base_width, base_height) = layer.mip_dimensions(drop).ok_or("--drop-mips exceeds the pyramid")?;
    let mut coarse = LayerDescriptor { base_width, base_height, mip_count: layer.mip_count - drop, ..layer };
    if full_mip_count(base_width, base_height) != Some(coarse.mip_count) {
        return Err("the remaining levels are no complete pyramid".into());
    }
    coarse.index_count = coarse.expected_tile_count().ok_or("tile count overflow")?;
    Ok(coarse)
}

fn compress(input: &Path, output: &Path, drop_mips: u16) -> Result<(), Failure> {
    let (file, bytes) = map(input)?;
    let source = EarthVt::parse(&bytes)?;
    let mut layers = Vec::new();
    let mut entries = Vec::new();
    for layer in source.layers() {
        let mut coarse = coarser(*layer, drop_mips)?;
        coarse.first_index = u32::try_from(entries.len())?;
        entries.extend(source.entries().filter(|entry| entry.key.layer == layer.id && entry.key.mip >= drop_mips)
            .map(|entry| (entry, layer.format)));
        if entries.len() != (coarse.first_index + coarse.index_count) as usize {
            return Err("unexpected tile count".into());
        }
        layers.push(coarse);
    }
    let index_offset = (HEADER_BYTES + layers.len() * LAYER_ENTRY_BYTES) as u64;
    let payload_offset = align(index_offset + (entries.len() * INDEX_ENTRY_BYTES) as u64, PAYLOAD_ALIGNMENT)?;
    let temporary = output.with_extension(format!("earthvt.tmp.{}", std::process::id()));
    let mut out = BufWriter::new(OpenOptions::new().create_new(true).write(true).open(&temporary)?);
    let written = (|| -> Result<u64, Failure> {
        out.seek(SeekFrom::Start(payload_offset))?;
        let mut index = Vec::with_capacity(entries.len() * INDEX_ENTRY_BYTES);
        let mut cursor = payload_offset;
        // Equal tiles (open sea, dark night) are stored once.
        let mut stored: HashMap<[u8; 32], (u64, u64, u32)> = HashMap::new();
        for batch in entries.chunks(BATCH) {
            let tiles = parallel(batch.len(), |i| {
                let (entry, format) = batch[i];
                let plain = plain_tile(&file, entry, format)?;
                let packed = zstd::bulk::compress(&plain, LEVEL).map_err(|error| error.to_string())?;
                let (payload, flags) = if packed.len() < plain.len() { (packed, TILE_FLAG_ZSTD) } else { (plain, 0) };
                Ok((<[u8; 32]>::from(Sha256::digest(&payload)), payload, flags))
            })?;
            for ((entry, _), (digest, payload, flags)) in batch.iter().zip(tiles) {
                let (offset, length, flags) = match stored.get(&digest) {
                    Some(place) => *place,
                    None => {
                        if flags == 0 {
                            let aligned = align(cursor, PAYLOAD_ALIGNMENT)?;
                            out.write_all(&vec![0; (aligned - cursor) as usize])?;
                            cursor = aligned;
                        }
                        out.write_all(&payload)?;
                        let place = (cursor, payload.len() as u64, flags);
                        cursor += payload.len() as u64;
                        stored.insert(digest, place);
                        place
                    }
                };
                let mut row = [0_u8; INDEX_ENTRY_BYTES];
                put_u16(&mut row, 0, entry.key.layer);
                put_u16(&mut row, 2, entry.key.mip - drop_mips);
                put_u32(&mut row, 4, entry.key.x);
                put_u32(&mut row, 8, entry.key.y);
                put_u32(&mut row, 12, flags);
                put_u64(&mut row, 16, offset);
                put_u64(&mut row, 24, length);
                put_u32(&mut row, 32, entry.content_hash);
                index.extend_from_slice(&row);
            }
        }
        out.seek(SeekFrom::Start(0))?;
        out.write_all(&header_bytes(VERSION_COMPRESSED, layers.len(), entries.len(), index_offset, payload_offset, cursor)?)?;
        for layer in &layers {
            out.write_all(&layer_bytes(layer))?;
        }
        out.write_all(&index)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        Ok(cursor)
    })();
    let size = written.and_then(|size| {
        EarthVt::parse(&map(&temporary)?.1)?;
        fs::rename(&temporary, output)?;
        Ok(size)
    }).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })?;
    println!("{}: {} tiles, {size} bytes ({:.1} % of {})", output.display(), entries.len(),
        100.0 * size as f64 / bytes.len() as f64, bytes.len());
    Ok(())
}

fn verify(a: &Path, b: &Path, drop_mips: u16) -> Result<(), Failure> {
    let ((file_a, bytes_a), (file_b, bytes_b)) = (map(a)?, map(b)?);
    let (a, b) = (EarthVt::parse(&bytes_a)?, EarthVt::parse(&bytes_b)?);
    let count = b.header().index_count as usize;
    parallel(count, |i| {
        let theirs = b.index_entry(i as u32).ok_or("missing entry")?;
        let key = TileKey { mip: theirs.key.mip + drop_mips, ..theirs.key };
        let ours = a.tile_entry(key).ok_or_else(|| format!("{key:?} is not in the first container"))?;
        let format = a.layer(key.layer).ok_or("missing layer")?.format;
        if ours.content_hash != theirs.content_hash
            || plain_tile(&file_a, ours, format)? != plain_tile(&file_b, theirs, format)?
        {
            return Err(format!("{key:?} differs"));
        }
        Ok(())
    })?;
    println!("{count} tiles identical");
    Ok(())
}

fn squeeze(path: &Path) -> Result<(), Failure> {
    let plain = fs::read(path)?;
    let packed = packed_file::squeeze(&plain, LEVEL, threads())?;
    let target = packed_file::compressed_path(path);
    let temporary = target.with_extension(format!("zst.tmp.{}", std::process::id()));
    fs::write(&temporary, &packed)?;
    fs::rename(&temporary, &target)?;
    println!("{}: {} -> {} bytes ({:.1} %)", path.display(), plain.len(), packed.len(),
        100.0 * packed.len() as f64 / plain.len().max(1) as f64);
    Ok(())
}

fn header_bytes(version: u16, layers: usize, tiles: usize, index_offset: u64, payload_offset: u64, file_bytes: u64) -> Result<[u8; HEADER_BYTES], Failure> {
    let mut header = [0_u8; HEADER_BYTES];
    header[..8].copy_from_slice(&MAGIC);
    put_u16(&mut header, 8, version);
    put_u16(&mut header, 10, HEADER_BYTES as u16);
    put_u16(&mut header, 16, TILE_SIZE);
    put_u16(&mut header, 18, GUTTER_SIZE);
    put_u16(&mut header, 20, u16::try_from(layers)?);
    put_u16(&mut header, 22, LAYER_ENTRY_BYTES as u16);
    put_u16(&mut header, 24, INDEX_ENTRY_BYTES as u16);
    put_u32(&mut header, 28, u32::try_from(tiles)?);
    put_u64(&mut header, 32, HEADER_BYTES as u64);
    put_u64(&mut header, 40, index_offset);
    put_u64(&mut header, 48, payload_offset);
    put_u64(&mut header, 56, file_bytes);
    Ok(header)
}

fn layer_bytes(layer: &LayerDescriptor) -> [u8; LAYER_ENTRY_BYTES] {
    let mut entry = [0_u8; LAYER_ENTRY_BYTES];
    put_u16(&mut entry, 0, layer.id);
    put_u16(&mut entry, 2, layer.channel.raw());
    put_u16(&mut entry, 4, layer.format.raw());
    put_u16(&mut entry, 6, layer.mip_count);
    put_u32(&mut entry, 8, layer.base_width);
    put_u32(&mut entry, 12, layer.base_height);
    put_u32(&mut entry, 16, layer.first_index);
    put_u32(&mut entry, 20, layer.index_count);
    put_u32(&mut entry, 24, layer.flags);
    entry
}

fn pack(manifest_path: &Path, output_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let manifest_parent = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let manifest: Manifest = serde_json::from_slice(&fs::read(manifest_path)?)?;
    let mut layers = prepare_layers(manifest, manifest_parent)?;
    let index_count = layers.iter().try_fold(0_u32, |total, layer| {
        total
            .checked_add(u32::try_from(layer.tiles.len()).map_err(|_| "too many tiles")?)
            .ok_or("tile index count overflow")
    })?;
    let layer_table_offset = HEADER_BYTES as u64;
    let index_offset = layer_table_offset
        .checked_add(
            u64::try_from(layers.len())?
                .checked_mul(LAYER_ENTRY_BYTES as u64)
                .ok_or("layer table overflow")?,
        )
        .ok_or("index offset overflow")?;
    let payload_offset = align(
        index_offset
            .checked_add(
                u64::from(index_count)
                    .checked_mul(INDEX_ENTRY_BYTES as u64)
                    .ok_or("index table overflow")?,
            )
            .ok_or("payload offset overflow")?,
        PAYLOAD_ALIGNMENT,
    )?;
    let mut next_payload = payload_offset;
    for layer in &mut layers {
        for tile in &mut layer.tiles {
            tile.payload_offset = next_payload;
            next_payload = next_payload
                .checked_add(tile.bytes)
                .ok_or("payload size overflow")?;
        }
    }
    let temporary = output_path.with_extension(format!("earthvt.tmp.{}", std::process::id()));
    let write_result = write_container(
        &temporary,
        &layers,
        index_count,
        layer_table_offset,
        index_offset,
        payload_offset,
        next_payload,
    );
    match write_result {
        Ok(()) => {
            let packed_file = File::open(&temporary)?;
            let packed = unsafe { MmapOptions::new().map(&packed_file)? };
            EarthVt::parse(&packed)?;
            drop(packed);
            drop(packed_file);
            fs::rename(&temporary, output_path)?;
            println!(
                "packed {} layers, {} tiles, {} bytes into {}",
                layers.len(),
                index_count,
                next_payload,
                output_path.display()
            );
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

fn prepare_layers(
    manifest: Manifest,
    base: &Path,
) -> Result<Vec<PreparedLayer>, Box<dyn std::error::Error>> {
    if manifest.layers.is_empty() || manifest.layers.len() > usize::from(u16::MAX) {
        return Err("manifest must contain between one and 65535 layers".into());
    }
    let mut layers = Vec::with_capacity(manifest.layers.len());
    for layer in manifest.layers {
        let channel = parse_channel(&layer.channel)?;
        let format = parse_format(&layer.format)?;
        if !channel.accepts_format(format) {
            return Err(format!("{channel:?} cannot use {format:?}").into());
        }
        let mip_count = full_mip_count(layer.base_width, layer.base_height)
            .ok_or("layer dimensions must be nonzero")?;
        let flags = (u32::from(layer.srgb) * LAYER_FLAG_SRGB)
            | (u32::from(layer.wrap_x) * LAYER_FLAG_WRAP_X)
            | (u32::from(layer.clamp_y) * LAYER_FLAG_CLAMP_Y);
        let descriptor = LayerDescriptor {
            id: layer.id,
            channel,
            format,
            mip_count,
            base_width: layer.base_width,
            base_height: layer.base_height,
            first_index: 0,
            index_count: 0,
            flags,
        };
        let expected_count = descriptor
            .expected_tile_count()
            .ok_or("tile count overflow")?;
        let mut tiles = Vec::with_capacity(layer.tiles.len());
        for tile in layer.tiles {
            let key = TileKey::new(layer.id, tile.mip, tile.x, tile.y);
            if !descriptor.contains_key(key) {
                return Err(format!("tile {key:?} is outside its mip grid").into());
            }
            let path = if tile.path.is_absolute() {
                tile.path
            } else {
                base.join(tile.path)
            };
            let bytes = fs::metadata(&path)?.len();
            if bytes != format.encoded_tile_bytes() {
                return Err(format!(
                    "{} has {bytes} bytes; {:?} tiles require {} bytes",
                    path.display(),
                    format,
                    format.encoded_tile_bytes()
                )
                .into());
            }
            tiles.push(PreparedTile {
                key,
                path,
                bytes,
                content_hash: tile.content_hash,
                payload_offset: 0,
            });
        }
        tiles.sort_by_key(|tile| tile.key);
        if u32::try_from(tiles.len())? != expected_count {
            return Err(format!(
                "layer {} has {} tiles but a complete mip pyramid requires {expected_count}",
                layer.id,
                tiles.len()
            )
            .into());
        }
        for (index, tile) in tiles.iter().enumerate() {
            if index > 0 && tiles[index - 1].key == tile.key {
                return Err(
                    format!("layer {} contains duplicate tile {:?}", layer.id, tile.key).into(),
                );
            }
            let expected = expected_key_at(&descriptor, index as u32)?;
            if tile.key != expected {
                return Err(format!(
                    "layer {} is missing {:?} or contains unexpected {:?}",
                    layer.id, expected, tile.key
                )
                .into());
            }
        }
        layers.push(PreparedLayer { descriptor, tiles });
    }
    layers.sort_by_key(|layer| layer.descriptor.id);
    for index in 1..layers.len() {
        if layers[index - 1].descriptor.id == layers[index].descriptor.id {
            return Err("layer ids must be unique".into());
        }
    }
    let mut first_index = 0_u32;
    for layer in &mut layers {
        layer.descriptor.first_index = first_index;
        layer.descriptor.index_count = u32::try_from(layer.tiles.len())?;
        first_index = first_index
            .checked_add(layer.descriptor.index_count)
            .ok_or("tile index count overflow")?;
    }
    Ok(layers)
}

fn expected_key_at(
    layer: &LayerDescriptor,
    ordinal: u32,
) -> Result<TileKey, Box<dyn std::error::Error>> {
    let mut remaining = ordinal;
    for mip in 0..layer.mip_count {
        let (tiles_x, tiles_y) = layer.tile_grid(mip).ok_or("invalid mip grid")?;
        let count = tiles_x
            .checked_mul(tiles_y)
            .ok_or("mip tile count overflow")?;
        if remaining < count {
            return Ok(TileKey::new(
                layer.id,
                mip,
                remaining % tiles_x,
                remaining / tiles_x,
            ));
        }
        remaining -= count;
    }
    Err("tile ordinal is outside complete mip pyramid".into())
}

#[allow(clippy::too_many_arguments)]
fn write_container(
    output: &Path,
    layers: &[PreparedLayer],
    index_count: u32,
    layer_table_offset: u64,
    index_offset: u64,
    payload_offset: u64,
    file_bytes: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(output)?;
    file.set_len(file_bytes)?;
    let header = header_bytes(VERSION, layers.len(), index_count as usize, index_offset, payload_offset, file_bytes)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header)?;

    file.seek(SeekFrom::Start(layer_table_offset))?;
    for layer in layers {
        file.write_all(&layer_bytes(&layer.descriptor))?;
    }

    file.seek(SeekFrom::Start(index_offset))?;
    for layer in layers {
        for tile in &layer.tiles {
            let mut entry = [0_u8; INDEX_ENTRY_BYTES];
            put_u16(&mut entry, 0, tile.key.layer);
            put_u16(&mut entry, 2, tile.key.mip);
            put_u32(&mut entry, 4, tile.key.x);
            put_u32(&mut entry, 8, tile.key.y);
            put_u64(&mut entry, 16, tile.payload_offset);
            put_u64(&mut entry, 24, tile.bytes);
            put_u32(&mut entry, 32, tile.content_hash);
            file.write_all(&entry)?;
        }
    }

    let mut buffer = [0_u8; 1024 * 1024];
    for layer in layers {
        for tile in &layer.tiles {
            file.seek(SeekFrom::Start(tile.payload_offset))?;
            let mut input = BufReader::new(File::open(&tile.path)?);
            let mut remaining = tile.bytes;
            while remaining > 0 {
                let requested = usize::try_from(remaining.min(buffer.len() as u64))?;
                input.read_exact(&mut buffer[..requested])?;
                file.write_all(&buffer[..requested])?;
                remaining -= requested as u64;
            }
        }
    }
    file.sync_all()?;
    Ok(())
}

fn parse_channel(value: &str) -> Result<TextureChannel, Box<dyn std::error::Error>> {
    match value {
        "day_color" => Ok(TextureChannel::DayColor),
        "surface_normal" => Ok(TextureChannel::SurfaceNormal),
        "night_emission" => Ok(TextureChannel::NightEmission),
        "water_mask" => Ok(TextureChannel::WaterMask),
        "cloud_density" => Ok(TextureChannel::CloudDensity),
        "cloud_normal" => Ok(TextureChannel::CloudNormal),
        "height" => Ok(TextureChannel::Height),
        "star_panorama" => Ok(TextureChannel::StarPanorama),
        "city_cloud_glow" => Ok(TextureChannel::CityCloudGlow),
        "aurora_mask" => Ok(TextureChannel::AuroraMask),
        "aurora_color" => Ok(TextureChannel::AuroraColor),
        "lightning_mask" => Ok(TextureChannel::LightningMask),
        _ => Err(format!("unknown texture channel {value:?}").into()),
    }
}

fn parse_format(value: &str) -> Result<PixelFormat, Box<dyn std::error::Error>> {
    match value {
        "bc1" => Ok(PixelFormat::Bc1),
        "bc7" => Ok(PixelFormat::Bc7),
        "bc5" => Ok(PixelFormat::Bc5),
        "bc4" => Ok(PixelFormat::Bc4),
        "r16" => Ok(PixelFormat::R16),
        _ => Err(format!("unknown pixel format {value:?}").into()),
    }
}

fn align(value: u64, alignment: u64) -> Result<u64, Box<dyn std::error::Error>> {
    value
        .checked_add(alignment - 1)
        .map(|value| value / alignment * alignment)
        .ok_or_else(|| "container offset overflow".into())
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_is_stable() {
        assert_eq!(align(96, 16).unwrap(), 96);
        assert_eq!(align(97, 16).unwrap(), 112);
    }

    #[test]
    fn canonical_order_is_mip_row_then_column() {
        let layer = LayerDescriptor {
            id: 1,
            channel: TextureChannel::DayColor,
            format: PixelFormat::Bc7,
            mip_count: full_mip_count(512, 256).unwrap(),
            base_width: 512,
            base_height: 256,
            first_index: 0,
            index_count: 0,
            flags: LAYER_FLAG_SRGB | LAYER_FLAG_WRAP_X | LAYER_FLAG_CLAMP_Y,
        };
        assert_eq!(
            expected_key_at(&layer, 0).unwrap(),
            TileKey::new(1, 0, 0, 0)
        );
        assert_eq!(
            expected_key_at(&layer, 1).unwrap(),
            TileKey::new(1, 0, 1, 0)
        );
        assert_eq!(
            expected_key_at(&layer, 2).unwrap(),
            TileKey::new(1, 1, 0, 0)
        );
    }

    #[test]
    fn a_compressed_container_holds_the_same_tiles() {
        let folder = env::temp_dir().join(format!("earthvt-pack-test-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        // Levels of 2x1, 1x1, ... tiles; two of them equal, one of them noise.
        let bytes = PixelFormat::Bc7.encoded_tile_bytes() as usize;
        let mut state = 1_u32;
        let noise: Vec<u8> = (0..bytes)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let mips = full_mip_count(512, 256).unwrap();
        let mut tiles = Vec::new();
        for mip in 0..mips {
            for x in 0..if mip == 0 { 2 } else { 1 } {
                let content = if mip == 1 { noise.clone() } else { vec![(mip / 2) as u8; bytes] };
                let name = format!("{mip}-{x}.bc7");
                fs::write(folder.join(&name), content).unwrap();
                tiles.push(serde_json::json!({"mip": mip, "x": x, "y": 0, "path": name, "content_hash": mip}));
            }
        }
        let manifest = serde_json::json!({"layers": [{"id": 1, "channel": "day_color", "format": "bc7",
            "base_width": 512, "base_height": 256, "srgb": true, "wrap_x": true, "clamp_y": true, "tiles": tiles}]});
        let file = |name: &str| folder.join(name);
        fs::write(file("manifest.json"), manifest.to_string()).unwrap();
        pack(&file("manifest.json"), &file("plain")).unwrap();

        compress(&file("plain"), &file("small"), 0).unwrap();
        verify(&file("plain"), &file("small"), 0).unwrap();
        let packed = fs::read(file("small")).unwrap();
        // The noise tile cannot shrink and is stored as it is; the rest nearly vanishes.
        assert!(packed.len() < bytes + 8 * 1024, "{}", packed.len());
        let container = EarthVt::parse(&packed).unwrap();
        let entry = |mip, x| container.tile_entry(TileKey::new(1, mip, x, 0)).unwrap();
        assert!(!entry(1, 0).is_compressed() && entry(0, 0).is_compressed());
        assert_eq!(entry(0, 0).payload_offset, entry(0, 1).payload_offset);

        // Without the finest level the next one becomes level 0.
        compress(&file("plain"), &file("half"), 1).unwrap();
        verify(&file("plain"), &file("half"), 1).unwrap();
        assert!(verify(&file("plain"), &file("half"), 0).is_err());

        // A version 1 container must not carry compressed tiles.
        let mut old = packed.clone();
        put_u16(&mut old, 8, VERSION);
        assert!(EarthVt::parse(&old).is_err());
        // A damaged tile is an error.
        let mut damaged = packed.clone();
        let at = entry(0, 0).payload_offset as usize;
        damaged[at] ^= 0xff;
        fs::write(file("damaged"), &damaged).unwrap();
        assert!(verify(&file("plain"), &file("damaged"), 0).is_err());
        fs::remove_dir_all(&folder).unwrap();
    }
}
