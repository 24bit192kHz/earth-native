//! Windows frontend: one window per monitor, between the wallpaper and the
//! desktop's icons.
//!
//! Explorer keeps a window for this place: asked with message 0x052C, it
//! parts the icons from the background and leaves an empty `WorkerW` below
//! them. Since Windows 11 24H2 the icons are a layered child of `Progman`
//! itself, and a wallpaper goes in as another one right below them. None of
//! this is documented, so without it the windows simply lie at the bottom of
//! the stack.
//!
//! The windows live on a thread of their own that answers their messages at
//! once, whatever a frame costs. It tells the app what happened through a
//! channel (`Input`), and does what it is asked in `SendMessageW`.
//!
//! The icons lie over the wallpaper, so it gets no input there. To steer it,
//! an almost transparent window over the monitor takes pointer and keyboard;
//! it stays at the bottom, below every program.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    ptr::{null, null_mut},
    sync::mpsc,
    time::{Duration, Instant},
};

use ash::vk;
use calloop::{channel, LoopHandle};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MapWindowPoints, HDC, HMONITOR, MONITORINFOEXW},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING},
            RemoteDesktop::{
                WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx, WTSINFOEXW, WTS_CURRENT_SESSION,
                WTS_SESSIONSTATE_LOCK,
            },
            Threading::GetCurrentProcessId,
        },
        UI::{
            Accessibility::{SetWinEventHook, HWINEVENTHOOK},
            Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL},
            Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW},
            WindowsAndMessaging::*,
        },
    },
};

use super::{visibility::Seen, NativeApp, OutputState};
use crate::{
    camera::{OutputTransform, PixelSize, Vec2},
    ipc,
    vulkan::{LogicalRect, RendererResult, SurfaceSource},
};

/// Asks the window thread for a fresh set of windows (`lParam`: where to
/// leave them, a `Vec<Monitor>`).
const WM_REBUILD: u32 = WM_APP + 1;
/// Gives the input to the monitor whose window `lParam` is; none: 0.
const WM_INPUT_TO: u32 = WM_APP + 2;
const WM_TRAY: u32 = WM_APP + 3;
/// Sent to Progman: split the icons from the background.
const SPLIT_DESKTOP: u32 = 0x052C;
/// Commands of the taskbar: minimise every window, and undo it.
const MINIMISE_ALL: WPARAM = 419;
const UNDO_MINIMISE_ALL: WPARAM = 416;
/// GUID_CONSOLE_DISPLAY_STATE: the screens went off, on or dim.
const DISPLAY_STATE: windows_sys::core::GUID = windows_sys::core::GUID::from_u128(0x6fe6_9556_704a_47a0_8f24_c28d_936f_da47);
/// What covers the monitors is looked at this often (window events tell at
/// once when a program opens, closes or comes to the front).
const LOOK_EVERY: Duration = Duration::from_millis(250);
const CLASS: PCWSTR = w!("earth-native");

