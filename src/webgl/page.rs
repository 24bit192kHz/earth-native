//! What the page does for the renderer (web/gl.js): WebGL objects by number,
//! draws, and reading the maps. Numbers are the page's; 0 is never one.

/// Texture formats (gl.js FORMATS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Format {
    Rgba8 = 0,
    Srgb8 = 1,
    R8 = 2,
    Rg8 = 3,
    Rgba16f = 4,
    R11g11b10f = 5,
    Rgba32f = 6,
    R32ui = 7,
    Rgb10a2 = 8,
    Bc4 = 9,
}

/// How a texture is read (a sum of these).
pub const REPEAT_U: u32 = 1;
pub const REPEAT_V: u32 = 2;
pub const LINEAR: u32 = 4;
/// Between its levels too, along the footprint.
pub const LEVELS: u32 = 8;

/// The programs (gl.js PROGRAMS, in the same order), and what their texture
/// units hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Program {
    /// star panorama, moon albedo, relief, heights, body points
    Sky = 0,
    /// star catalogue
    Stars = 1,
    /// body points, map, relief, rings
    Globe = 2,
    /// `webgl.rs` EARTH_UNITS
    Earth = 3,
    Aurora = 4,
    /// scene, coarse bloom
    Bloom = 5,
    /// scene, bloom: the Earth's camera stage into a still, then the other
    /// worlds'; the same two onto the page
    EarthStill = 6,
    WorldStill = 7,
    EarthScreen = 8,
    WorldScreen = 9,
    /// three stills
    Between = 10,
    /// as `Globe`: its luminance for the exposure meter
    Meter = 11,
}

/// Uniform blocks, by binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Block {
    Frame = 0,
    DayPages = 1,
    StaticPages = 2,
    Bodies = 3,
    Stars = 4,
    Bloom = 5,
    Camera = 6,
    Between = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Blend {
    None = 0,
    /// Over what is there, dimmed by the shader's own transmittance.
    Over = 1,
    /// Light added.
    Add = 2,
}

/// The maps read tile by tile (gl.js LAYERS).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum Layer {
    Day = 0,
    Relief = 1,
    Night = 2,
    Clouds = 3,
}

/// What a picture is timed as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Timed {
    Frame = 0,
    StillPart = 1,
    LastStillPart = 2,
    Between = 3,
}

/// How far a map or a tile has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    Awaited,
    /// Coarser than it will be.
    Usable,
    Complete,
    Failed,
}

mod raw {
    #[link(wasm_import_module = "page")]
    extern "C" {
        pub fn texture_make(format: u32, width: u32, height: u32, layers: u32, levels: u32, sampling: u32) -> u32;
        pub fn texture_drop(texture: u32);
        pub fn texture_put(texture: u32, level: u32, x: u32, y: u32, layer: u32, width: u32, height: u32, bytes: *const u8, length: u32);
        pub fn texture_levels(texture: u32);
        pub fn map_open(name: *const u8, length: u32, sampling: u32) -> u32;
        pub fn map_state(texture: u32) -> u32;
        pub fn tiles_state(layer: u32, level: u32, x: u32, y: u32) -> u32;
        pub fn tile_put(layer: u32, level: u32, x: u32, y: u32, atlas: u32, at_x: u32, at_y: u32);
        pub fn target_make(first: u32, second: u32, level: u32) -> u32;
        pub fn target_drop(target: u32);
        pub fn begin(target: u32, width: u32, height: u32, clear: u32);
        pub fn scissor(x: i32, y: i32, width: u32, height: u32);
        pub fn program_ready(program: u32) -> u32;
        pub fn block(binding: u32, bytes: *const u8, length: u32);
        pub fn bind(unit: u32, texture: u32);
        pub fn draw(program: u32, blend: u32, vertices: u32);
        pub fn time_begin(kind: u32);
        pub fn time_end();
        pub fn time_read(between: u32) -> f32;
        pub fn fence();
        pub fn fence_passed() -> u32;
        pub fn pixels_ask(target: u32, width: u32, height: u32);
        pub fn pixels_take(pixels: *mut f32, floats: u32) -> u32;
    }
}

/// The page's own picture.
pub const SCREEN: u32 = 0;

fn bytes_of<T>(value: &[T]) -> (*const u8, u32) {
    (value.as_ptr().cast(), std::mem::size_of_val(value) as u32)
}

fn arrival(state: u32) -> Arrival {
    match state {
        0 => Arrival::Awaited,
        1 => Arrival::Usable,
        2 => Arrival::Complete,
        _ => Arrival::Failed,
    }
}

/// A texture, freed when dropped.
#[derive(Debug, PartialEq, Eq)]
pub struct Texture(u32);

impl Texture {
    pub fn new(format: Format, width: u32, height: u32, levels: u32, sampling: u32) -> Self {
        Self::layered(format, width, height, 0, levels, sampling)
    }

    /// An array of `layers` (0: a plain texture).
    pub fn layered(format: Format, width: u32, height: u32, layers: u32, levels: u32, sampling: u32) -> Self {
        // SAFETY: plain numbers.
        Self(unsafe { raw::texture_make(format as u32, width, height, layers, levels, sampling) })
    }

