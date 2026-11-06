//! Day VT at twice the resolution without re-baking it:
//!
//!   earth-bake decode-vt-mip --vt OLD.earthvt --mip 0 --out OLD0.rgba
//!   earth-bake graft-vt --base OLD.earthvt --raw0 NEW0.rgba --out NEW.earthvt [--gpu]
//!
//! `decode-vt-mip` writes one level of the DayColor layer as raw RGBA (the
//! page interiors, gutters dropped). `graft-vt` writes a one-layer DayColor
//! VT of twice the base size: level 0 is BC7-encoded from `NEW0.rgba` (2W x
//! 2H RGBA, read through a memory map, so a 34 GB base needs no RAM), and
//! every coarser level is the old file's pages copied byte for byte (old
//! level m becomes new level m + 1). The new level 0 must agree with the old
//! level 0 at its own scale (composed as old + fine detail), or the levels
//! would pop while zooming.

use std::{
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::unix::fs::FileExt,
    path::Path,
    time::Instant,
};

use rayon::prelude::*;

use crate::earthvt::{
    EarthVt, LayerDescriptor, PixelFormat, TextureChannel, TileKey, GUTTER_SIZE, HEADER_BYTES, INDEX_ENTRY_BYTES,
    LAYER_ENTRY_BYTES, MAGIC, PADDED_TILE_SIZE, PAYLOAD_ALIGNMENT, TILE_SIZE, VERSION,
};
use crate::{fnv1a, gpu_bc7, put16, put32, put64, Result};

fn day_layer(vt: &EarthVt) -> Result<LayerDescriptor> {
    vt.layer_for_channel(TextureChannel::DayColor).ok_or_else(|| "no DayColor layer".into())
}

/// Decode one BC7 page (padded) to RGBA8, padded x padded.
fn decode_page(payload: &[u8]) -> Vec<u8> {
    let padded = PADDED_TILE_SIZE as usize;
    let blocks = padded / 4;
    let mut out = vec![0u8; padded * padded * 4];
    for by in 0..blocks {
        for bx in 0..blocks {
            let block = &payload[(by * blocks + bx) * 16..(by * blocks + bx) * 16 + 16];
            let start = (by * 4 * padded + bx * 4) * 4;
            bcdec_rs::bc7(block, &mut out[start..], padded * 4);
        }
    }
    out
}

pub fn decode_vt_mip(vt_path: &Path, mip: u16, out: &Path) -> Result<()> {
    let started = Instant::now();
    let mapped = unsafe { memmap2::Mmap::map(&File::open(vt_path)?)? };
    let vt = EarthVt::parse(&mapped).map_err(|e| format!("{}: {e}", vt_path.display()))?;
    let layer = day_layer(&vt)?;
    if layer.format != PixelFormat::Bc7 {
        return Err("DayColor layer is not BC7".into());
    }
    let (width, height) = layer.mip_dimensions(mip).ok_or("bad mip")?;
    let (tx, ty) = layer.tile_grid(mip).ok_or("bad grid")?;
    let (width, height) = (width as usize, height as usize);
    if width != tx as usize * TILE_SIZE as usize || height != ty as usize * TILE_SIZE as usize {
        return Err("level is not a whole number of pages".into());
    }
    let file = OpenOptions::new().create(true).truncate(true).read(true).write(true).open(out)?;
    file.set_len((width * height * 4) as u64)?;
    let tile = TILE_SIZE as usize;
    let gutter = GUTTER_SIZE as usize;
    let padded = PADDED_TILE_SIZE as usize;
    (0..ty).into_par_iter().try_for_each(|y| -> Result<()> {
        let mut band = vec![0u8; width * tile * 4];
        for x in 0..tx {
            let page = vt.tile(TileKey::new(layer.id, mip, x, y)).ok_or("missing page")?;
            let pixels = decode_page(page.payload);
            for j in 0..tile {
                let src = ((j + gutter) * padded + gutter) * 4;
                let dst = (j * width + x as usize * tile) * 4;
                band[dst..dst + tile * 4].copy_from_slice(&pixels[src..src + tile * 4]);
            }
        }
        file.write_all_at(&band, (y as usize * tile * width * 4) as u64)?;
        Ok(())
    })?;
    file.sync_all()?;
    eprintln!("earth-bake: decoded {} level {mip} to {} ({width}x{height}) in {:.1?}", vt_path.display(), out.display(), started.elapsed());
    Ok(())
}