#[derive(Clone, Debug, PartialEq, Eq)]
struct Monitor {
    window: isize,
    name: String,
    area: Area,
    /// Without the taskbar: what a maximised program covers.
    work: Area,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Area {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Area {
    fn covers(&self, other: &Self) -> bool {
        self.left <= other.left && self.top <= other.top && self.right >= other.right && self.bottom >= other.bottom
    }

    fn contains(&self, point: POINT) -> bool {
        (self.left..self.right).contains(&point.x) && (self.top..self.bottom).contains(&point.y)
    }
}

impl From<RECT> for Area {
    fn from(rect: RECT) -> Self {
        Self { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom }
    }
}

/// What the window thread tells the app.
#[derive(Debug)]
enum Input {
    /// Monitors came, went or changed; `true`: Explorer started afresh and
    /// took the windows with it.
    Layout(bool),
    /// A program came to the front, opened or was minimised.
    Programs,
    /// The session was locked, or the screens went off.
    Away { locked: Option<bool>, dark: Option<bool> },
    Motion { x: f64, y: f64 },
    Button(bool),
    Wheel { steps: f32, ctrl: bool },
    Key { code: u32, pressed: bool, ctrl: bool },
    /// A line as `earth-native` takes it, from the tray menu.
    Command(&'static str),
}

pub struct Win32Parts {
    /// The hidden window whose thread owns the others.
    watcher: isize,
    monitors: BTreeMap<u32, Monitor>,
    /// Programs hide the monitor whole; looked at `looked`.
    covered: BTreeMap<u32, bool>,
    looked: Option<Instant>,
    locked: bool,
    dark: bool,
    /// What the window thread told since the last `win32_dispatch`.
    inputs: Vec<Input>,
}

impl Win32Parts {
    pub fn set_input(&self, output_id: u32, enabled: bool) {
        let window = self.monitors.get(&output_id).filter(|_| enabled).map_or(0, |monitor| monitor.window);
        // SAFETY: a message with plain numbers to a window of this process.
        unsafe { SendMessageW(self.watcher as HWND, WM_INPUT_TO, 0, window) };
    }

    /// What shows of each monitor. Programs seldom cover part of one for
    /// long, so it is all or nothing.
    pub(super) fn seen(&mut self, now: Instant) -> Vec<(u32, Seen)> {
        if self.looked.is_none_or(|at| now.duration_since(at) >= LOOK_EVERY) {
            self.looked = Some(now);
            let programs = programs();
            self.covered = self.monitors.iter()
                .map(|(id, monitor)| (*id, programs.iter().any(|program| program.covers(&monitor.work))))
                .collect();
        }
        self.monitors.keys().map(|id| {
            let hidden = self.locked || self.dark || self.covered.get(id) == Some(&true);
            (*id, if hidden { Seen::NOTHING } else { Seen::WHOLE })
        }).collect()
    }

    /// Nothing shows anywhere: how long until it is worth looking again.
    pub(super) fn idle(&self) -> Option<Duration> {
        let hidden = self.locked || self.dark || (!self.covered.is_empty() && self.covered.values().all(|covered| *covered));
        hidden.then_some(LOOK_EVERY)
    }

    pub(super) fn windows_alive(&self) -> bool {
        // SAFETY: IsWindow takes any value.
        self.monitors.values().all(|monitor| unsafe { IsWindow(monitor.window as HWND) } != 0)
    }

    /// The monitor under the pointer.
    pub(super) fn pointer_monitor(&self) -> Option<String> {
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: writes the point it is given.
        unsafe { GetCursorPos(&mut point) };
        self.monitors.values().find(|monitor| monitor.area.contains(point)).or_else(|| self.monitors.values().next())
            .map(|monitor| monitor.name.clone())
    }
}

/// The areas of the opaque windows that are on the screens.
fn programs() -> Vec<Area> {
    unsafe extern "system" fn each(window: HWND, found: LPARAM) -> i32 {
        let found = &mut *(found as *mut Vec<Area>);
        if IsWindowVisible(window) == 0 || IsIconic(window) != 0 {
            return 1;
        }
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        if process == GetCurrentProcessId() || style & WS_EX_TRANSPARENT != 0 {
            return 1;
        }
        if style & WS_EX_LAYERED != 0 {
            // Without an answer its transparency is drawn point by point.
            let (mut alpha, mut flags) = (0, 0);
            if GetLayeredWindowAttributes(window, null_mut(), &mut alpha, &mut flags) == 0 || (flags & LWA_ALPHA != 0 && alpha < 255) || flags & LWA_COLORKEY != 0 {
                return 1;
            }
        }
        // On another virtual desktop, or a suspended app.
        let mut cloaked = 0u32;
        DwmGetWindowAttribute(window, DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), 4);
        let mut name = [0u16; 16];
        let length = GetClassNameW(window, name.as_mut_ptr(), name.len() as i32).max(0) as usize;
        if cloaked != 0 || matches!(String::from_utf16_lossy(&name[..length]).as_str(), "Progman" | "WorkerW") {
            return 1;
        }
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS as u32, (&raw mut rect).cast(), size_of::<RECT>() as u32) == 0 {
            found.push(rect.into());
        }
        1
    }
    let mut found: Vec<Area> = Vec::new();
    // SAFETY: `each` runs before this returns, with the list it is given.
    unsafe { EnumWindows(Some(each), (&raw mut found) as LPARAM) };
    found
}

// ------------------------------------------------------- the window thread --

thread_local! {
    static SENDER: OnceCell<channel::Sender<Input>> = const { OnceCell::new() };
    /// The wallpaper's windows, and the one that takes the input.
    static WINDOWS: RefCell<Vec<Monitor>> = const { RefCell::new(Vec::new()) };
    static WATCHER: Cell<isize> = const { Cell::new(0) };
    static STEERED: Cell<isize> = const { Cell::new(0) };
    static MINIMISED: Cell<bool> = const { Cell::new(false) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

fn tell(input: Input) {
    SENDER.with(|sender| {
        if let Some(sender) = sender.get() {
            let _ = sender.send(input);
        }
    });
}

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, found: LPARAM) -> i32 {
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(monitor, (&raw mut info).cast()) != 0 {
            let end = info.szDevice.iter().position(|&unit| unit == 0).unwrap_or(info.szDevice.len());
            let name = String::from_utf16_lossy(&info.szDevice[..end]).trim_start_matches(r"\\.\").to_owned();
            (*(found as *mut Vec<Monitor>)).push(Monitor {
                window: 0, name, area: info.monitorInfo.rcMonitor.into(), work: info.monitorInfo.rcWork.into(),
            });
        }
        1
    }
    let mut found: Vec<Monitor> = Vec::new();
    // SAFETY: `each` runs before this returns, with the list it is given.
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(each), (&raw mut found) as LPARAM) };
    found
}

