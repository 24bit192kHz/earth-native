//! The web page's side of the app (web/main.js): it starts the app, tells it
//! the canvas's size and each refresh of the display, and passes on what is
//! dragged and asked. Everything else is as on a desktop with one monitor.

use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use ash::vk;

use super::{NativeApp, OutputState, OutputTransform, PixelSize};
use crate::{
    camera::Vec2,
    vulkan::{LogicalRect, Renderer, RendererResult, SurfaceSource, LAMP_MAP},
};

const OUTPUT: u32 = 1;

/// What the page's loop remembers from one refresh to the next.
#[derive(Default)]
pub struct WebParts {
    /// When the next frame is wanted; None: at once.
    due: Option<Instant>,
    /// The last refresh got a frame.
    drew: bool,
}

thread_local! {
    static APP: RefCell<Option<NativeApp>> = const { RefCell::new(None) };
    /// The answer to the last request.
    static ANSWER: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Does something with the running app; None before `start`.
fn with_app<T>(act: impl FnOnce(&mut NativeApp) -> T) -> Option<T> {
    APP.with_borrow_mut(|app| app.as_mut().map(act))
}

impl NativeApp {
    fn web_resize(&mut self, width: u32, height: u32) -> RendererResult<()> {
        let size = Vec2::new(width as f32, height as f32);
        self.outputs.insert(OUTPUT, OutputState {
            name: Some("page".to_owned()),
            mode: PixelSize::new(width, height),
            scale: 1,
            transform: OutputTransform::Normal,
            logical_position: Some(Vec2::ZERO),
            logical_size: Some(size),
            ..OutputState::default()
        });
        let viewport = LogicalRect { x: 0.0, y: 0.0, width: size.x, height: size.y };
        // SAFETY: the page's canvas outlives the app.
        unsafe { self.renderer.configure_output(OUTPUT, SurfaceSource::Page, vk::Extent2D { width, height }, viewport, "page")? };
        self.controlled_output = Some(OUTPUT);
        self.layout_dirty = true;
        self.dirty = true;
        self.render_wake = true;
        Ok(())
    }

    /// The display refreshes every `refresh` seconds, last at `at`. Draws if
    /// a frame is due: what is drawn now is seen at the next one.
    fn web_refresh(&mut self, at: Instant, refresh: f64) -> RendererResult<()> {
        if std::mem::take(&mut self.web.drew) {
            self.smooth.refreshed(at, refresh);
        }
        self.renderer.refreshed();
        let woken = self.take_render_wake();
        // (A timer would come half a refresh late as often as early.)
        let now = Instant::now();
        let near = now + Duration::from_secs_f64(0.5 * refresh);
        let due = self.web.due.unwrap_or(now).min(now + self.next_frame_interval());
        if !woken && near < due {
            self.web.due = Some(due);
            return Ok(());
        }
        let drawn = self.render_frame();
        self.web.drew = true;
        self.web.due = Some(now + self.next_frame_interval());
        drawn
    }
}

fn report(what: &str, result: RendererResult<()>) -> u32 {
    match result {
        Ok(()) => 1,
        Err(error) => {
            eprintln!("earth-native: {what}: {error}");
            0
        }
    }
}

extern "C" {
    fn __wasm_call_ctors();
}

/// The first call, once. (With this the linker does not run what belongs at a
/// program's start and end around every other call.)
#[no_mangle]
pub extern "C" fn _initialize() {
    // SAFETY: once, before anything else.
    unsafe { __wasm_call_ctors() };
}

/// Room for `length` bytes the page writes before a call; `request` and
/// `set_tle` take it back.
#[no_mangle]
pub extern "C" fn room(length: usize) -> *mut u8 {
    Box::into_raw(vec![0_u8; length].into_boxed_slice()).cast()
}

/// # Safety
/// `text` is a `room` of that length, not used again.
unsafe fn taken(text: *mut u8, length: usize) -> String {
    // SAFETY: as above.
    let bytes = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(text, length)) };
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Makes the app and its picture of `width` x `height` pixels. 0: it could
/// not (the log says why).
#[no_mangle]
pub extern "C" fn start(width: u32, height: u32) -> u32 {
    let made = Renderer::new().and_then(|renderer| NativeApp::new(renderer, false)).and_then(|mut app| {
        app.web_resize(width, height)?;
        APP.set(Some(app));
        Ok(())
    });
    report("the wallpaper did not start", made)
}

#[no_mangle]
pub extern "C" fn resize(width: u32, height: u32) -> u32 {
    report("resizing failed", with_app(|app| app.web_resize(width, height)).unwrap_or(Ok(())))
}

/// Draws at this share of the canvas's own pixels each way, from the next
/// `start` or `resize` on.
#[no_mangle]
pub extern "C" fn render_scale(share: f32) {
    std::env::set_var("EARTH_NATIVE_RENDER_SCALE", share.to_string());
}

/// A refresh of the display, `late` seconds ago; they are `refresh` apart.
#[no_mangle]
pub extern "C" fn frame(late: f64, refresh: f64) -> u32 {
    let ago = Duration::from_secs_f64(late.clamp(0.0, 0.1));
    let now = Instant::now();
    report("render failure", with_app(|app| app.web_refresh(now.checked_sub(ago).unwrap_or(now), refresh.clamp(0.001, 0.1))).unwrap_or(Ok(())))
}

/// There is a picture to look at.
#[no_mangle]
pub extern "C" fn started() -> u32 {
    u32::from(with_app(|app| app.renderer.started()) == Some(true))
}

