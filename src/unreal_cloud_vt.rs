//! Dedicated 2D BC4 virtual-texture tile streamer directly over `unreal-clouds.bc4`.
//! Keeps the 8K mip 2..12 tail resident (21.3 MiB) and pages only visible 32K/16K
//! 256x256 (+4 px wrapped gutter = 264x264) tiles into a packed 2D BC4 atlas
//! (20.6 MiB, zero NVIDIA 2D-array slice padding), saving ~300 MiB VRAM and
//! eliminating the 682 MiB mmap+staging RSS spike with bit-exact 32K mip-0 quality.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::thread::{self, JoinHandle};

use crate::camera::SCENE_EARTH_RADIUS;
use crate::earthvt::TileKey;
use crate::packed_file::PackedFile;
use crate::star_panorama::StarPanoramaMip;
use crate::vt_feedback::OutputDescriptor;
use crate::vulkan::FrameUniforms;

pub const UNREAL_TILE_INTERIOR: u32 = 256;
pub const UNREAL_TILE_PADDED: u32 = 264;
pub const UNREAL_TILE_BLOCKS: u32 = UNREAL_TILE_PADDED / 4; // 66
pub const UNREAL_TILE_BYTES: usize = (UNREAL_TILE_BLOCKS as usize) * (UNREAL_TILE_BLOCKS as usize) * 8;
pub const UNREAL_STREAMED_MIPS: u16 = 2;
pub const UNREAL_ATLAS_COLS: u32 = 31;
pub const UNREAL_ATLAS_ROWS: u32 = 20;
pub const UNREAL_ATLAS_SLOTS: u32 = UNREAL_ATLAS_COLS * UNREAL_ATLAS_ROWS; // 620
pub const UNREAL_ATLAS_WIDTH: u32 = UNREAL_ATLAS_COLS * UNREAL_TILE_PADDED; // 8184
pub const UNREAL_ATLAS_HEIGHT: u32 = UNREAL_ATLAS_ROWS * UNREAL_TILE_PADDED; // 5280
pub const UNREAL_UPLOAD_BATCH: usize = 64;

/// How far a pixel's footprint is followed in a tile (`UNREAL_TILE_ANISOTROPY`
/// in `shaders/unreal_earth.glsl`): a slanted view reads finer levels.
pub const TILE_ANISOTROPY: f32 = 4.0;

const KM_PER_UNIT: f32 = 6378.137 / SCENE_EARTH_RADIUS;
const UNREAL_TEXEL_KM: f32 = 40075.0 / 32768.0;
const UP_CLOUD_KM: f32 = 11.4921;
/// `UNREAL_SHADOW_CLOUD_KM` in `shaders/unreal_earth.glsl`.
const SHADOW_CLOUD_KM: f32 = 4.0;
const UP_OFFSET1: [f32; 2] = [1.24662, 0.3];
const UP_OFFSET2: [f32; 2] = [-1.60263, 0.71429];
const UP_POLE_LAT_START: f32 = 0.88;
const UP_POLE_LAT_END: f32 = 0.965;

/// Extracts a 264x264 (66x66 BC4 blocks, 4-texel wrapped gutter on all 4 sides)
/// tile directly from a linear row-major BC4 mip level using `read_exact_at`.
pub fn read_wrapped_bc4_tile(
    file: &PackedFile,
    mip_offset: u64,
    mip_width: u32,
    mip_height: u32,
    tx: u32,
    ty: u32,
    dst: &mut [u8; UNREAL_TILE_BYTES],
) -> io::Result<()> {
    let bw = (mip_width / 4).max(1);
    let bh = (mip_height / 4).max(1);
    let inner_blocks = UNREAL_TILE_INTERIOR / 4; // 64
    let bx0 = (tx * inner_blocks + bw - 1) % bw;
    let row_bytes = (UNREAL_TILE_BLOCKS as usize) * 8; // 528
    for j in 0..UNREAL_TILE_BLOCKS {
        let by = (ty * inner_blocks + j + bh - 1) % bh;
        let row_file_off = mip_offset + u64::from(by) * u64::from(bw) * 8;
        let dst_row = &mut dst[j as usize * row_bytes..(j as usize + 1) * row_bytes];
        if bx0 + UNREAL_TILE_BLOCKS <= bw {
            file.read_exact_at(dst_row, row_file_off + u64::from(bx0) * 8)?;
        } else {
            let first = (bw - bx0) as usize;
            let first_bytes = first * 8;
            file.read_exact_at(&mut dst_row[..first_bytes], row_file_off + u64::from(bx0) * 8)?;
            file.read_exact_at(&mut dst_row[first_bytes..], row_file_off)?;
        }
    }
    Ok(())
}

