//! The maps too large to hold whole: the ground, its relief and its lamps,
//! and the clouds. What the view needs of them lies in atlases of 264-pixel
//! tiles; one array of page tables says where. The page reads and decodes the
//! tiles (web/gl.js), four by four; this asks for them and gives them places.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{page::{self, Arrival, Block, Format, Layer, Texture, LINEAR}, RendererResult};
use crate::{
    camera::SCENE_EARTH_RADIUS,
    earthvt::{LayerDescriptor, PixelFormat, TextureChannel, TileKey, TileRequest},
    frame::*,
    unreal_cloud_vt::{collect_unreal_cloud_tiles, mip_tile_grid, UNREAL_ATLAS_COLS, UNREAL_ATLAS_SLOTS},
    vt_feedback::{Feedback, OutputDescriptor},
};

const TILE: u32 = 264;
/// Tiles are read four by four.
const GROUP: u32 = 4;
/// Where the page tables of the three lie in their array
/// (earth_textured.frag STATIC_PAGES, CLOUD_PAGES): the ground's twelve
/// levels, the four of relief and lamps, the clouds' two.
const STATIC_PAGES: u32 = 12;
const CLOUD_PAGES: u32 = 20;
const PAGE_LAYERS: u32 = 22;
const PAGES: [u32; 2] = [512, 256];
const NO_PAGE: u32 = u32::MAX;
/// Tiles copied into the atlases a refresh of the display: 7 MB at most.
const TILES_A_REFRESH: usize = 24;

const DAY: LayerDescriptor = LayerDescriptor {
    id: 1,
    channel: TextureChannel::DayColor,
    format: PixelFormat::Bc7,
    mip_count: 12,
    base_width: 131_072,
    base_height: 65_536,
    first_index: 0,
    index_count: 0,
    flags: 0,
};
/// Relief and lamps. (More levels than are read: the coarser ones are held
/// whole.)
const STATIC: LayerDescriptor = LayerDescriptor {
    id: 0x8001,
    channel: TextureChannel::NightEmission,
    format: PixelFormat::Bc4,
    mip_count: 9,
    base_width: 65_536,
    base_height: 32_768,
    first_index: 0,
    index_count: 0,
    flags: 0,
};
const CLOUDS_ID: u16 = 0;

/// Atlases of one shape, and which tile lies where in them.
struct Pool {
    slots: VtSlotAllocator,
    columns: u32,
    first_page: u32,
    atlases: Vec<(Layer, Texture)>,
}

impl Pool {
    fn new(slots: u32, columns: u32, first_page: u32, atlases: &[(Layer, Format)]) -> RendererResult<Self> {
        let size = [columns * TILE, slots.div_ceil(columns) * TILE];
        Ok(Self {
            slots: VtSlotAllocator::new(slots)?,
            columns,
            first_page,
            atlases: atlases.iter().map(|(layer, format)| (*layer, Texture::new(*format, size[0], size[1], 1, LINEAR))).collect(),
        })
    }

    fn square(slots: u32, first_page: u32, atlases: &[(Layer, Format)]) -> RendererResult<Self> {
        Self::new(slots, slots.isqrt() + u32::from(slots.isqrt().pow(2) < slots), first_page, atlases)
    }

    /// How far a tile has come: as far as its slowest layer.
    fn arrival(&self, key: TileKey, known: &mut HashMap<(Layer, u32, u32, u32), Arrival>) -> Arrival {
        let mut whole = Arrival::Complete;
        for (layer, _) in &self.atlases {
            let level = u32::from(key.mip);
            let group = (*layer, level, key.x / GROUP, key.y / GROUP);
            match *known.entry(group).or_insert_with(|| page::tiles(*layer, level, key.x, key.y)) {
                Arrival::Failed => return Arrival::Failed,
                Arrival::Complete => {}
                _ => whole = Arrival::Awaited,
            }
        }
        whole
    }

