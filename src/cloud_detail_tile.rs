//! Fine cloud structure for the max-realism look, drawn where a pixel is finer
//! than the 32K cloud map's 0.6 km texels (`unreal_cloud_detail` in
//! `shaders/unreal_earth.glsl`).
//!
//! Clouds look alike over a wide range of sizes, so the map is its own detail:
//! the cloudiest stretch of its 8K level, with the large shapes taken out and
//! the contrast evened, made to tile and read 32 times finer. Generated noise
//! was tried first and printed the same popcorn over every cloud.
//!
//! The slope is stored beside the height, so one read both breaks up the cloud
//! and lights it. The tile's fourth channel holds what the night map's 0.6 km
//! texels cannot: the lamps of streets and villages (`unreal_city_lights`).

use crate::star_panorama::StarPanoramaMip;

pub const SIZE: usize = 1024;
/// The side of one tile on the ground; the shader's lattice repeats the tile a
/// whole number of times around the globe at this size.
pub const TILE_KM: f32 = 156.1;
/// Stored as 128/255 + value / range: heights in standard deviations, slopes
/// in standard deviations per km.
const HEIGHT_RANGE: f32 = 8.0;
const SLOPE_RANGE: f32 = 16.0;
/// The lamps' brightness beside their mean at 255 (4.0 in the shader).
const LAMP_RANGE: f32 = 4.0;
/// Texels over which the tile's edges fade into each other.
const SEAM: usize = 128;
const PATCH: usize = SIZE + SEAM;
/// Levels between the one the patch is cut from and the one it is chosen on.
const CHOICE: usize = 3;

pub struct DetailTile {
    pub mips: Vec<StarPanoramaMip>,
    pub bytes: Vec<u8>,
}

/// The eight values of a BC4 block and the sixteen indices into them.
fn decode_block(block: &[u8]) -> [f32; 16] {
    let (a, b) = (f32::from(block[0]), f32::from(block[1]));
    let mut palette = [a, b, 0.0, 0.0, 0.0, 0.0, 0.0, 255.0];
    let steps = if block[0] > block[1] { 7 } else { 5 };
    for k in 1..steps {
        palette[k + 1] = ((steps - k) as f32 * a + k as f32 * b) / steps as f32;
    }
    let bits = block[2..8].iter().rev().fold(0u64, |bits, byte| bits << 8 | u64::from(*byte));
    std::array::from_fn(|t| palette[(bits >> (3 * t) & 7) as usize] / 255.0)
}

/// A `width` x `height` window of a BC4 level; its corner lies on a block's.
fn decode_window(bytes: &[u8], mip: &StarPanoramaMip, x: usize, y: usize, width: usize, height: usize) -> Option<Vec<f32>> {
    let columns = mip.width as usize / 4;
    let mut out = vec![0.0; width * height];
    for by in 0..height / 4 {
        for bx in 0..width / 4 {
            let at = mip.byte_offset as usize + ((y / 4 + by) * columns + x / 4 + bx) * 8;
            let texels = decode_block(bytes.get(at..at + 8)?);
            for (t, value) in texels.into_iter().enumerate() {
                out[(by * 4 + t / 4) * width + bx * 4 + t % 4] = value;
            }
        }
    }
    Some(out)
}

/// Three box blurs along both axes: a Gaussian of about `radius` texels.
fn blur(field: &[f32], side: usize, radius: usize) -> Vec<f32> {
    let mut field = field.to_vec();
    for _ in 0..6 {
        // Each pass blurs the rows and turns the field over.
        field = crate::sky::parallel_map(side, |x| {
            let mut sum: f32 = (0..=radius).map(|i| field[x * side + i]).sum();
            let mut line = Vec::with_capacity(side);
            for i in 0..side {
                let (low, high) = (i.saturating_sub(radius), (i + radius).min(side - 1));
                line.push(sum / (high - low + 1) as f32);
                if i + radius + 1 < side {
                    sum += field[x * side + i + radius + 1];
                }
                if i >= radius {
                    sum -= field[x * side + i - radius];
                }
            }
            line
        })
        .into_iter()
        .enumerate()
        .fold(vec![0.0; side * side], |mut turned, (row, line)| {
            for (i, value) in line.into_iter().enumerate() {
                turned[i * side + row] = value;
            }
            turned
        });
    }
    field
}