/// Grid dimensions `(tiles_x, tiles_y)` for `unreal-clouds.bc4` mip `0` or `1`.
pub const fn mip_tile_grid(mip: u16) -> (u32, u32) {
    (128 >> mip, 64 >> mip)
}

pub struct UnrealCloudStreamer {
    req_tx: Option<SyncSender<TileKey>>,
    /// `None`: the tile could not be read.
    done_rx: Receiver<(TileKey, Option<Vec<u8>>)>,
    in_flight: HashSet<TileKey>,
    /// Never asked for again; the coarser level stays there.
    failed: HashSet<TileKey>,
    worker: Option<JoinHandle<()>>,
}

impl UnrealCloudStreamer {
    pub fn spawn(path: &Path, mips: [StarPanoramaMip; 2]) -> io::Result<Self> {
        let file = PackedFile::open(path)?;
        let (req_tx, req_rx) = mpsc::sync_channel::<TileKey>(512);
        let (done_tx, done_rx) = mpsc::sync_channel::<(TileKey, Option<Vec<u8>>)>(UNREAL_UPLOAD_BATCH * 2);
        let worker = thread::Builder::new()
            .name("earth-native-unreal-vt-io".to_string())
            .spawn(move || {
                let mut buf = [0u8; UNREAL_TILE_BYTES];
                while let Ok(key) = req_rx.recv() {
                    let read = mips.get(usize::from(key.mip)).is_some_and(|mip| {
                        read_wrapped_bc4_tile(&file, mip.byte_offset, mip.width, mip.height, key.x, key.y, &mut buf).is_ok()
                    });
                    if done_tx.send((key, read.then(|| buf.to_vec()))).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { req_tx: Some(req_tx), done_rx, in_flight: HashSet::new(), failed: HashSet::new(), worker: Some(worker) })
    }

    pub fn request_tiles(&mut self, wanted: &[TileKey], resident_check: impl Fn(TileKey) -> bool) {
        let Some(tx) = self.req_tx.as_ref() else { return };
        for &key in wanted {
            if resident_check(key) || self.in_flight.contains(&key) || self.failed.contains(&key) {
                continue;
            }
            match tx.try_send(key) {
                Ok(()) => { self.in_flight.insert(key); }
                Err(TrySendError::Full(_)) => break,
                Err(TrySendError::Disconnected(_)) => { self.req_tx = None; break; }
            }
        }
    }

    pub fn poll_ready(&mut self) -> Option<(TileKey, Vec<u8>)> {
        loop {
            match self.done_rx.try_recv() {
                Ok((key, payload)) => {
                    self.in_flight.remove(&key);
                    match payload {
                        Some(payload) => return Some((key, payload)),
                        None => self.failed.insert(key),
                    };
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.in_flight.clear();
                    return None;
                }
            }
        }
    }

    /// Tiles were asked for and have not come: frames must go on, also when
    /// nothing moves.
    pub fn busy(&self) -> bool {
        !self.in_flight.is_empty()
    }
}

impl Drop for UnrealCloudStreamer {
    fn drop(&mut self) {
        self.req_tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }

#[inline]
fn norm3(v: [f32; 3]) -> [f32; 3] {
    let l = dot3(v, v).sqrt().max(1.0e-12);
    [v[0] / l, v[1] / l, v[2] / l]
}

#[inline]
fn sphere_uv(n: [f32; 3]) -> [f32; 2] {
    let lon = n[1].atan2(n[0]);
    let u = (0.5 - lon * std::f32::consts::FRAC_1_PI * 0.5).rem_euclid(1.0);
    let v = (0.5 - n[2].clamp(-1.0, 1.0).asin() * std::f32::consts::FRAC_1_PI).clamp(0.0, 1.0);
    [u, v]
}

fn record_uv(counts: &mut HashMap<TileKey, u32>, u: f32, v: f32, lod: f32, allow_mip0: bool) {
    if lod >= f32::from(UNREAL_STREAMED_MIPS) {
        return;
    }
    let min_mip = u16::from(!allow_mip0);
    let mip = (lod.max(0.0).floor() as u16).clamp(min_mip, UNREAL_STREAMED_MIPS - 1);
    let wu = u.rem_euclid(1.0);
    let wv = v.rem_euclid(1.0);
    for m in mip..UNREAL_STREAMED_MIPS {
        let (gx, gy) = mip_tile_grid(m);
        let fx = wu * gx as f32;
        let fy = wv * gy as f32;
        let tx = (fx.floor() as u32).min(gx - 1);
        let ty = (fy.floor() as u32).min(gy - 1);
        *counts.entry(TileKey::new(0, m, tx, ty)).or_default() += 1;
        // Safety margin for 4-tap B-spline and sunward slope neighbor near borders.
        let lx = fx.fract();
        let ly = fy.fract();
        if m == mip && (lx < 0.05 || lx > 0.95) {
            let nx = if lx < 0.05 { (tx + gx - 1) % gx } else { (tx + 1) % gx };
            *counts.entry(TileKey::new(0, m, nx, ty)).or_default() += 1;
        }
        if m == mip && (ly < 0.05 || ly > 0.95) {
            let ny = if ly < 0.05 { (ty + gy - 1) % gy } else { (ty + 1) % gy };
            *counts.entry(TileKey::new(0, m, tx, ny)).or_default() += 1;
        }
    }
}

/// CPU feedback for `unreal-clouds.bc4`: casts a lightweight 64x32 ray grid per
/// visible output onto the 11.49 km cloud shell and emits visible mip 0/1 tiles
/// matching `shaders/unreal_earth.glsl` (dual tiled layers + planar polar cap).
pub fn collect_unreal_cloud_tiles(
    uniforms: FrameUniforms,
    outputs: &[OutputDescriptor],
    allow_mip0: bool,
) -> Vec<TileKey> {
    let mut counts: HashMap<TileKey, u32> = HashMap::new();
    let cam = uniforms.camera_position;
    let sun = uniforms.sun_direction;
    let cloud_r = SCENE_EARTH_RADIUS * (1.0 + UP_CLOUD_KM / 6378.137);
    let c_cam = dot3(cam, cam) - cloud_r * cloud_r;
    let canvas_w = uniforms.canvas.width.max(1.0);
    let canvas_h = uniforms.canvas.height.max(1.0);
    const COLS: u32 = 64;
    const ROWS: u32 = 32;

    for out in outputs {
        let pixel_angle = 2.0 * uniforms.tan_half_fov_y / out.physical_extent[1].max(1) as f32;
        for row in 0..ROWS {
            let fy = (row as f32 + 0.5) / ROWS as f32;
            let gy = out.viewport.y + fy * out.viewport.height;
            let ndc_y = 2.0 * (uniforms.focus_y - gy) / canvas_h;
            for col in 0..COLS {
                let fx = (col as f32 + 0.5) / COLS as f32;
                let gx = out.viewport.x + fx * out.viewport.width;
                let ndc_x = 2.0 * (gx - uniforms.focus_x) / canvas_w;
                let rx = ndc_x * uniforms.tan_half_fov_x;
                let ry = ndc_y * uniforms.tan_half_fov_y;
                let ray = norm3([
                    uniforms.forward[0] + uniforms.right[0] * rx + uniforms.up[0] * ry,
                    uniforms.forward[1] + uniforms.right[1] * rx + uniforms.up[1] * ry,
                    uniforms.forward[2] + uniforms.right[2] * rx + uniforms.up[2] * ry,
                ]);
                let b = dot3(cam, ray);
                let disc = b * b - c_cam;
                if disc <= 0.0 { continue; }
                let t = -b - disc.sqrt();
                if t <= 0.0 { continue; }
                let n = norm3([cam[0] + ray[0] * t, cam[1] + ray[1] * t, cam[2] + ray[2] * t]);
                let view_mu = (-dot3(n, ray)).max(0.15);
                // The footprint's short side, or a quarter of its long one.
                let footprint_km = (t * pixel_angle * KM_PER_UNIT * (1.0 / (view_mu * TILE_ANISOTROPY)).max(1.0)).max(0.05);
                let az = n[2].abs();
                if az < UP_POLE_LAT_END {
                    let uv = sphere_uv(n);
                    let lod = (footprint_km / UNREAL_TEXEL_KM).max(1.0e-4).log2() + 1.0;
                    record_uv(&mut counts, 2.0 * uv[0] + UP_OFFSET1[0], 2.0 * uv[1] + UP_OFFSET1[1], lod, allow_mip0);
                    record_uv(&mut counts, 2.0 * uv[0] + UP_OFFSET2[0], 2.0 * uv[1] + UP_OFFSET2[1], lod, allow_mip0);
                    if dot3(n, sun) > -0.05 {
                        let c = (n[0] * n[0] + n[1] * n[1]).sqrt().max(1.0e-4);
                        let eu = [n[1] / c, -n[0] / c, 0.0];
                        let ev = [n[2] * n[0] / c, n[2] * n[1] / c, -c];
                        // Where the ground's shadow reads the clouds.
                        let up_sun = SHADOW_CLOUD_KM / dot3(n, sun).max(0.04);
                        let up_view = (UP_CLOUD_KM - SHADOW_CLOUD_KM) / view_mu;
                        let lean = [0, 1, 2].map(|i| sun[i] * up_sun - ray[i] * up_view);
                        let sh = [2.0 * dot3(lean, eu) / (40075.0 * c), 2.0 * dot3(lean, ev) / 20037.5];
                        record_uv(&mut counts, 2.0 * uv[0] + UP_OFFSET1[0] + sh[0], 2.0 * uv[1] + UP_OFFSET1[1] + sh[1], lod, allow_mip0);
                        record_uv(&mut counts, 2.0 * uv[0] + UP_OFFSET2[0] + sh[0], 2.0 * uv[1] + UP_OFFSET2[1] + sh[1], lod, allow_mip0);
                    }
                }
                if az > UP_POLE_LAT_START {
                    let hemi = if n[2] >= 0.0 { 0.0 } else { 1.0 };
                    let p = [n[0] * 1.15, n[1] * 1.15];
                    let p2 = [0.60 * p[0] - 0.80 * p[1], 0.80 * p[0] + 0.60 * p[1]];
                    let lod = (footprint_km / (UNREAL_TEXEL_KM * 0.65)).max(1.0e-4).log2();
                    record_uv(&mut counts, p[0] * 0.85 + 0.17 + 0.43 * hemi, p[1] * 0.85 + 0.31 + 0.37 * hemi, lod, allow_mip0);
                    record_uv(&mut counts, p2[0] * 1.25 + 0.61 - 0.29 * hemi, p2[1] * 1.25 + 0.73 - 0.41 * hemi, lod + 0.5, allow_mip0);
                }
            }
        }
    }
    let mut keys: Vec<(TileKey, u32)> = counts.into_iter().collect();
    // Upload mip 1 before mip 0 so coarser tiles fill first on jump cuts.
    keys.sort_by(|a, b| b.0.mip.cmp(&a.0.mip).then_with(|| b.1.cmp(&a.1)).then_with(|| a.0.cmp(&b.0)));
    let max_slots = (UNREAL_ATLAS_SLOTS as usize).saturating_sub(UNREAL_ATLAS_SLOTS as usize / 10);
    keys.truncate(max_slots);
    keys.into_iter().map(|(k, _)| k).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_shader_reads_the_levels_that_are_asked_for() {
        let shader = include_str!("../shaders/unreal_earth.glsl");
        assert!(shader.contains(&format!("UNREAL_TILE_ANISOTROPY = {TILE_ANISOTROPY:.1};")));
    }

    #[test]
    fn wrapped_bc4_tile_wraps_all_four_borders() {
        let dir = std::env::temp_dir().join(format!("earth-native-uvt-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("mip.bc4");
        // Synthetic 512x512 BC4 image (128x128 blocks = 2x2 tiles).
        let (bw, bh) = (128u32, 128u32);
        let mut raw = vec![0u8; (bw * bh * 8) as usize];
        for by in 0..bh {
            for bx in 0..bw {
                let off = ((by * bw + bx) * 8) as usize;
                raw[off..off + 4].copy_from_slice(&bx.to_le_bytes());
                raw[off + 4..off + 8].copy_from_slice(&by.to_le_bytes());
            }
        }
        std::fs::File::create(&path).expect("create").write_all(&raw).expect("write");
        let file = PackedFile::open(&path).expect("open");
        let mut tile = [0u8; UNREAL_TILE_BYTES];
        read_wrapped_bc4_tile(&file, 0, 512, 512, 0, 0, &mut tile).expect("read tile 0,0");
        // Top-left gutter block (0, 0) wraps to (bw-1, bh-1) = (127, 127).
        assert_eq!(u32::from_le_bytes(tile[0..4].try_into().expect("x")), 127);
        assert_eq!(u32::from_le_bytes(tile[4..8].try_into().expect("y")), 127);
        // Interior origin (1, 1) in tile corresponds to block (0, 0).
        let off_1_1 = (66 + 1) * 8;
        assert_eq!(u32::from_le_bytes(tile[off_1_1..off_1_1 + 4].try_into().expect("x")), 0);
        assert_eq!(u32::from_le_bytes(tile[off_1_1 + 4..off_1_1 + 8].try_into().expect("y")), 0);
        // Bottom-right gutter block (65, 65) of tile (1, 1) wraps to (0, 0).
        read_wrapped_bc4_tile(&file, 0, 512, 512, 1, 1, &mut tile).expect("read tile 1,1");
        let off_last = (65 * 66 + 65) * 8;
        assert_eq!(u32::from_le_bytes(tile[off_last..off_last + 4].try_into().expect("x")), 0);
        assert_eq!(u32::from_le_bytes(tile[off_last + 4..off_last + 8].try_into().expect("y")), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