    /// Gives an arrived tile a place, the least seen one's if none is free.
    fn place(&mut self, key: TileKey, pages: &Texture) {
        let Some(VtSlotAllocation { slot, evicted }) = self.slots.request(key) else { return };
        let level = u32::from(key.mip);
        for (layer, atlas) in &self.atlases {
            page::put_tile(*layer, level, key.x, key.y, atlas, [slot % self.columns * TILE, slot / self.columns * TILE]);
        }
        let write = |key: TileKey, slot: u32| pages.put(0, [key.x, key.y, self.first_page + u32::from(key.mip)], [1, 1], &[slot]);
        if let Some(evicted) = evicted {
            write(evicted, NO_PAGE);
        }
        write(key, slot);
        self.slots.mark_resident(slot, key);
    }

    fn params(&self, base: [u32; 2], levels: u32, pages: [u32; 2]) -> VtParams {
        VtParams {
            base_dimensions_mip_count_enabled: [base[0], base[1], levels, 1],
            page_table_dimensions_slots_tile_size: [pages[0], pages[1], self.slots.states().len() as u32, TILE],
        }
    }
}

pub struct Tiles {
    pages: Texture,
    /// The ground, relief and lamps, the clouds.
    pools: [Pool; 3],
    feedback: Feedback,
    frame: u64,
    /// When, and at which view, the tiles in sight were last worked out.
    looked: Option<(u64, [f32; 7])>,
    /// Wanted and not here, the most seen first: the pool and the tile.
    missing: Vec<(usize, TileKey)>,
    /// Those in sight (ground, relief and lamps), for `status`.
    pub wanted: (usize, usize),
}

impl Tiles {
    /// `pixels`: those of the scene, which the atlases are made for.
    pub fn new(pixels: u64) -> RendererResult<Self> {
        let pages = Texture::layered(Format::R32ui, PAGES[0], PAGES[1], PAGE_LAYERS, 1, 0);
        let empty = vec![NO_PAGE; (PAGES[0] * PAGES[1]) as usize];
        (0..PAGE_LAYERS).for_each(|layer| pages.put(0, [0, 0, layer], PAGES, &empty));
        // About one texel a pixel is in sight at a time; several times that
        // are held, so that turning back reads nothing again.
        let day = (pixels * 6 / 65_536).clamp(256, 961) as u32;
        Ok(Self {
            pages,
            pools: [
                Pool::square(day, 0, &[(Layer::Day, Format::Srgb8)])?,
                Pool::square(day * 2 / 3, STATIC_PAGES, &[(Layer::Relief, Format::Rg8), (Layer::Night, Format::Bc4)])?,
                Pool::new(UNREAL_ATLAS_SLOTS, UNREAL_ATLAS_COLS, CLOUD_PAGES, &[(Layer::Clouds, Format::R8)])?,
            ],
            feedback: Feedback::default(),
            frame: 0,
            looked: None,
            missing: Vec::new(),
            wanted: (0, 0),
        })
    }

    /// The atlases as the Earth's shader reads them: the pages, the ground,
    /// its relief, its lamps, the clouds.
    pub fn textures(&self) -> [&Texture; 5] {
        let atlas = |pool: usize, index: usize| &self.pools[pool].atlases[index].1;
        [&self.pages, atlas(0, 0), atlas(1, 0), atlas(1, 1), atlas(2, 0)]
    }

    pub fn write_params(&self) {
        page::block(Block::DayPages, &self.pools[0].params([DAY.base_width, DAY.base_height], DAY.mip_count.into(), PAGES));
        page::block(Block::StaticPages, &self.pools[1].params([STATIC.base_width, STATIC.base_height],
            static_vt_mips(STATIC).into(), PAGES.map(|pages| pages / 2)));
    }

    /// Something in sight is still coarser than it will be.
    pub fn busy(&self) -> bool {
        !self.missing.is_empty()
    }

    pub fn resident_bytes(&self) -> u64 {
        let texel = [4.0, 2.5, 1.0];
        self.pools.iter().zip(texel).map(|(pool, bytes)| {
            let held = pool.slots.states().iter().filter(|state| matches!(state, VtSlotState::Resident(_))).count();
            (held as f64 * f64::from(TILE * TILE) * bytes) as u64
        }).sum()
    }