/// Cut the tile from the cloud map's levels from 8K down (`bytes`, BC4), or
/// `None` where the map is not laid out so.
pub fn bake(bytes: &[u8], mips: &[StarPanoramaMip]) -> Option<DetailTile> {
    let (fine, coarse) = (mips.first()?, mips.get(CHOICE)?);
    let (width, height) = (coarse.width as usize, coarse.height as usize);
    if fine.width != 8192 || fine.height != 4096 || (width, height) != (1024, 512) {
        return None;
    }
    // The stretch with the most half-clear cloud, off the poles (the map's
    // columns crowd there): summed areas over the coarse level.
    let small = decode_window(bytes, coarse, 0, 0, width, height)?;
    let mut sums = vec![0u32; (width + 1) * (height + 1)];
    for y in 0..height {
        for x in 0..width {
            let cloudy = u32::from((0.12..0.9).contains(&small[y * width + x]));
            sums[(y + 1) * (width + 1) + x + 1] =
                cloudy + sums[y * (width + 1) + x + 1] + sums[(y + 1) * (width + 1) + x] - sums[y * (width + 1) + x];
        }
    }
    let side = PATCH >> CHOICE;
    let area = |x: usize, y: usize| {
        let at = |x: usize, y: usize| sums[y * (width + 1) + x];
        at(x + side, y + side) + at(x, y) - at(x + side, y) - at(x, y + side)
    };
    let (x, y) = (height / 5..height * 4 / 5 - side)
        .step_by(4)
        .flat_map(|y| (0..width - side).step_by(4).map(move |x| (x, y)))
        .max_by_key(|&(x, y)| area(x, y))?;
    let patch = decode_window(bytes, fine, x << CHOICE, y << CHOICE, PATCH, PATCH)?;

    // Out with shapes over ~3 km, which the map draws itself, and the same
    // contrast everywhere.
    let smooth = blur(&patch, PATCH, 7);
    let fine: Vec<f32> = patch.iter().zip(&smooth).map(|(v, s)| v - s).collect();
    let power = blur(&fine.iter().map(|v| v * v).collect::<Vec<_>>(), PATCH, 28);
    let even: Vec<f32> = fine.iter().zip(&power).map(|(v, p)| v / (p.max(0.0).sqrt() + 0.008)).collect();

    // The first SEAM texels fade in from those past the far edge, their
    // squares summing to one so the contrast holds.
    let fade = |i: usize| if i < SEAM { (std::f32::consts::FRAC_PI_2 * (i as f32 + 0.5) / SEAM as f32).sin_cos() } else { (1.0, 0.0) };
    let mut field: Vec<f32> = (0..SIZE * SIZE)
        .map(|index| {
            let (x, y) = (index % SIZE, index / SIZE);
            let ((near_x, far_x), (near_y, far_y)) = (fade(x), fade(y));
            let row = |y: usize| near_x * even[y * PATCH + x] + if far_x > 0.0 { far_x * even[y * PATCH + x + SIZE] } else { 0.0 };
            near_y * row(y) + if far_y > 0.0 { far_y * row(y + SIZE) } else { 0.0 }
        })
        .collect();
    let mean = field.iter().sum::<f32>() / field.len() as f32;
    let deviation = (field.iter().map(|h| (h - mean) * (h - mean)).sum::<f32>() / field.len() as f32).sqrt().max(1.0e-6);
    field.iter_mut().for_each(|h| *h = (*h - mean) / deviation);
    Some(encode(&field, &lamps()))
}

/// An even random number for a texel.
fn random(x: usize, y: usize, salt: u32) -> f32 {
    let mut state = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ salt.wrapping_mul(0xcb1a_b31f);
    state = (state ^ state >> 16).wrapping_mul(0x7feb_352d);
    state = (state ^ state >> 15).wrapping_mul(0x846c_a68b);
    (state ^ state >> 16) as f32 / u32::MAX as f32
}