/// Where the wallpaper's windows go.
#[derive(Clone, Copy, Debug)]
struct Place {
    parent: HWND,
    /// They go right below this one (null: at the bottom).
    below: HWND,
    layered: bool,
}

/// Explorer's place for a wallpaper, asked for and found.
unsafe fn desktop_place() -> Option<Place> {
    let progman = FindWindowW(w!("Progman"), null());
    if progman.is_null() {
        return None;
    }
    let mut answer = 0usize;
    SendMessageTimeoutW(progman, SPLIT_DESKTOP, 0xD, 1, SMTO_NORMAL, 1000, &mut answer);
    let icons = FindWindowExW(progman, null_mut(), w!("SHELLDLL_DefView"), null());
    if !icons.is_null() {
        // Windows 11 24H2 and later; before, Progman with the icons still in
        // it takes a window below them just as well.
        let raised = GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32 & WS_EX_NOREDIRECTIONBITMAP != 0;
        return Some(Place { parent: progman, below: icons, layered: raised });
    }
    // The icons moved to a WorkerW; the next one down is for the wallpaper.
    let mut holder = null_mut();
    loop {
        holder = FindWindowExW(null_mut(), holder, w!("WorkerW"), null());
        if holder.is_null() {
            return None;
        }
        if !FindWindowExW(holder, null_mut(), w!("SHELLDLL_DefView"), null()).is_null() {
            let parent = FindWindowExW(null_mut(), holder, w!("WorkerW"), null());
            return (!parent.is_null()).then_some(Place { parent, below: null_mut(), layered: false });
        }
    }
}

unsafe fn create_window(monitor: &Monitor, place: Option<Place>) -> HWND {
    let Area { left, top, right, bottom } = monitor.area;
    let layered = place.is_some_and(|place| place.layered);
    let style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | if layered { WS_EX_LAYERED } else { 0 };
    let window = CreateWindowExW(style, CLASS, w!("earth-native"), WS_POPUP, left, top, right - left, bottom - top,
        null_mut(), null_mut(), GetModuleHandleW(null()), null());
    if window.is_null() {
        return window;
    }
    if layered {
        SetLayeredWindowAttributes(window, 0, 255, LWA_ALPHA);
    }
    let mut origin = POINT { x: left, y: top };
    let mut after = HWND_BOTTOM;
    if let Some(place) = place {
        // A child before it gets its parent, as SetParent wants it.
        SetWindowLongPtrW(window, GWL_STYLE, (WS_CHILD | WS_CLIPSIBLINGS) as isize);
        SetParent(window, place.parent);
        MapWindowPoints(null_mut(), place.parent, &mut origin, 1);
        if !place.below.is_null() {
            after = place.below;
        }
    }
    SetWindowPos(window, after, origin.x, origin.y, right - left, bottom - top, SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED);
    window
}

unsafe fn rebuild() -> Vec<Monitor> {
    steer(0);
    for old in WINDOWS.take() {
        DestroyWindow(old.window as HWND);
    }
    let place = desktop_place();
    if place.is_none() {
        eprintln!("earth-native: no place behind the desktop's icons; the wallpaper lies below all windows instead");
    }
    let mut monitors = monitors();
    for monitor in &mut monitors {
        monitor.window = create_window(monitor, place) as isize;
    }
    monitors.retain(|monitor| monitor.window != 0);
    WINDOWS.set(monitors.clone());
    monitors
}