pub fn graft_vt(base_path: &Path, raw0: &Path, out: &Path, gpu: bool) -> Result<()> {
    let started = Instant::now();
    let mapped = unsafe { memmap2::Mmap::map(&File::open(base_path)?)? };
    let old = EarthVt::parse(&mapped).map_err(|e| format!("{}: {e}", base_path.display()))?;
    let old_layer = day_layer(&old)?;
    let (width, height) = (old_layer.base_width as usize * 2, old_layer.base_height as usize * 2);
    let raw_map = unsafe { memmap2::Mmap::map(&File::open(raw0)?)? };
    if raw_map.len() != width * height * 4 {
        return Err(format!("{}: {} bytes, expected {width}x{height} RGBA", raw0.display(), raw_map.len()).into());
    }
    let layer = LayerDescriptor {
        id: 1,
        channel: TextureChannel::DayColor,
        format: PixelFormat::Bc7,
        mip_count: old_layer.mip_count + 1,
        base_width: width as u32,
        base_height: height as u32,
        first_index: 0,
        index_count: 0,
        flags: old_layer.flags,
    };
    let tile = TILE_SIZE as usize;
    let tiles0 = (width / tile, height / tile);
    let mut keys = Vec::new();
    for mip in 0..layer.mip_count {
        let (tx, ty) = layer.tile_grid(mip).ok_or("grid")?;
        let shader = ((tiles0.0 >> mip).max(1) as u32, (tiles0.1 >> mip).max(1) as u32);
        if (tx, ty) != shader {
            return Err(format!("mip {mip}: format grid {tx}x{ty} != shader grid {shader:?}").into());
        }
        if mip > 0 && old_layer.tile_grid(mip - 1) != Some((tx, ty)) {
            return Err(format!("mip {mip}: old level {} has a different grid", mip - 1).into());
        }
        for y in 0..ty {
            for x in 0..tx {
                keys.push((mip, x, y));
            }
        }
    }
    let level0 = (tiles0.0 * tiles0.1) as usize;
    let tile_bytes = PixelFormat::Bc7.encoded_tile_bytes();
    let layer_table_offset = HEADER_BYTES as u64;
    let index_offset = layer_table_offset + LAYER_ENTRY_BYTES as u64;
    let payload_offset = (index_offset + keys.len() as u64 * INDEX_ENTRY_BYTES as u64).div_ceil(PAYLOAD_ALIGNMENT) * PAYLOAD_ALIGNMENT;
    let file_bytes = payload_offset + keys.len() as u64 * tile_bytes;
    let temporary = out.with_extension("earthvt.partial");
    let _ = fs::remove_file(&temporary);
    let mut file = OpenOptions::new().create_new(true).read(true).write(true).open(&temporary)?;
    file.set_len(file_bytes)?;
    eprintln!("earth-bake: graft {width}x{height}, {} pages ({level0} new) ({:.1?})", keys.len(), started.elapsed());

    let padded = PADDED_TILE_SIZE as usize;
    let gutter = GUTTER_SIZE as i64;
    let raw: &[u8] = &raw_map;
    // Wrap in x, clamp in y (the layer's addressing).
    let texel = |x: i64, y: i64| -> [u8; 4] {
        let x = x.rem_euclid(width as i64) as usize;
        let y = y.clamp(0, height as i64 - 1) as usize;
        let i = (y * width + x) * 4;
        [raw[i], raw[i + 1], raw[i + 2], raw[i + 3]]
    };
    let page_pixels = |&(_, x, y): &(u16, u32, u32)| -> Vec<u8> {
        let mut pixels = vec![0u8; padded * padded * 4];
        for j in 0..padded {
            for i in 0..padded {
                let p = texel(x as i64 * tile as i64 + i as i64 - gutter, y as i64 * tile as i64 + j as i64 - gutter);
                pixels[(j * padded + i) * 4..(j * padded + i) * 4 + 4].copy_from_slice(&p);
            }
        }
        pixels
    };
    let write_page = |ordinal: usize, payload: &[u8]| -> Result<u32> {
        if payload.len() as u64 != tile_bytes {
            return Err(format!("BC7 payload {} != {tile_bytes}", payload.len()).into());
        }
        file.write_all_at(payload, payload_offset + ordinal as u64 * tile_bytes)?;
        Ok(fnv1a(payload))
    };
    let new_keys = &keys[..level0];
    let mut hashes: Vec<u32> = if gpu {
        let mut encoder = gpu_bc7::Encoder::new(padded as u32)?;
        eprintln!("  BC7 on {} ({:.1?})", encoder.adapter_name, started.elapsed());
        let mut hashes = Vec::with_capacity(keys.len());
        for (batch, chunk) in new_keys.chunks(encoder.pages_per_batch).enumerate() {
            let pixels: Vec<u8> = chunk.par_iter().flat_map_iter(page_pixels).collect();
            let blocks = encoder.compress(&pixels, chunk.len())?;
            let first = batch * encoder.pages_per_batch;
            for (i, payload) in blocks.chunks(tile_bytes as usize).enumerate() {
                hashes.push(write_page(first + i, payload)?);
            }
            if (batch + 1) % 50 == 0 {
                eprintln!("  {}/{level0} new pages ({:.1?})", first + chunk.len(), started.elapsed());
            }
        }
        hashes
    } else {
        let settings = intel_tex_2::bc7::alpha_basic_settings();
        new_keys.par_iter().enumerate().map(|(ordinal, key)| -> Result<u32> {
            let pixels = page_pixels(key);
            let surface = intel_tex_2::RgbaSurface { data: &pixels, width: padded as u32, height: padded as u32, stride: padded as u32 * 4 };
            write_page(ordinal, &intel_tex_2::bc7::compress_blocks(&settings, &surface))
        }).collect::<Result<Vec<_>>>()?
    };
    // Coarser levels: the old pages as they are.
    for (ordinal, &(mip, x, y)) in keys.iter().enumerate().skip(level0) {
        let page = old.tile(TileKey::new(old_layer.id, mip - 1, x, y)).ok_or("missing old page")?;
        hashes.push(write_page(ordinal, page.payload)?);
    }
    eprintln!("  copied {} old pages ({:.1?})", keys.len() - level0, started.elapsed());

    let mut header = [0u8; HEADER_BYTES];
    header[..8].copy_from_slice(&MAGIC);
    put16(&mut header, 8, VERSION);
    put16(&mut header, 10, HEADER_BYTES as u16);
    put16(&mut header, 16, TILE_SIZE);
    put16(&mut header, 18, GUTTER_SIZE);
    put16(&mut header, 20, 1);
    put16(&mut header, 22, LAYER_ENTRY_BYTES as u16);
    put16(&mut header, 24, INDEX_ENTRY_BYTES as u16);
    put32(&mut header, 28, keys.len() as u32);
    put64(&mut header, 32, layer_table_offset);
    put64(&mut header, 40, index_offset);
    put64(&mut header, 48, payload_offset);
    put64(&mut header, 56, file_bytes);
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header)?;
    let mut entry = [0u8; LAYER_ENTRY_BYTES];
    put16(&mut entry, 0, layer.id);
    put16(&mut entry, 2, layer.channel.raw());
    put16(&mut entry, 4, layer.format.raw());
    put16(&mut entry, 6, layer.mip_count);
    put32(&mut entry, 8, layer.base_width);
    put32(&mut entry, 12, layer.base_height);
    put32(&mut entry, 16, 0);
    put32(&mut entry, 20, keys.len() as u32);
    put32(&mut entry, 24, layer.flags);
    file.write_all(&entry)?;
    let mut index = Vec::with_capacity(keys.len() * INDEX_ENTRY_BYTES);
    for (ordinal, &(mip, x, y)) in keys.iter().enumerate() {
        let mut e = [0u8; INDEX_ENTRY_BYTES];
        put16(&mut e, 0, layer.id);
        put16(&mut e, 2, mip);
        put32(&mut e, 4, x);
        put32(&mut e, 8, y);
        put64(&mut e, 16, payload_offset + ordinal as u64 * tile_bytes);
        put64(&mut e, 24, tile_bytes);
        put32(&mut e, 32, hashes[ordinal]);
        index.extend_from_slice(&e);
    }
    file.seek(SeekFrom::Start(index_offset))?;
    file.write_all(&index)?;
    file.sync_all()?;
    drop(file);
    let check = unsafe { memmap2::Mmap::map(&File::open(&temporary)?)? };
    EarthVt::parse(&check).map_err(|e| format!("validation: {e}"))?;
    drop(check);
    fs::rename(&temporary, out)?;
    eprintln!("earth-bake: wrote {} ({} pages, {:.2} GB) in {:.1?}", out.display(), keys.len(), file_bytes as f64 / 1e9, started.elapsed());
    Ok(())
}