/// How unevenly a town's light lies on the ground below the 0.6 km the night
/// map holds: squares, main streets and dark parks, 0.5 to 1.5 km across and
/// mostly within a factor of two. (Single lamps and a net of roads were tried
/// first and read as squiggles: in the crew's photos a village is a soft dot.)
/// The mean is 1, so a town keeps the light measured there.
fn lamps() -> Vec<f32> {
    // Noise over the tile and a margin of its other edge, so that it repeats.
    const MARGIN: usize = 32;
    const SIDE: usize = SIZE + 2 * MARGIN;
    let noise = |radius: usize, salt: u32| -> Vec<f32> {
        let grain: Vec<f32> = (0..SIDE * SIDE)
            .map(|i| random((i % SIDE + SIZE - MARGIN) % SIZE, (i / SIDE + SIZE - MARGIN) % SIZE, salt) - 0.5)
            .collect();
        let smooth = blur(&grain, SIDE, radius);
        let field: Vec<f32> = (0..SIZE * SIZE).map(|i| smooth[(i / SIZE + MARGIN) * SIDE + i % SIZE + MARGIN]).collect();
        let deviation = (field.iter().map(|v| v * v).sum::<f32>() / field.len() as f32).sqrt();
        field.into_iter().map(|v| v / deviation).collect()
    };
    let mut field: Vec<f32> = noise(1, 1).iter().zip(&noise(3, 2)).map(|(fine, wide)| (0.38 * fine + 0.35 * wide).exp()).collect();
    for _ in 0..3 {
        let mean = field.iter().sum::<f32>() / field.len() as f32;
        field.iter_mut().for_each(|light| *light = (*light / mean).min(LAMP_RANGE));
    }
    field
}