/// Pointer and keyboard to the monitor whose window this is, or to none.
unsafe fn steer(window: isize) {
    let old = STEERED.replace(0);
    if old != 0 {
        DestroyWindow(old as HWND);
    }
    let taskbar = FindWindowW(w!("Shell_TrayWnd"), null());
    let area = WINDOWS.with_borrow(|windows| windows.iter().find(|monitor| monitor.window == window).map(|monitor| monitor.area));
    let Some(area) = area.filter(|_| window != 0) else {
        if MINIMISED.replace(false) {
            PostMessageW(taskbar, WM_COMMAND, UNDO_MINIMISE_ALL, 0);
        }
        return;
    };
    // Whoever steers wants to see it: programs step aside until they stop.
    if !MINIMISED.replace(true) {
        SendMessageTimeoutW(taskbar, WM_COMMAND, MINIMISE_ALL, 0, SMTO_NORMAL, 500, null_mut());
    }
    let hands = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW, CLASS, w!("earth-native steering"), WS_POPUP,
        area.left, area.top, area.right - area.left, area.bottom - area.top, null_mut(), null_mut(), GetModuleHandleW(null()), null());
    // Not wholly transparent: that would let the pointer through.
    SetLayeredWindowAttributes(hands, 0, 1, LWA_ALPHA);
    STEERED.set(hands as isize);
    SetWindowPos(hands, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
    SetForegroundWindow(hands);
    SetFocus(hands);
}

unsafe fn tray_icon(watcher: HWND, message: u32) {
    let mut icon: NOTIFYICONDATAW = std::mem::zeroed();
    icon.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    icon.hWnd = watcher;
    icon.uID = 1;
    icon.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    icon.uCallbackMessage = WM_TRAY;
    icon.hIcon = LoadIconW(GetModuleHandleW(null()), 1 as PCWSTR);
    if icon.hIcon.is_null() {
        icon.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
    }
    for (to, from) in icon.szTip.iter_mut().zip("Earth, live".encode_utf16()) {
        *to = from;
    }
    Shell_NotifyIconW(message, &icon);
}

/// The tray menu: what it says, and the line it stands for.
const VIEWS: [(&str, &str); 5] = [
    ("From the ISS window", "camera live"),
    ("Low over this world", "camera orbit"),
    ("All of this world", "camera globe"),
    ("The aurora", "camera aurora"),
    ("Aboard Artemis II", "camera artemis"),
];
const WORLDS: [(&str, &str); 11] = [
    ("Earth", "body earth"), ("Moon", "body moon"), ("Mercury", "body mercury"), ("Venus", "body venus"), ("Mars", "body mars"),
    ("Jupiter", "body jupiter"), ("Saturn", "body saturn"), ("Uranus", "body uranus"), ("Neptune", "body neptune"),
    ("Pluto", "body pluto"), ("Sun", "body sun"),
];
const STEER: (&str, &str) = ("Steer: drag, scroll, Esc to stop", "control pointer");
const QUIT: (&str, &str) = ("Quit", "stop");

unsafe fn tray_menu(watcher: HWND) {
    let entries: Vec<_> = [STEER, QUIT].into_iter().chain(VIEWS).chain(WORLDS).collect();
    let menu = CreatePopupMenu();
    let worlds = CreatePopupMenu();
    let add = |menu, (text, line): (&str, &str)| {
        let id = entries.iter().position(|entry| entry.1 == line).unwrap_or(0) + 1;
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        AppendMenuW(menu, MF_STRING, id, text.as_ptr());
    };
    add(menu, STEER);
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    VIEWS.into_iter().for_each(|entry| add(menu, entry));
    WORLDS.into_iter().for_each(|entry| add(worlds, entry));
    AppendMenuW(menu, MF_POPUP, worlds as usize, w!("Fly to"));
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    add(menu, QUIT);
    let mut at = POINT { x: 0, y: 0 };
    GetCursorPos(&mut at);
    // Without this the menu stays open when one clicks beside it.
    SetForegroundWindow(watcher);
    let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN, at.x, at.y, 0, watcher, null());
    DestroyMenu(menu);
    if let Some((_, line)) = usize::try_from(chosen).ok().and_then(|id| id.checked_sub(1)).and_then(|index| entries.get(index)) {
        tell(Input::Command(line));
    }
}