/// The page was at rest until now.
#[no_mangle]
pub extern "C" fn rested() {
    with_app(|app| {
        app.smooth.rest();
        app.last_tick = Instant::now();
        app.dirty = true;
        app.render_wake = true;
        app.web = WebParts::default();
    });
}

/// The button went down or up over the picture.
#[no_mangle]
pub extern "C" fn hold(pressed: u32) {
    with_app(|app| {
        app.pointer.output_id = Some(OUTPUT);
        app.pointer.dragging = pressed != 0;
        app.mark_interactive();
    });
}

/// Dragged on by that many pixels.
#[no_mangle]
pub extern "C" fn drag(x: f64, y: f64) {
    with_app(|app| {
        let (x, y) = super::orbit_delta_from_surface_motion(x, y);
        if app.control_drag(x, y) {
            app.mark_interactive();
        }
    });
}

/// Nearer (or farther, below 0) by so many notches of a wheel.
#[no_mangle]
pub extern "C" fn zoom(notches: f32) {
    with_app(|app| {
        if app.control_zoom(notches * NativeApp::input_zoom_step(false)) {
            app.mark_interactive();
        }
    });
}

/// Does what the JSON line asks (docs/CONTROL.md); returns the length of the
/// answer, which `answer` points to.
///
/// # Safety
/// `text` is a `room` of `length` bytes, not used again.
#[no_mangle]
pub unsafe extern "C" fn request(text: *mut u8, length: usize) -> usize {
    // SAFETY: as above.
    let line = unsafe { taken(text, length) };
    let reply = match serde_json::from_str(&line) {
        Ok(request) => with_app(|app| {
            app.render_wake = true;
            app.handle_json(&request).to_string()
        }).unwrap_or_default(),
        Err(error) => serde_json::json!({"ok": false, "error": format!("bad JSON: {error}")}).to_string(),
    };
    let length = reply.len();
    ANSWER.set(reply);
    length
}

#[no_mangle]
pub extern "C" fn answer() -> *const u8 {
    ANSWER.with_borrow(|answer| answer.as_ptr())
}

/// Newer orbital elements of the ISS. 0: they are not, or not right.
///
/// # Safety
/// As `request`.
#[no_mangle]
pub unsafe extern "C" fn set_tle(text: *mut u8, length: usize) -> u32 {
    // SAFETY: as above.
    let content = unsafe { taken(text, length) };
    u32::from(with_app(|app| {
        let newer = app.iss.take_tle(&content);
        app.dirty |= newer;
        app.render_wake |= newer;
        newer
    }) == Some(true))
}

/// Writes the tables the page would otherwise work out at every start
/// (tools/web-build): the sky's, from nothing, the tile of fine cloud, from
/// the public cloud map, and the green of the seasons, from the climate.
#[no_mangle]
pub extern "C" fn bake() -> u32 {
    report("baking failed", bake_tables())
}

fn bake_tables() -> RendererResult<()> {
    use crate::{sky, star_panorama::StarPanoramaMip};
    // The three tables side by side, each with the max look's below it and a
    // texel's gap before the next (earth_textured.frag SKY_TABLES).
    let (physical, unreal) = (sky::bake(), sky::bake_unreal());
    const WIDTH: usize = sky::TRANSMITTANCE_WIDTH + 1 + sky::MULTISCATTER_SIZE + 1 + sky::IRRADIANCE_WIDTH + 2;
    const HEIGHT: usize = 2 * sky::TRANSMITTANCE_HEIGHT + 2;
    let mut tables = vec![[0.0_f32; 3]; WIDTH * HEIGHT];
    let mut left = 0;
    for (first, second, width, height) in [
        (&physical.transmittance, &unreal.transmittance, sky::TRANSMITTANCE_WIDTH, sky::TRANSMITTANCE_HEIGHT),
        (&physical.multiscatter, &unreal.multiscatter, sky::MULTISCATTER_SIZE, sky::MULTISCATTER_SIZE),
        (&physical.irradiance, &unreal.irradiance, sky::IRRADIANCE_WIDTH, sky::IRRADIANCE_HEIGHT),
    ] {
        let rows = sky::stack_tables(first, second, width, height);
        // (Its last row and column go on over the gap, for the filter.)
        for y in 0..HEIGHT {
            for x in 0..=width {
                tables[y * WIDTH + left + x] = rows[y.min(2 * height + 1) * width + x.min(width - 1)];
            }
        }
        left += width + 1;
    }
    std::fs::write("/bake/sky.rgba16f", sky::rgba16f_bytes(&tables))?;

    // clouds.bc4: the levels from 8192 pixels down, as the map is held.
    let clouds = std::fs::read("/bake/clouds.bc4")?;
    let mut levels = Vec::new();
    let (mut width, mut height, mut offset) = (8192_u32, 4096_u32, 0_u64);
    while offset < clouds.len() as u64 {
        levels.push(StarPanoramaMip { byte_offset: offset, width, height });
        offset += u64::from(width.div_ceil(4) * height.div_ceil(4)) * 8;
        (width, height) = ((width / 2).max(1), (height / 2).max(1));
    }
    let tile = crate::cloud_detail_tile::bake(&clouds, &levels).ok_or("the cloud map is not laid out as expected")?;
    let mut texels = tile.bytes;
    // (Blue first, for Vulkan.)
    texels.chunks_exact_mut(4).for_each(|texel| texel.swap(0, 2));
    std::fs::write("/bake/cloud-detail.rgba", texels)?;
    let months = std::fs::read("/bake/ndvi-monthly.u8")?;
    std::fs::write("/bake/seasons.u8", crate::ground_today::seasons(&months, LAMP_MAP[0], LAMP_MAP[1]).ok_or("not the monthly maps")?)?;
    Ok(())
}