/// BGRA mips, finest first: the height in R, its slopes along the tile's axes
/// in G and B, the lamps in A.
fn encode(field: &[f32], lamps: &[f32]) -> DetailTile {
    let per_km = SIZE as f32 / TILE_KM * 0.5;
    let at = |x: usize, y: usize| field[(y % SIZE) * SIZE + x % SIZE];
    let mut level: Vec<[f32; 4]> = (0..SIZE * SIZE)
        .map(|index| {
            let (x, y) = (index % SIZE, index / SIZE);
            [at(x, y), (at(x + 1, y) - at(x + SIZE - 1, y)) * per_km, (at(x, y + 1) - at(x, y + SIZE - 1)) * per_km, lamps[index]]
        })
        .collect();
    let byte = |value: f32, range: f32| (128.5 + value / range * 255.0).clamp(0.0, 255.0) as u8;
    let (mut mips, mut bytes, mut side) = (Vec::new(), Vec::new(), SIZE);
    loop {
        mips.push(StarPanoramaMip { byte_offset: bytes.len() as u64, width: side as u32, height: side as u32 });
        for [height, along, across, lamps] in &level {
            bytes.extend([byte(*across, SLOPE_RANGE), byte(*along, SLOPE_RANGE), byte(*height, HEIGHT_RANGE),
                (0.5 + lamps / LAMP_RANGE * 255.0) as u8]);
        }
        if side == 1 {
            return DetailTile { mips, bytes };
        }
        let half = side / 2;
        level = (0..half * half)
            .map(|index| {
                let (x, y) = (2 * (index % half), 2 * (index / half));
                let texels = [y * side + x, y * side + x + 1, (y + 1) * side + x, (y + 1) * side + x + 1];
                [0, 1, 2, 3].map(|c| texels.iter().map(|t| level[*t][c]).sum::<f32>() * 0.25)
            })
            .collect();
        side = half;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cloud map of blocky noise in the levels the renderer hands over.
    fn map() -> (Vec<u8>, Vec<StarPanoramaMip>) {
        let (mut bytes, mut mips) = (Vec::new(), Vec::new());
        let mut state = 0x1234_5678_9abc_def1u64;
        for level in 0..4 {
            let (width, height) = (8192u32 >> level, 4096u32 >> level);
            mips.push(StarPanoramaMip { byte_offset: bytes.len() as u64, width, height });
            for _ in 0..width / 4 * (height / 4) {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                bytes.extend(state.to_le_bytes());
            }
        }
        (bytes, mips)
    }

    #[test]
    fn a_bc4_block_decodes() {
        // Indices 0..7 then 0..7, both palettes.
        let bits = (0..16u64).fold(0, |bits, t| bits | (t % 8) << (3 * t));
        let block = |a: u8, b: u8| [&[a, b][..], &bits.to_le_bytes()[..6]].concat();
        let eight = decode_block(&block(210, 0)).map(|v| (v * 255.0).round());
        assert_eq!(eight[..8], [210.0, 0.0, 180.0, 150.0, 120.0, 90.0, 60.0, 30.0]);
        let six = decode_block(&block(0, 200)).map(|v| (v * 255.0).round());
        assert_eq!(six[8..], [0.0, 200.0, 40.0, 80.0, 120.0, 160.0, 0.0, 255.0]);
    }

    #[test]
    fn a_blur_keeps_a_flat_field_and_spreads_a_point() {
        assert!(blur(&vec![0.4; 64 * 64], 64, 5).iter().all(|v| (v - 0.4).abs() < 1.0e-4));
        let mut point = vec![0.0; 64 * 64];
        point[32 * 64 + 30] = 1.0;
        let spread = blur(&point, 64, 3);
        assert!((spread.iter().sum::<f32>() - 1.0).abs() < 1.0e-3);
        assert!(spread[32 * 64 + 30] > spread[32 * 64 + 34] && (spread[32 * 64 + 34] - spread[36 * 64 + 30]).abs() < 1.0e-5);
    }

    #[test]
    fn the_tile_repeats_without_an_edge_and_averages_to_nothing() {
        let (bytes, mips) = map();
        let tile = bake(&bytes, &mips).expect("an 8K map");
        assert_eq!(tile.mips.len(), 11);
        assert_eq!(tile.bytes.len(), tile.mips.iter().map(|m| (m.width * m.height * 4) as usize).sum::<usize>());
        // The coarsest texel is the mean: no height, no slope, so the clouds
        // keep their amount from afar.
        let last = &tile.bytes[tile.bytes.len() - 4..];
        assert!(last[..3].iter().all(|v| (126..=130).contains(v)), "{last:?}");
        // Nor do the lamps change a town's light.
        assert!((63..=65).contains(&last[3]), "{last:?}");
        let height = |x: usize, y: usize| f32::from(tile.bytes[(y * SIZE + x) * 4 + 2]);
        let step = |a: usize, b: usize| (0..SIZE).map(|i| (height(a, i) - height(b, i)).abs() + (height(i, a) - height(i, b)).abs()).sum::<f32>();
        // Beside another edge between two BC4 blocks, as the tile's own is.
        assert!(step(SIZE - 1, 0) < 1.1 * step(499, 500), "{} {}", step(SIZE - 1, 0), step(499, 500));
    }

    #[test]
    fn the_lamps_vary_softly_and_repeat_without_an_edge() {
        let lamps = lamps();
        let mean = lamps.iter().sum::<f32>() / lamps.len() as f32;
        assert!((mean - 1.0).abs() < 0.01, "{mean}");
        let share = |test: &dyn Fn(f32) -> bool| lamps.iter().filter(|v| test(**v)).count() as f32 / lamps.len() as f32;
        assert!((0.75..0.95).contains(&share(&|v| (0.45..2.0).contains(&v))) && share(&|v| v >= LAMP_RANGE) < 0.01);
        let step = |a: usize, b: usize| (0..SIZE).map(|i| (lamps[i * SIZE + a] - lamps[i * SIZE + b]).abs() + (lamps[a * SIZE + i] - lamps[b * SIZE + i]).abs()).sum::<f32>();
        assert!(step(SIZE - 1, 0) < 1.15 * step(511, 512), "{} {}", step(SIZE - 1, 0), step(511, 512));
        assert!(include_str!("../shaders/unreal_earth.glsl").contains("float streets = 4.0 * textureGrad(tiling_noise"));
    }

    #[test]
    fn a_map_of_another_size_has_no_tile() {
        let (bytes, mut mips) = map();
        mips[0].width = 4096;
        assert!(bake(&bytes, &mips).is_none());
        assert!(bake(&bytes[..1000], &map().1).is_none());
    }

    #[test]
    fn the_shader_lattice_repeats_the_tile_around_the_globe() {
        let shader = include_str!("../shaders/unreal_earth.glsl");
        assert!(shader.contains("const mat2 UNREAL_DETAIL_LATTICE = mat2(230.0, 114.0, -57.0, 115.0);"));
        // Tiles per km eastward and southward on the equator.
        let (east, south) = ([230.0 / 40075.0_f32, 114.0 / 40075.0], [-57.0 / 20037.5_f32, 115.0 / 20037.5]);
        for axis in [east, south] {
            let km = 1.0 / axis[0].hypot(axis[1]);
            assert!((km - TILE_KM).abs() < 0.5, "{km}");
        }
        assert!((east[0] * south[0] + east[1] * south[1]).abs() < 1.0e-7);
    }
}