/// The evdev number of a key, which `handle_evdev_key` knows: set 1 scan
/// codes are the same for all but the extended keys.
fn evdev_key(scan: u32, extended: bool) -> Option<u32> {
    if !extended {
        return (1..=88).contains(&scan).then_some(scan);
    }
    Some(match scan {
        0x1c => 96,
        0x1d => 97,
        0x47 => 102,
        0x48 => 103,
        0x49 => 104,
        0x4b => 105,
        0x4d => 106,
        0x4f => 107,
        0x50 => 108,
        0x51 => 109,
        _ => return None,
    })
}

unsafe extern "system" fn window_procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let steering = STEERED.get() == window as isize;
    let ctrl = || GetKeyState(i32::from(VK_CONTROL)) < 0;
    match message {
        WM_REBUILD => {
            *(l as *mut Vec<Monitor>) = rebuild();
            return 0;
        }
        WM_INPUT_TO => {
            steer(l);
            return 0;
        }
        // Any program could close it, or draw over it.
        WM_CLOSE | WM_ERASEBKGND => return 1,
        WM_DISPLAYCHANGE => tell(Input::Layout(false)),
        WM_SETTINGCHANGE if w == SPI_SETWORKAREA as usize => tell(Input::Layout(false)),
        WM_WTSSESSION_CHANGE => match w as u32 {
            WTS_SESSION_LOCK => tell(Input::Away { locked: Some(true), dark: None }),
            WTS_SESSION_UNLOCK => tell(Input::Away { locked: Some(false), dark: None }),
            _ => {}
        },
        WM_POWERBROADCAST if w as u32 == PBT_POWERSETTINGCHANGE => {
            let setting = &*(l as *const POWERBROADCAST_SETTING);
            if setting.PowerSetting.data1 == DISPLAY_STATE.data1 {
                tell(Input::Away { locked: None, dark: Some(setting.Data[0] == 0) });
            }
            return 1;
        }
        WM_TRAY if matches!(l as u32, WM_RBUTTONUP | WM_LBUTTONUP) => tray_menu(window),
        WM_WINDOWPOSCHANGING if steering => {
            // It is given the focus, but stays below every program.
            let position = &mut *(l as *mut WINDOWPOS);
            position.hwndInsertAfter = HWND_BOTTOM;
            position.flags &= !SWP_NOZORDER;
            return 0;
        }
        WM_LBUTTONDOWN if steering => {
            SetCapture(window);
            tell(Input::Button(true));
            return 0;
        }
        WM_LBUTTONUP if steering => {
            ReleaseCapture();
            tell(Input::Button(false));
            return 0;
        }
        WM_MOUSEMOVE if steering => {
            tell(Input::Motion { x: f64::from(l as i16), y: f64::from((l >> 16) as i16) });
            return 0;
        }
        WM_MOUSEWHEEL if steering => {
            tell(Input::Wheel { steps: f32::from((w >> 16) as i16) / 120.0, ctrl: ctrl() });
            return 0;
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP if steering => {
            if let Some(code) = evdev_key((l >> 16) as u32 & 0xff, l >> 24 & 1 == 1) {
                tell(Input::Key { code, pressed: matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN), ctrl: ctrl() });
            }
        }
        // (Every top-level window hears of it; one is enough.)
        _ if message == TASKBAR_CREATED.get() && message != 0 && window as isize == WATCHER.get() => {
            tray_icon(window, NIM_ADD);
            tell(Input::Layout(true));
        }
        _ => {}
    }
    DefWindowProcW(window, message, w, l)
}

unsafe extern "system" fn window_event(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    tell(Input::Programs);
}

/// Makes the hidden window, says which it is, and answers messages until the
/// process ends.
unsafe fn window_thread(sender: channel::Sender<Input>, ready: &mpsc::Sender<Result<isize, String>>) {
    SENDER.with(|cell| { let _ = cell.set(sender); });
    let mut class: WNDCLASSEXW = std::mem::zeroed();
    class.cbSize = size_of::<WNDCLASSEXW>() as u32;
    class.lpfnWndProc = Some(window_procedure);
    class.hInstance = GetModuleHandleW(null());
    class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    class.lpszClassName = CLASS;
    RegisterClassExW(&class);
    TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
    // A top-level window that is never shown: only such get broadcasts.
    let watcher = CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!("earth-native watcher"), WS_POPUP, 0, 0, 0, 0,
        null_mut(), null_mut(), class.hInstance, null());
    if watcher.is_null() {
        let _ = ready.send(Err(std::io::Error::last_os_error().to_string()));
        return;
    }
    WATCHER.set(watcher as isize);
    tray_icon(watcher, NIM_ADD);
    WTSRegisterSessionNotification(watcher, 0);
    RegisterPowerSettingNotification(watcher.cast(), &DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);
    SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, null_mut(), Some(window_event), 0, 0,
        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
    let _ = ready.send(Ok(watcher as isize));
    let mut message: MSG = std::mem::zeroed();
    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
        TranslateMessage(&message);
        DispatchMessageW(&message);
    }
}