    /// Every few frames, and at once after a jump, works out which tiles are
    /// in sight; places what has arrived.
    pub fn update(&mut self, uniforms: FrameUniforms, output: OutputDescriptor) {
        let view = [uniforms.camera_position[0], uniforms.camera_position[1], uniforms.camera_position[2],
            uniforms.forward[0], uniforms.forward[1], uniforms.forward[2], uniforms.tan_half_fov_x];
        let due = self.looked.is_none_or(|(frame, last)| self.frame.wrapping_sub(frame) >= VT_FEEDBACK_INTERVAL || {
            let length = |v: [f32; 3]| v.iter().map(|c| c * c).sum::<f32>().sqrt();
            let moved = length([view[0] - last[0], view[1] - last[1], view[2] - last[2]]);
            let altitude = (length([view[0], view[1], view[2]]) - SCENE_EARTH_RADIUS).max(1.0e-3);
            let turned = view[3] * last[3] + view[4] * last[4] + view[5] * last[5];
            moved > 0.01 * altitude || turned < 0.99996 || (view[6] / last[6] - 1.0).abs() > 0.01
        });
        if due {
            self.looked = Some((self.frame, view));
            self.look(uniforms, output);
        }
        self.frame = self.frame.wrapping_add(1);
        self.place_arrived();
    }

    /// Gives what has arrived its place. Between two pictures, not in one.
    pub fn place_arrived(&mut self) {
        let mut known = HashMap::new();
        let mut placed = 0;
        let Self { pages, pools, missing, .. } = self;
        missing.retain(|(pool, key)| match pools[*pool].arrival(*key, &mut known) {
            Arrival::Complete if placed < TILES_A_REFRESH => {
                pools[*pool].place(*key, pages);
                placed += 1;
                false
            }
            Arrival::Failed => false,
            _ => true,
        });
    }

    fn look(&mut self, uniforms: FrameUniforms, output: OutputDescriptor) {
        let (statics, mut day): (Vec<_>, Vec<_>) = self.feedback.collect_requests(uniforms, &[output], &[DAY, STATIC], self.frame)
            .into_iter().partition(|request| request.key.layer == STATIC.id);
        // Of relief and lamps the levels read in tiles, each with the next
        // coarser one, which the shader blends into it.
        let levels = static_vt_mips(STATIC);
        let mut wanted = BTreeMap::<TileKey, TileRequest>::new();
        for request in statics.into_iter().filter(|request| request.key.mip < levels) {
            let key = request.key;
            let parent = (key.mip + 1 < levels).then(|| TileKey::new(key.layer, key.mip + 1, key.x / 2, key.y / 2));
            for key in std::iter::once(key).chain(parent) {
                let entry = wanted.entry(key).or_insert(TileRequest::visible(key, 0, request.requested_frame));
                entry.priority = entry.priority.saturating_add(request.priority);
            }
        }
        let mut statics: Vec<_> = wanted.into_values().collect();
        statics.sort_by(|left, right| right.priority.cmp(&left.priority).then_with(|| left.key.cmp(&right.key)));
        self.wanted = (day.len(), statics.len());
        fit_requests_to_slots(&mut day, self.pools[0].slots.states().len());
        fit_requests_to_slots(&mut statics, self.pools[1].slots.states().len());
        let keys = |requests: Vec<TileRequest>| requests.into_iter().map(|request| request.key).collect::<Vec<_>>();
        let clouds = collect_unreal_cloud_tiles(uniforms, &[output], true).into_iter()
            .map(|key| TileKey { layer: CLOUDS_ID, ..key })
            .filter(|key| { let (columns, rows) = mip_tile_grid(key.mip); key.x < columns && key.y < rows })
            .collect();
        self.missing.clear();
        for (index, keys) in [keys(day), keys(statics), clouds].into_iter().enumerate() {
            let pool = &mut self.pools[index];
            pool.slots.touch_visible(&keys.iter().copied().collect::<HashSet<_>>());
            self.missing.extend(keys.into_iter().filter(|key| !pool.slots.holds(*key)).map(|key| (index, key)));
        }
    }
}