    /// One texel.
    pub fn plain(texel: [u8; 4]) -> Self {
        let texture = Self::new(Format::Rgba8, 1, 1, 1, 0);
        texture.put(0, [0, 0, 0], [1, 1], &texel);
        texture
    }

    /// A map of data/maps.json, on its way from now on.
    pub fn map(name: &str, sampling: u32) -> Option<Self> {
        // SAFETY: the name is read before the call returns.
        let id = unsafe { raw::map_open(name.as_ptr(), name.len() as u32, sampling) };
        (id != 0).then_some(Self(id))
    }

    pub fn arrival(&self) -> Arrival {
        // SAFETY: a plain number.
        arrival(unsafe { raw::map_state(self.0) })
    }

    /// `at` is x, y and layer.
    pub fn put<T>(&self, level: u32, at: [u32; 3], size: [u32; 2], texels: &[T]) {
        let (bytes, length) = bytes_of(texels);
        // SAFETY: the bytes are read before the call returns.
        unsafe { raw::texture_put(self.0, level, at[0], at[1], at[2], size[0], size[1], bytes, length) };
    }

    /// Works its coarser levels out from the first.
    pub fn make_levels(&self) {
        // SAFETY: a plain number.
        unsafe { raw::texture_levels(self.0) };
    }

    pub fn bind(&self, unit: u32) {
        // SAFETY: plain numbers.
        unsafe { raw::bind(unit, self.0) };
    }
}

impl Drop for Texture {
    fn drop(&mut self) {
        // SAFETY: this number is not used again.
        unsafe { raw::texture_drop(self.0) };
    }
}

/// What a pass draws into: one or two textures. They must outlive its use.
#[derive(Debug)]
pub struct Target(u32);

impl Target {
    pub fn new(first: &Texture, second: Option<&Texture>, level: u32) -> Self {
        // SAFETY: plain numbers.
        Self(unsafe { raw::target_make(first.0, second.map_or(0, |texture| texture.0), level) })
    }

    pub fn id(&self) -> u32 {
        self.0
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        // SAFETY: this number is not used again.
        unsafe { raw::target_drop(self.0) };
    }
}

/// Opens a pass over all of `target` (`SCREEN` or a `Target::id`).
pub fn begin(target: u32, size: [u32; 2], clear: bool) {
    // SAFETY: plain numbers.
    unsafe { raw::begin(target, size[0], size[1], u32::from(clear)) };
}

pub fn scissor(rect: ash::vk::Rect2D) {
    // SAFETY: plain numbers.
    unsafe { raw::scissor(rect.offset.x, rect.offset.y, rect.extent.width, rect.extent.height) };
}

pub fn ready(program: Program) -> bool {
    // SAFETY: a plain number.
    unsafe { raw::program_ready(program as u32) != 0 }
}

/// Fills a uniform block; `value` is laid out as the shaders have it.
pub fn block<T: Copy>(block: Block, value: &T) {
    let (bytes, length) = bytes_of(std::slice::from_ref(value));
    // SAFETY: the bytes are read before the call returns.
    unsafe { raw::block(block as u32, bytes, length) };
}

pub fn draw(program: Program, blend: Blend, vertices: u32) {
    // SAFETY: plain numbers.
    unsafe { raw::draw(program as u32, blend as u32, vertices) };
}

/// How far the 4 x 4 tiles with this one have come. Asking calls for them.
pub fn tiles(layer: Layer, level: u32, x: u32, y: u32) -> Arrival {
    // SAFETY: plain numbers.
    arrival(unsafe { raw::tiles_state(layer as u32, level, x, y) })
}

/// Copies a tile that has arrived into an atlas.
pub fn put_tile(layer: Layer, level: u32, x: u32, y: u32, atlas: &Texture, at: [u32; 2]) {
    // SAFETY: plain numbers.
    unsafe { raw::tile_put(layer as u32, level, x, y, atlas.0, at[0], at[1]) };
}

pub fn time_begin(kind: Timed) {
    // SAFETY: a plain number.
    unsafe { raw::time_begin(kind as u32) };
}

pub fn time_end() {
    // SAFETY: no arguments.
    unsafe { raw::time_end() };
}

/// GPU time (ms) of the last picture, or of the last frame made between two.
pub fn time_read(between: bool) -> f32 {
    // SAFETY: a plain number.
    unsafe { raw::time_read(u32::from(between)) }
}

/// Marks this point of the GPU's work.
pub fn fence() {
    // SAFETY: no arguments.
    unsafe { raw::fence() };
}

/// The GPU got past the last mark.
pub fn fence_passed() -> bool {
    // SAFETY: no arguments.
    unsafe { raw::fence_passed() != 0 }
}

/// Asks for a target's pixels; they come some frames later.
pub fn ask_pixels(target: &Target, size: [u32; 2]) {
    // SAFETY: plain numbers.
    unsafe { raw::pixels_ask(target.0, size[0], size[1]) };
}

/// The pixels asked for, once they are here.
pub fn take_pixels(size: [u32; 2]) -> Option<Vec<[f32; 4]>> {
    let mut pixels = vec![[0.0_f32; 4]; (size[0] * size[1]) as usize];
    // SAFETY: the page writes at most as many floats as `pixels` holds.
    let here = unsafe { raw::pixels_take(pixels.as_mut_ptr().cast(), 4 * pixels.len() as u32) };
    (here != 0).then_some(pixels)
}