// ------------------------------------------------------------------ the app --

impl NativeApp {
    /// A window per monitor, each handed to the renderer.
    fn win32_rebuild_outputs(&mut self) {
        let Some(win32) = self.win32.as_mut() else { return };
        let watcher = win32.watcher;
        let old: Vec<u32> = std::mem::take(&mut win32.monitors).into_keys().collect();
        win32.covered.clear();
        win32.looked = None;
        self.release_control();
        // The surfaces go before their windows.
        for output_id in old {
            self.renderer.destroy_output(output_id);
            self.outputs.remove(&output_id);
        }
        let mut monitors: Vec<Monitor> = Vec::new();
        // SAFETY: the message is answered before this returns, so `monitors`
        // outlives its use.
        unsafe { SendMessageW(watcher as HWND, WM_REBUILD, 0, (&raw mut monitors) as LPARAM) };
        for (output_id, monitor) in (1..).zip(monitors) {
            let Area { left, top, right, bottom } = monitor.area;
            let (width, height) = ((right - left).max(1) as u32, (bottom - top).max(1) as u32);
            let (position, size) = (Vec2::new(left as f32, top as f32), Vec2::new(width as f32, height as f32));
            self.outputs.insert(output_id, OutputState {
                name: Some(monitor.name.clone()),
                mode: PixelSize::new(width, height),
                scale: 1,
                transform: OutputTransform::Normal,
                logical_position: Some(position),
                logical_size: Some(size),
                ..OutputState::default()
            });
            let source = SurfaceSource::Win32 { window: monitor.window as vk::HWND };
            let viewport = LogicalRect { x: position.x, y: position.y, width: size.x, height: size.y };
            let extent = vk::Extent2D { width, height };
            if let Err(error) = unsafe { self.renderer.configure_output(output_id, source, extent, viewport, &monitor.name) } {
                eprintln!("earth-native: Vulkan output {output_id} configuration failed: {error}");
            }
            if let Some(win32) = self.win32.as_mut() {
                win32.monitors.insert(output_id, monitor);
            }
        }
        self.layout_dirty = true;
        self.dirty = true;
        self.render_wake = true;
    }

    /// Explorer can take the windows with it without a word.
    pub(super) fn win32_check_windows(&mut self) {
        if self.win32.as_ref().is_some_and(|win32| !win32.windows_alive()) {
            self.win32_rebuild_outputs();
        }
    }

    /// Does what the window thread told, after each turn of the event loop.
    pub fn win32_dispatch(&mut self) {
        for input in self.win32.as_mut().map(|win32| std::mem::take(&mut win32.inputs)).unwrap_or_default() {
            self.win32_input(input);
        }
    }

    fn win32_input(&mut self, input: Input) {
        match input {
            Input::Layout(true) => self.win32_rebuild_outputs(),
            Input::Layout(false) => {
                let found = monitors();
                match self.win32.as_mut() {
                    Some(win32) if found.iter().map(|now| (&now.name, now.area)).eq(win32.monitors.values().map(|known| (&known.name, known.area))) => {
                        // The same monitors; a taskbar may have come or grown.
                        for (known, now) in win32.monitors.values_mut().zip(found) {
                            known.work = now.work;
                        }
                        win32.looked = None;
                    }
                    _ => self.win32_rebuild_outputs(),
                }
            }
            Input::Programs | Input::Away { .. } => {
                if let Some(win32) = self.win32.as_mut() {
                    if let Input::Away { locked, dark } = input {
                        win32.locked = locked.unwrap_or(win32.locked);
                        win32.dark = dark.unwrap_or(win32.dark);
                    }
                    win32.looked = None;
                    self.uncovered = true;
                    self.render_wake = true;
                }
            }
            Input::Command(line) => {
                if let Ok(request) = ipc::Request::parse(line) {
                    self.handle_socket_request(request);
                    self.render_wake = true;
                }
            }
            _ if self.controlled_output.is_none() => {}
            Input::Motion { x, y } => {
                let previous = self.pointer.last_position.replace((x, y));
                if let (true, Some((previous_x, previous_y))) = (self.pointer.dragging, previous) {
                    let (orbit_x, orbit_y) = super::orbit_delta_from_surface_motion(x - previous_x, y - previous_y);
                    if self.control_drag(orbit_x, orbit_y) {
                        self.mark_interactive();
                    }
                }
            }
            Input::Button(pressed) => {
                self.pointer.output_id = self.controlled_output;
                self.pointer.dragging = pressed;
                self.mark_interactive();
            }
            Input::Wheel { steps, ctrl } => {
                if self.control_zoom(steps * NativeApp::input_zoom_step(ctrl)) {
                    self.mark_interactive();
                }
            }
            Input::Key { code, pressed, ctrl } => self.handle_evdev_key(code, pressed, ctrl),
        }
    }
}

/// Whether the session is locked now; from then on Windows tells.
fn session_locked() -> bool {
    let (mut found, mut size) = (null_mut(), 0);
    // SAFETY: Windows allocates the answer, which is read only when it is as
    // long as the structure, and freed here.
    unsafe {
        if WTSQuerySessionInformationW(null_mut(), WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut found, &mut size) == 0 {
            return false;
        }
        let locked = size as usize >= size_of::<WTSINFOEXW>() && {
            let info = found.cast::<WTSINFOEXW>().read_unaligned();
            info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32
        };
        WTSFreeMemory(found.cast());
        locked
    }
}

/// Start the window thread, make the windows, and feed what happens to them
/// into the shared app from the event loop.
pub fn attach(app: &mut NativeApp, handle: &LoopHandle<'static, NativeApp>) -> RendererResult<()> {
    let (sender, inputs) = channel::channel();
    let (ready, watcher) = mpsc::channel();
    std::thread::Builder::new().name("windows".into()).spawn(move || unsafe { window_thread(sender, &ready) })?;
    let watcher = watcher.recv()?.map_err(|error| format!("no window: {error}"))?;
    app.win32 = Some(Win32Parts { watcher, monitors: BTreeMap::new(), covered: BTreeMap::new(), looked: None, locked: session_locked(), dark: false, inputs: Vec::new() });
    app.win32_rebuild_outputs();
    handle.insert_source(inputs, |event, _, app: &mut NativeApp| {
        // Only noted here: calloop's Windows channel is locked meanwhile, and
        // the window thread may be waiting to send the next one. Asking that
        // thread for anything now would wait for ever.
        if let (channel::Event::Msg(input), Some(win32)) = (event, app.win32.as_mut()) {
            win32.inputs.push(input);
        }
    }).map_err(|error| error.to_string())?;
    Ok(())
}

impl Drop for Win32Parts {
    fn drop(&mut self) {
        // Programs come back, and the icon does not linger.
        self.set_input(0, false);
        // SAFETY: the icon and the windows of this process. Without the last
        // call the desktop would keep the last picture of the Earth; it makes
        // Windows paint the person's own wallpaper again.
        unsafe {
            tray_icon(self.watcher as HWND, NIM_DELETE);
            for monitor in self.monitors.values() {
                ShowWindow(monitor.window as HWND, SW_HIDE);
            }
            SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, null_mut(), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{evdev_key, Area};

    #[test]
    fn scan_codes_become_evdev_keys() {
        // Esc, W, C and the arrows, as handle_evdev_key knows them.
        assert_eq!([(1, false), (0x11, false), (0x2e, false), (0x48, true), (0x4b, true)].map(|(scan, extended)| evdev_key(scan, extended)),
            [Some(1), Some(17), Some(46), Some(103), Some(105)]);
        assert_eq!(evdev_key(0x5b, true), None);
    }

    #[test]
    fn only_a_window_over_the_whole_work_area_hides_the_wallpaper() {
        let work = Area { left: 0, top: 0, right: 1920, bottom: 1040 };
        assert!(Area { left: -8, top: -8, right: 1928, bottom: 1048 }.covers(&work));
        assert!(!Area { left: 0, top: 0, right: 1919, bottom: 1040 }.covers(&work));
    }
}
