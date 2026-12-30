use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use screencapturekit::prelude::*;
use screencapturekit::recording_output::{
    RecordingCallbacks, SCRecordingOutput, SCRecordingOutputCodec, SCRecordingOutputConfiguration,
    SCRecordingOutputFileType,
};
use screencapturekit::screenshot_manager::{CGImageExt, SCScreenshotManager};

use super::{
    CANDIDATE_EDGE, CANDIDATE_EDGE_NO_VIDEO, CARBON_CMD_KEY, CARBON_CONTROL_KEY, CARBON_OPTION_KEY,
    CARBON_SHIFT_KEY, FRAME_SAMPLE_INTERVAL, LiveOverlayEvent, Sampler, SharedCaptureTelemetry,
    ShortcutConfig, annotate_log, capture_size, clean_label, pick_display, poll_clicks,
    track_shift_ink,
};
use crate::annotate::live_video::LatestFrame;
use crate::annotate::model::{CaptureMode, InteractionEvent, RgbaFrame, TargetInfo};

pub const MAX_CAPTURE_SCALE: f64 = 2.0;

pub(super) const MOUSE_SOURCE: &str = "the mouse monitor";
pub(super) const KEY_SOURCE: &str = "the key tap";
pub(super) const NO_KEY_SOURCE: &str =
    "nowhere (Accessibility off; the record shortcut still works)";

pub fn main_display_id() -> u32 {
    unsafe { CGMainDisplayID() }
}

pub(super) fn raw_windows_now() -> Vec<crate::annotate::windows::RawWindow> {
    objc2::rc::autoreleasepool(|_| crate::annotate::windows::raw_windows())
}

type CfTypeRef = *const c_void;
type EventRef = *mut c_void;

const EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const EVENT_LEFT_MOUSE_UP: u32 = 2;
const EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const EVENT_RIGHT_MOUSE_UP: u32 = 4;
const EVENT_KEY_DOWN: u32 = 10;
const EVENT_SCROLL_WHEEL: u32 = 22;
const EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = u32::MAX - 1;
const EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = u32::MAX;

const KEYBOARD_EVENT_KEYCODE: u32 = 9;
const KEYBOARD_EVENT_AUTOREPEAT: u32 = 8;
const SCROLL_WHEEL_DELTA_AXIS_1: u32 = 11;
const SCROLL_WHEEL_DELTA_AXIS_2: u32 = 12;

const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CONTROL: u64 = 1 << 18;
const FLAG_ALTERNATE: u64 = 1 << 19;
const FLAG_COMMAND: u64 = 1 << 20;

pub const KEY_S: u16 = 1;
pub const KEY_ESCAPE: u16 = 53;
pub const ESCAPE_LABEL: &str = "esc";
const KEY_Z: u16 = 6;
pub const KEY_V: u16 = 9;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *const c_void;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    fn TISGetInputSourceProperty(
        input_source: *const c_void,
        property_key: *const c_void,
    ) -> *const c_void;
    fn UCKeyTranslate(
        layout: *const u8,
        key_code: u16,
        key_action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        actual_length: *mut usize,
        output: *mut u16,
    ) -> i32;
    fn LMGetKbdType() -> u8;
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}

type EventTapCallback = unsafe extern "C" fn(
    proxy: *mut c_void,
    event_type: u32,
    event: EventRef,
    user_info: *mut c_void,
) -> EventRef;

const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_TAIL_APPEND_EVENT_TAP: u32 = 1;
const K_CG_EVENT_TAP_OPTION_DEFAULT: u32 = 0;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: EventTapCallback,
        user_info: *mut c_void,
    ) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventTapIsEnabled(tap: *mut c_void) -> bool;
    fn CGEventSourceButtonState(state_id: u32, button: u32) -> bool;
    fn CGEventCreate(source: *const c_void) -> EventRef;
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> EventRef;
    fn CGEventCreateKeyboardEvent(
        source: *const c_void,
        virtual_key: u16,
        key_down: bool,
    ) -> EventRef;
    fn CGEventSetFlags(event: EventRef, flags: u64);
    fn CGEventPost(tap: u32, event: EventRef);
    fn CGEventSourceFlagsState(state_id: u32) -> u64;
    fn CGEventGetFlags(event: EventRef) -> u64;
    fn CGEventGetType(event: EventRef) -> u32;
    fn CGEventGetLocation(event: EventRef) -> CGPoint;
    fn CGEventGetIntegerValueField(event: EventRef, field: u32) -> i64;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayPixelsHigh(display: u32) -> usize;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
    fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: *mut c_void,
        order: isize,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: *mut c_void);
    fn CFRetain(value: CfTypeRef) -> CfTypeRef;
    fn CFRelease(value: CfTypeRef);
    static kCFRunLoopCommonModes: *const c_void;
}

static LAYOUT_KEY_CODES: std::sync::OnceLock<std::collections::HashMap<char, u16>> =
    std::sync::OnceLock::new();
static LAYOUT_KEY_CHARS: std::sync::OnceLock<std::collections::HashMap<u16, char>> =
    std::sync::OnceLock::new();

/// `UCKeyTranslate`'s modifier state for ⌘ (`cmdKey >> 8`), so a "Dvorak – QWERTY ⌘" layout
/// names ⌘ shortcuts by their QWERTY letters, as macOS does.
const UC_COMMAND_MODIFIER: u32 = 1;

fn translate_keycode(layout: *const u8, key_code: u16) -> Option<char> {
    translate_keycode_with(layout, key_code, 0)
}

fn translate_keycode_with(layout: *const u8, key_code: u16, modifier_state: u32) -> Option<char> {
    if layout.is_null() {
        return None;
    }
    let mut dead_key_state = 0_u32;
    let mut output = [0_u16; 4];
    let mut length = 0_usize;
    let status = unsafe {
        UCKeyTranslate(
            layout,
            key_code,
            3,
            modifier_state,
            u32::from(LMGetKbdType()),
            0,
            &raw mut dead_key_state,
            output.len(),
            &raw mut length,
            output.as_mut_ptr(),
        )
    };
    if status == 0 && length > 0 {
        String::from_utf16(&output[..length])
            .ok()?
            .chars()
            .next()
            .map(|c| c.to_ascii_lowercase())
    } else {
        None
    }
}

pub fn init_keyboard_layout_map() -> &'static std::collections::HashMap<char, u16> {
    LAYOUT_KEY_CODES.get_or_init(|| {
        let mut map = std::collections::HashMap::new();
        let mut chars = std::collections::HashMap::new();
        for source in unsafe {
            [
                TISCopyCurrentKeyboardLayoutInputSource(),
                TISCopyCurrentASCIICapableKeyboardLayoutInputSource(),
            ]
        } {
            if source.is_null() {
                continue;
            }
            let data =
                unsafe { TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) };
            if !data.is_null() {
                let bytes = unsafe { CFDataGetBytePtr(data) };
                for code in 0..128_u16 {
                    if let Some(ch) = translate_keycode(bytes, code) {
                        map.entry(ch).or_insert(code);
                    }
                    if let Some(ch) = translate_keycode_with(bytes, code, UC_COMMAND_MODIFIER)
                        .filter(|c| !c.is_control() && !c.is_whitespace())
                    {
                        chars.entry(code).or_insert(ch);
                    }
                }
            }
            unsafe { CFRelease(source) };
        }
        let _ = LAYOUT_KEY_CHARS.set(chars);
        annotate_log(format!(
            "keyboard layout resolved: 's'={:?} 'z'={:?}",
            map.get(&'s'),
            map.get(&'z')
        ));
        map
    })
}

pub fn key_code_for_char(ch: char) -> Option<u16> {
    init_keyboard_layout_map()
        .get(&ch.to_ascii_lowercase())
        .copied()
}

pub fn layout_s_keycode() -> u16 {
    key_code_for_char('s').unwrap_or(KEY_S)
}

pub fn layout_z_keycode() -> u16 {
    key_code_for_char('z').unwrap_or(KEY_Z)
}

pub fn layout_v_keycode() -> u16 {
    key_code_for_char('v').unwrap_or(KEY_V)
}

/// Whether this process may record the screen, by `CGPreflightScreenCaptureAccess`. It keeps its
/// first answer until the app relaunches, unlike `permissions::read_grants`, which asks a fresh
/// helper. See `screen_capture_usable`.
pub fn screen_capture_granted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

static SCREEN_PROBE_OK: AtomicBool = AtomicBool::new(false);
static SCREEN_PROBE_AT: Mutex<Option<Instant>> = Mutex::new(None);

pub fn screen_capture_usable(probe: bool) -> bool {
    if screen_capture_granted() || SCREEN_PROBE_OK.load(Ordering::Acquire) {
        return true;
    }
    if !probe {
        return false;
    }
    {
        let mut at = SCREEN_PROBE_AT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if at.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return false;
        }
        *at = Some(Instant::now());
    }
    let started = Instant::now();
    let result = screen_capture_probe();
    annotate_log(format!(
        "screen probe after a grant, without relaunching: {} in {} ms",
        match &result {
            Ok((w, h)) => format!("captured {w}x{h}"),
            Err(error) => format!("failed ({error})"),
        },
        started.elapsed().as_millis()
    ));
    let ok = result.is_ok();
    if ok {
        SCREEN_PROBE_OK.store(true, Ordering::Release);
    }
    ok
}

/// One small ScreenCaptureKit screenshot of the first display: `SCShareableContent`, then
/// `SCScreenshotManager`. Returns the image size. Asks for Screen Recording if it was never
/// decided, so only call it once it's known to be granted (or from `scrawl sck-probe`).
pub fn screen_capture_probe() -> Result<(u32, u32), String> {
    let content = SCShareableContent::get().map_err(|e| format!("SCShareableContent: {e:?}"))?;
    let display = content
        .displays()
        .into_iter()
        .next()
        .ok_or("SCShareableContent: no displays")?;
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&[] as &[&SCWindow])
        .build()
        .map_err(|e| format!("SCContentFilter: {e:?}"))?;
    let config = SCStreamConfiguration::new().with_width(64).with_height(40);
    let image = SCScreenshotManager::capture_image(&filter, &config)
        .map_err(|e| format!("SCScreenshotManager: {e:?}"))?;
    let (w, h) = (image.width() as u32, image.height() as u32);
    if w == 0 || h == 0 {
        return Err("SCScreenshotManager: empty image".into());
    }
    Ok((w, h))
}

pub fn request_screen_capture() -> bool {
    unsafe { CGRequestScreenCaptureAccess() }
}

/// The ⌃⌥⇧⌘ modifier flags held right now (as `CGEventFlags` bits). Reading modifier state
/// needs no permission (unlike key codes, which are Input Monitoring's).
pub fn modifier_flags() -> u64 {
    let flags = unsafe { CGEventSourceFlagsState(0) | CGEventSourceFlagsState(1) };
    flags & (FLAG_COMMAND | FLAG_CONTROL | FLAG_ALTERNATE | FLAG_SHIFT)
}

pub fn carbon_modifiers(flags: u64) -> u32 {
    [
        (FLAG_COMMAND, super::CARBON_CMD_KEY),
        (FLAG_CONTROL, super::CARBON_CONTROL_KEY),
        (FLAG_ALTERNATE, super::CARBON_OPTION_KEY),
        (FLAG_SHIFT, super::CARBON_SHIFT_KEY),
    ]
    .into_iter()
    .filter(|(flag, _)| flags & flag != 0)
    .fold(0, |bits, (_, bit)| bits | bit)
}

pub fn shortcut_from_key_and_mods(
    key: &str,
    cmd: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<ShortcutConfig> {
    let lower = key.to_ascii_lowercase();
    let (key_code, key_label): (u32, String) = if lower.chars().count() == 1
        && let Some(ch) = lower.chars().next()
        && ch.is_ascii_alphanumeric()
        && let Some(code) = key_code_for_char(ch)
    {
        (u32::from(code), ch.to_ascii_uppercase().to_string())
    } else {
        let (code, lbl) = match lower.as_str() {
            "a" => (0, "A"),
            "s" => (u32::from(layout_s_keycode()), "S"),
            "d" => (2, "D"),
            "f" => (3, "F"),
            "h" => (4, "H"),
            "g" => (5, "G"),
            "z" => (u32::from(layout_z_keycode()), "Z"),
            "x" => (7, "X"),
            "c" => (8, "C"),
            "v" => (9, "V"),
            "b" => (11, "B"),
            "q" => (12, "Q"),
            "w" => (13, "W"),
            "e" => (14, "E"),
            "r" => (15, "R"),
            "y" => (16, "Y"),
            "t" => (17, "T"),
            "1" => (18, "1"),
            "2" => (19, "2"),
            "3" => (20, "3"),
            "4" => (21, "4"),
            "6" => (22, "6"),
            "5" => (23, "5"),
            "9" => (25, "9"),
            "7" => (26, "7"),
            "8" => (28, "8"),
            "0" => (29, "0"),
            "o" => (31, "O"),
            "u" => (32, "U"),
            "i" => (34, "I"),
            "p" => (35, "P"),
            "l" => (37, "L"),
            "j" => (38, "J"),
            "k" => (40, "K"),
            "n" => (45, "N"),
            "m" => (46, "M"),
            "space" | " " => (49, "Space"),
            "f1" => (122, "F1"),
            "f2" => (120, "F2"),
            "f3" => (99, "F3"),
            "f4" => (118, "F4"),
            "f5" => (96, "F5"),
            "f6" => (97, "F6"),
            "f7" => (98, "F7"),
            "f8" => (100, "F8"),
            "f9" => (101, "F9"),
            "f10" => (109, "F10"),
            "f11" => (103, "F11"),
            "f12" => (111, "F12"),
            _ => return None,
        };
        (code, lbl.to_string())
    };
    let is_fn_key = key_label.starts_with('F') && key_label.len() >= 2;
    if !cmd && !ctrl && !alt && !is_fn_key {
        return None;
    }
    let carbon_modifiers = [
        (ctrl, CARBON_CONTROL_KEY),
        (alt, CARBON_OPTION_KEY),
        (shift, CARBON_SHIFT_KEY),
        (cmd, CARBON_CMD_KEY),
    ]
    .into_iter()
    .filter(|&(held, _)| held)
    .fold(0, |mods, (_, bit)| mods | bit);
    Some(ShortcutConfig {
        key_code,
        carbon_modifiers,
        label: crate::annotate::capture::shortcut_label(carbon_modifiers, &key_label),
    })
}

pub fn discover_target(window_query: Option<&str>) -> TargetInfo {
    discover_target_at(window_query, current_mouse_location().map(|p| [p.x, p.y]))
}

pub fn discover_target_at(window_query: Option<&str>, point: Option<[f64; 2]>) -> TargetInfo {
    let frontmost = frontmost_app_info();
    let screens = crate::annotate::screens::displays();
    if let Ok(content) = SCShareableContent::get() {
        let our_pid = std::process::id() as i32;
        if let Some(query) = window_query {
            let q = query.to_lowercase();
            if let Some(win) = content.windows().into_iter().find(|w| {
                w.is_on_screen()
                    && w.window_layer() == 0
                    && w.owning_application()
                        .as_ref()
                        .is_none_or(|a| a.process_id() != our_pid)
                    && (w
                        .title()
                        .as_deref()
                        .is_some_and(|t| t.to_lowercase().contains(&q))
                        || w.owning_application()
                            .as_ref()
                            .is_some_and(|a| a.application_name().to_lowercase().contains(&q)))
            }) {
                let f = win.frame();
                let rect = [f.origin.x, f.origin.y, f.size.width, f.size.height];
                let owner = win.owning_application();
                let (display_id, scale) = display_of(&screens, rect);
                return TargetInfo {
                    mode: CaptureMode::Window,
                    app: owner.as_ref().map(|a| a.application_name()),
                    bundle_id: owner.as_ref().map(|a| a.bundle_identifier()),
                    window_title: win.title(),
                    window_id: Some(win.window_id()),
                    display_id,
                    frame: crate::annotate::screens::with_scale(rect, scale),
                };
            }
        }

        let displays = content.displays();
        let front_window = frontmost.as_ref().and_then(|(pid, _, _)| {
            content.windows().into_iter().find(|w| {
                w.is_on_screen()
                    && w.window_layer() == 0
                    && w.owning_application()
                        .as_ref()
                        .is_some_and(|a| a.process_id() == *pid)
            })
        });
        let rects: Vec<[f64; 4]> = displays
            .iter()
            .map(|d| {
                let f = d.frame();
                [f.origin.x, f.origin.y, f.size.width, f.size.height]
            })
            .collect();
        let focused = front_window.as_ref().map(|w| {
            let f = w.frame();
            [f.origin.x, f.origin.y, f.size.width, f.size.height]
        });
        if let Some(display) = displays.get(pick_display(&rects, point, focused)) {
            let f = display.frame();
            let rect = [f.origin.x, f.origin.y, f.size.width, f.size.height];
            let window_title = front_window.as_ref().and_then(|w| w.title());
            let scale = screens
                .iter()
                .find(|s| s.id == display.display_id())
                .map_or_else(|| display_of(&screens, rect).1, |s| s.scale);
            return TargetInfo {
                mode: CaptureMode::Display,
                app: frontmost.as_ref().map(|(_, name, _)| name.clone()),
                bundle_id: frontmost.and_then(|(_, _, bid)| bid),
                window_title,
                window_id: None,
                display_id: display.display_id(),
                frame: crate::annotate::screens::with_scale(rect, scale),
            };
        }
    }

    let rects: Vec<[f64; 4]> = screens.iter().map(|s| s.frame).collect();
    let (display_id, frame) = screens.get(pick_display(&rects, point, None)).map_or_else(
        || {
            let id = unsafe { CGMainDisplayID() };
            let w = (unsafe { CGDisplayPixelsWide(id) } as f64).max(1440.0);
            let h = (unsafe { CGDisplayPixelsHigh(id) } as f64).max(900.0);
            (
                id,
                crate::annotate::screens::with_scale([0.0, 0.0, w, h], 2.0),
            )
        },
        |s| (s.id, crate::annotate::screens::with_scale(s.frame, s.scale)),
    );
    TargetInfo {
        mode: CaptureMode::Display,
        app: frontmost.as_ref().map(|(_, name, _)| name.clone()),
        bundle_id: frontmost.and_then(|(_, _, bid)| bid),
        window_title: None,
        window_id: None,
        display_id,
        frame,
    }
}

fn display_of(screens: &[crate::annotate::screens::Screen], rect: [f64; 4]) -> (u32, f64) {
    crate::annotate::screens::index_for_rect(screens, rect).map_or_else(
        || (unsafe { CGMainDisplayID() }, 2.0),
        |i| (screens[i].id, screens[i].scale),
    )
}

pub fn list_selectable_windows() -> Vec<TargetInfo> {
    let Ok(content) = SCShareableContent::get() else {
        return Vec::new();
    };
    let our_pid = std::process::id() as i32;
    let screens = crate::annotate::screens::displays();

    content
        .windows()
        .into_iter()
        .filter(|w| {
            let f = w.frame();
            w.is_on_screen()
                && w.window_layer() == 0
                && f.size.width >= 80.0
                && f.size.height >= 80.0
                && w.owning_application()
                    .as_ref()
                    .is_some_and(|a| a.process_id() != our_pid)
        })
        .map(|w| {
            let f = w.frame();
            let rect = [f.origin.x, f.origin.y, f.size.width, f.size.height];
            let (display_id, scale) = display_of(&screens, rect);
            let owner = w.owning_application();
            TargetInfo {
                mode: CaptureMode::Window,
                app: owner
                    .as_ref()
                    .map(|a| clean_label(&a.application_name()))
                    .filter(|s| !s.is_empty()),
                bundle_id: owner.as_ref().map(|a| a.bundle_identifier()),
                window_title: w.title().map(|t| clean_label(&t)).filter(|t| !t.is_empty()),
                window_id: Some(w.window_id()),
                display_id,
                frame: crate::annotate::screens::with_scale(rect, scale),
            }
        })
        .collect()
}

static LAST_EXTERNAL_APP_PID: AtomicI32 = AtomicI32::new(0);

pub fn record_external_frontmost_app() {
    use objc2_app_kit::NSWorkspace;
    let workspace = NSWorkspace::sharedWorkspace();
    if let Some(app) = workspace.frontmostApplication() {
        let pid = app.processIdentifier();
        if pid > 0 && pid != std::process::id() as i32 {
            LAST_EXTERNAL_APP_PID.store(pid, Ordering::Release);
        }
    }
}

pub fn ensure_external_app_active() {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
    let our_pid = std::process::id() as i32;
    let workspace = NSWorkspace::sharedWorkspace();
    let front_pid = workspace
        .frontmostApplication()
        .map_or(0, |a| a.processIdentifier());
    if front_pid != 0 && front_pid != our_pid {
        LAST_EXTERNAL_APP_PID.store(front_pid, Ordering::Release);
        return;
    }
    let target_pid = LAST_EXTERNAL_APP_PID.load(Ordering::Acquire);
    if target_pid > 0
        && target_pid != our_pid
        && let Some(target_app) =
            NSRunningApplication::runningApplicationWithProcessIdentifier(target_pid)
    {
        #[allow(deprecated)]
        let _ = target_app
            .activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
        let deadline = Instant::now() + Duration::from_millis(220);
        while Instant::now() < deadline {
            if workspace
                .frontmostApplication()
                .is_some_and(|a| a.processIdentifier() == target_pid)
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

pub fn frontmost_external_pid() -> Option<i32> {
    use objc2_app_kit::NSWorkspace;
    let our_pid = std::process::id() as i32;
    let pid = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map_or(0, |a| a.processIdentifier());
    if pid > 0 && pid != our_pid {
        return Some(pid);
    }
    let fallback = LAST_EXTERNAL_APP_PID.load(Ordering::Acquire);
    (fallback > 0 && fallback != our_pid).then_some(fallback)
}

pub fn frontmost_app_info() -> Option<(i32, String, Option<String>)> {
    use objc2_app_kit::{NSRunningApplication, NSWorkspace};
    let our_pid = std::process::id() as i32;
    let workspace = NSWorkspace::sharedWorkspace();
    if let Some(app) = workspace.frontmostApplication() {
        let pid = app.processIdentifier();
        if pid != our_pid {
            LAST_EXTERNAL_APP_PID.store(pid, Ordering::Release);
            let name = app.localizedName()?.to_string();
            let bundle_id = app.bundleIdentifier().map(|b| b.to_string());
            return Some((pid, name, bundle_id));
        }
    }
    let fallback_pid = LAST_EXTERNAL_APP_PID.load(Ordering::Acquire);
    if fallback_pid > 0 && fallback_pid != our_pid {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(fallback_pid)?;
        let name = app.localizedName()?.to_string();
        let bundle_id = app.bundleIdentifier().map(|b| b.to_string());
        return Some((fallback_pid, name, bundle_id));
    }
    None
}

pub(super) fn run_sampler(sampler: Sampler) -> Option<PathBuf> {
    let Sampler {
        target: sampler_target,
        video_output_path,
        excluded_window_ids,
        started_at,
        stopping: thread_stopping,
        urgent: thread_urgent,
        frames: thread_frames,
        video_offset_ms: thread_offset,
        live_frames,
    } = sampler;
    let initial_excluded = excluded_window_ids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let (recording, filter) = setup_sck_capture(
        &sampler_target,
        video_output_path,
        &initial_excluded,
        started_at,
        &thread_offset,
        live_frames,
    );
    let shot_edge = if recording.is_some() {
        CANDIDATE_EDGE
    } else {
        CANDIDATE_EDGE_NO_VIDEO
    };
    let shot_config = sck_config(&sampler_target, shot_edge);
    let mut filter_and_config = filter.map(|f| (f, shot_config));
    let mut last_sample = Instant::now()
        .checked_sub(FRAME_SAMPLE_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut logged_sample_failure = false;
    let mut last_excluded = initial_excluded.clone();
    let mut prompts = SystemPrompts::new(&sampler_target);
    while !thread_stopping.load(Ordering::Acquire) {
        let mut cur_excluded = excluded_window_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if prompts.check(started_at) {
            thread_frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drop_since(prompts.clear_until_ms);
        }
        cur_excluded.extend(&prompts.ids);
        if cur_excluded != last_excluded {
            last_excluded.clone_from(&cur_excluded);
            prompts.hidden = sck_lists_windows(&prompts.ids);
            if let Some((new_filter, _)) =
                build_sck_filter_and_config(&sampler_target, &cur_excluded)
            {
                if let Some(ref recording) = recording
                    && let Err(error) = recording.stream.update_content_filter(&new_filter)
                {
                    annotate_log(format!("Recording filter update failed: {error:?}"));
                }
                filter_and_config = Some((new_filter, sck_config(&sampler_target, shot_edge)));
            }
        }
        let urgent = thread_urgent.swap(false, Ordering::AcqRel);
        let interval = thread_frames
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .interval();
        // A system prompt ScreenCaptureKit can't leave out: no candidates until
        // it's answered.
        if prompts.showing() {
            thread::park_timeout(Duration::from_millis(30));
            continue;
        }
        if urgent || last_sample.elapsed() >= interval {
            last_sample = Instant::now();
            let t_ms = started_at.elapsed().as_millis() as u64;
            let frame = filter_and_config
                .as_ref()
                .and_then(|(filter, config)| capture_sck_frame(filter, config, t_ms));
            match frame {
                Some(frame) => thread_frames
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(frame, urgent),
                None if !logged_sample_failure => {
                    logged_sample_failure = true;
                    annotate_log("Screen sample failed; leaving it out of the capture");
                }
                None => {}
            }
        }
        thread::park_timeout(Duration::from_millis(30));
    }
    recording.and_then(SckRecording::finish)
}

/// How long the recording output gets to report its end once it is detached. The detach itself
/// already waits for that report, but gives up after 3 s (the bridge's `terminalGrace`), and a
/// long recording can take longer to write out.
const RECORDING_FINISH_TIMEOUT: Duration = Duration::from_secs(30);
const DETACH_FAILED_TIMEOUT: Duration = Duration::from_secs(2);
/// How long `stop_capture` gets before the stop is given up on: the capture service can stop
/// answering.
const STREAM_STOP_TIMEOUT: Duration = Duration::from_secs(10);

struct SckRecording {
    stream: SCStream,
    output: SCRecordingOutput,
    path: PathBuf,
    started: Arc<AtomicBool>,
    finished: Receiver<Result<(), String>>,
}

impl SckRecording {
    /// The output is detached while the stream keeps running (its frame handler keeps it
    /// alive), and the stream stops only after the output reports that it finished or failed.
    /// Stopping the stream while a detached output is still exporting can make the export run
    /// twice and abort, losing the file.
    fn finish(self) -> Option<PathBuf> {
        let detached = self.stream.remove_recording_output(&self.output);
        if let Err(error) = &detached {
            annotate_log(format!("Detaching the recording output failed: {error:?}"));
            stop_sck_stream(&self.stream);
        }
        // An output detached before its first frame writes no movie and never reports an end.
        // The detach waited 500 ms for a late start (the bridge's `startGrace`).
        let complete = if !self.started.load(Ordering::Acquire) {
            annotate_log("Recording output never started");
            false
        } else {
            let wait = if detached.is_ok() {
                RECORDING_FINISH_TIMEOUT
            } else {
                DETACH_FAILED_TIMEOUT
            };
            match self.finished.recv_timeout(wait) {
                Ok(Ok(())) => true,
                Ok(Err(error)) => {
                    annotate_log(format!("Recording output failed: {error}"));
                    false
                }
                Err(_) => {
                    let whole = mp4_has_movie_box(&self.path);
                    annotate_log(format!(
                        "Recording output didn't report finishing within {}s; keeping the MP4: {whole}",
                        wait.as_secs()
                    ));
                    whole
                }
            }
        };
        if detached.is_ok() {
            stop_sck_stream(&self.stream);
        }
        complete.then_some(self.path)
    }
}

/// Whether the MP4 at `path` has its `moov` box, which a writer adds only when it finishes the
/// file.
fn mp4_has_movie_box(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return false;
    };
    let mut at = 0_u64;
    while at + 8 <= len {
        let mut header = [0_u8; 16];
        if file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut header[..8]).is_err() {
            return false;
        }
        if &header[4..8] == b"moov" {
            return true;
        }
        let size = match u32::from_be_bytes([header[0], header[1], header[2], header[3]]) {
            // The box runs to the end of the file.
            0 => return false,
            // A 64-bit size follows the type.
            1 => {
                if file.read_exact(&mut header[8..16]).is_err() {
                    return false;
                }
                u64::from_be_bytes([
                    header[8], header[9], header[10], header[11], header[12], header[13],
                    header[14], header[15],
                ])
            }
            size => u64::from(size),
        };
        if size < 8 {
            return false;
        }
        at = at.saturating_add(size);
    }
    false
}

/// Stops the stream, giving up after `STREAM_STOP_TIMEOUT`. A stop that never returns leaves
/// its thread blocked inside ScreenCaptureKit.
fn stop_sck_stream(stream: &SCStream) {
    let stream = stream.clone();
    let (sender, receiver) = mpsc::sync_channel(1);
    let spawned = thread::Builder::new()
        .name("annotate-stream-stop".into())
        .spawn(move || {
            let _ = sender.send(stream.stop_capture());
        });
    if let Err(error) = spawned {
        annotate_log(format!("Could not start the stream stop: {error}"));
        return;
    }
    match receiver.recv_timeout(STREAM_STOP_TIMEOUT) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => annotate_log(format!("Stopping the capture stream failed: {error:?}")),
        Err(_) => annotate_log(format!(
            "The capture stream didn't stop within {}s",
            STREAM_STOP_TIMEOUT.as_secs()
        )),
    }
}

fn build_sck_filter_and_config(
    target: &TargetInfo,
    excluded_window_ids: &[u32],
) -> Option<(SCContentFilter, SCStreamConfiguration)> {
    let content = match SCShareableContent::get() {
        Ok(c) => c,
        Err(err) => {
            annotate_log(format!(
                "SCShareableContent::get() failed: {err:?} (screen recording granted: {})",
                screen_capture_granted()
            ));
            return None;
        }
    };
    let our_pid = std::process::id() as i32;

    let filter = if let Some(window_id) = target.window_id
        && let Some(window) = content
            .windows()
            .into_iter()
            .find(|w| w.window_id() == window_id)
    {
        SCContentFilter::create().with_window(&window).build().ok()
    } else if let Some(display) = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == target.display_id)
        .or_else(|| content.displays().into_iter().next())
    {
        let excluded_overlays: Vec<SCWindow> = content
            .windows()
            .into_iter()
            .filter(|w| {
                excluded_window_ids.contains(&w.window_id())
                    || (w
                        .owning_application()
                        .as_ref()
                        .is_some_and(|a| a.process_id() == our_pid)
                        && w.window_layer() != 0)
            })
            .collect();
        let excluded_refs: Vec<&SCWindow> = excluded_overlays.iter().collect();
        SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&excluded_refs)
            .build()
            .ok()
    } else {
        None
    }?;

    let long_edge = if target.mode == CaptureMode::Display {
        2560.0
    } else {
        1280.0
    };
    Some((filter, sck_config(target, long_edge)))
}

fn sck_config(target: &TargetInfo, long_edge: f64) -> SCStreamConfiguration {
    let (width, height) = capture_size(target, long_edge);
    let mut config = SCStreamConfiguration::new()
        .with_width(width)
        .with_height(height)
        .with_shows_cursor(true);
    if target.mode == CaptureMode::Region {
        let b = core_graphics::display::CGDisplay::new(target.display_id).bounds();
        let display = [b.origin.x, b.origin.y, b.size.width, b.size.height];
        let area = [
            target.frame.x,
            target.frame.y,
            target.frame.width,
            target.frame.height,
        ];
        let [x, y, w, h] = if display[2] > 0.0 && display[3] > 0.0 {
            crate::annotate::screens::source_rect(area, display)
        } else {
            area
        };
        config.set_source_rect(CGRect::new(x, y, w, h));
    }
    config
}

fn setup_sck_capture(
    target: &TargetInfo,
    video_output_path: Option<PathBuf>,
    excluded_window_ids: &[u32],
    started_at: Instant,
    video_offset_ms: &AtomicU64,
    live_frames: Option<Arc<LatestFrame>>,
) -> (Option<SckRecording>, Option<SCContentFilter>) {
    let Some((filter, config)) = build_sck_filter_and_config(target, excluded_window_ids) else {
        return (None, None);
    };

    if let Some(video_path) = video_output_path
        && let Ok(rec_cfg_builder) = SCRecordingOutputConfiguration::new()
            && let Ok(rec_cfg) = rec_cfg_builder.with_output_url(&video_path).map(|c| {
                c.with_video_codec(SCRecordingOutputCodec::H264)
                    .with_output_file_type(SCRecordingOutputFileType::MP4)
            })
            && let (sender, finished) = mpsc::channel()
            && let started = Arc::new(AtomicBool::new(false))
            && let Some(rec_output) = SCRecordingOutput::new_with_delegate(
                &rec_cfg,
                recording_callbacks(Arc::clone(&started), sender),
            )
            && let Ok(mut stream) = SCStream::new(&filter, &config)
            // While a frame handler is attached, detaching the recording output never stops
            // the stream on its own (`SckRecording::finish`).
            && stream
                .add_output_handler(
                    move |sample: CMSampleBuffer, _| {
                        if let Some(frames) = &live_frames {
                            frames.receive(&sample);
                        }
                    },
                    SCStreamOutputType::Screen,
                )
                .is_ok()
            && stream.add_recording_output(&rec_output).is_ok()
    {
        let before = started_at.elapsed();
        if stream.start_capture().is_ok() {
            let after = started_at.elapsed();
            video_offset_ms.store(((before + after) / 2).as_millis() as u64, Ordering::Release);
            return (
                Some(SckRecording {
                    stream,
                    output: rec_output,
                    path: video_path,
                    started,
                    finished,
                }),
                Some(filter),
            );
        }
    }

    (None, Some(filter))
}

fn recording_callbacks(
    started: Arc<AtomicBool>,
    sender: mpsc::Sender<Result<(), String>>,
) -> RecordingCallbacks {
    let fail = sender.clone();
    RecordingCallbacks::new()
        .on_start(move || started.store(true, Ordering::Release))
        .on_fail(move |error| {
            let _ = fail.send(Err(error));
        })
        .on_finish(move || {
            let _ = sender.send(Ok(()));
        })
}

fn capture_sck_frame(
    filter: &SCContentFilter,
    config: &SCStreamConfiguration,
    t_ms: u64,
) -> Option<RgbaFrame> {
    let image = SCScreenshotManager::capture_image(filter, config).ok()?;
    let width = u32::try_from(image.width()).ok()?;
    let height = u32::try_from(image.height()).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let rgba = image.rgba_data().ok()?;
    if rgba.len() != (width as usize) * (height as usize) * 4 {
        return None;
    }
    Some(RgbaFrame::new(t_ms, width, height, rgba))
}

pub(crate) fn screenshot(target: &TargetInfo, excluded_window_ids: &[u32]) -> Option<RgbaFrame> {
    let (filter, config) = build_sck_filter_and_config(target, excluded_window_ids)?;
    capture_sck_frame(&filter, &config, 0)
}

/// macOS prompts over a capture (`windows::system_prompts_over`): ScreenCaptureKit's "bypass
/// the system private window picker" question shows a second or two after the first capture
/// starts. They're left out of the recording when ScreenCaptureKit lists them, and frames that
/// could show one are never candidates, so a prompt doesn't become a keyframe.
struct SystemPrompts {
    frame: Option<crate::annotate::model::TargetFrame>,
    ids: Vec<u32>,
    hidden: Vec<u32>,
    checked: Option<Instant>,
    clear_until_ms: u64,
}

impl SystemPrompts {
    fn new(target: &TargetInfo) -> Self {
        Self {
            frame: target.window_id.is_none().then_some(target.frame),
            ids: Vec::new(),
            hidden: Vec::new(),
            checked: None,
            clear_until_ms: 0,
        }
    }

    fn check(&mut self, started_at: Instant) -> bool {
        let Some(frame) = self.frame else {
            return false;
        };
        let elapsed = started_at.elapsed();
        let every = if elapsed < Duration::from_secs(10) {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(1)
        };
        if self.checked.is_some_and(|at| at.elapsed() < every) {
            return false;
        }
        self.checked = Some(Instant::now());
        let raw = objc2::rc::autoreleasepool(|_| crate::annotate::windows::raw_windows());
        let ids = crate::annotate::windows::system_prompts_over(&raw, frame);
        let appeared = ids.iter().any(|id| !self.ids.contains(id));
        if appeared {
            annotate_log(format!("system prompt over the capture: windows {ids:?}"));
        } else {
            self.clear_until_ms = elapsed.as_millis() as u64;
        }
        self.ids = ids;
        appeared
    }

    fn showing(&self) -> bool {
        self.ids.iter().any(|id| !self.hidden.contains(id))
    }
}

fn sck_lists_windows(ids: &[u32]) -> Vec<u32> {
    if ids.is_empty() {
        return Vec::new();
    }
    SCShareableContent::get()
        .map(|content| {
            content
                .windows()
                .into_iter()
                .map(|w| w.window_id())
                .filter(|id| ids.contains(id))
                .collect()
        })
        .unwrap_or_default()
}

/// Keeps the key event tap in step with Accessibility, which macOS reports live: makes the tap
/// once it's on (no relaunch), stops it if it's turned off (an active tap whose grant is gone can
/// hold up input), and re-enables it if macOS turned it off. Returns whether it is delivering.
/// Called every 500 ms from the HID poller.
fn check_key_tap(telemetry: &Arc<SharedCaptureTelemetry>) -> bool {
    let trusted = crate::ui::platform::accessibility_granted();
    let tap = telemetry.tap_port.load(Ordering::Acquire) as *mut c_void;
    if !trusted && !tap.is_null() {
        stop_key_tap(telemetry);
    }
    let now_ms = crate::annotate::bundle::now_epoch_ms();
    if trusted
        && tap.is_null()
        && now_ms.saturating_sub(telemetry.tap_tried_ms.load(Ordering::Acquire)) >= 2_000
        && !telemetry.tap_starting.swap(true, Ordering::AcqRel)
    {
        telemetry.tap_tried_ms.store(now_ms, Ordering::Release);
        spawn_key_tap(Arc::clone(telemetry));
    }
    let live = trusted
        && !tap.is_null()
        && unsafe {
            CGEventTapIsEnabled(tap) || {
                CGEventTapEnable(tap, true);
                CGEventTapIsEnabled(tap)
            }
        };
    if telemetry.tap_live.swap(live, Ordering::AcqRel) != live {
        annotate_log(if live {
            "key tap live"
        } else if !trusted {
            "key tap off: Accessibility is off"
        } else {
            "key tap off (being made, or Secure Input is on)"
        });
    }
    live
}

/// Starts watching input across every app, with no Input Monitoring:
/// - clicks, drags and scrolls from an AppKit global mouse monitor, which needs no permission
///   (only key events need Accessibility, per `addGlobalMonitorForEvents`' documentation);
/// - ⇧ (ink), the laser and the switcher's held modifiers from polled modifier flags, which need
///   no permission either (the HID poller);
/// - key presses (the switcher's S, Esc, ⌘Z, ⌘-chords for the window log) from an active key
///   event tap, which Accessibility allows and which is made, without a relaunch, as soon as
///   Accessibility is on (`check_key_tap`).
///
/// ⌥⇧S and ⌥⇧V themselves are Carbon hotkeys and need nothing. Call on the main thread.
pub fn start_global_input_tap(telemetry: Arc<SharedCaptureTelemetry>) {
    let live = install_mouse_monitor(Arc::clone(&telemetry));
    telemetry.mouse_live.store(live, Ordering::Release);
    annotate_log(format!(
        "mouse monitor {}",
        if live {
            "installed"
        } else {
            "unavailable; polling the mouse buttons"
        }
    ));
    let poller = Arc::clone(&telemetry);
    if let Ok(handle) = thread::Builder::new()
        .name("annotate-hid-poller".into())
        .spawn(move || run_global_hid_poller(poller))
    {
        let _ = telemetry.hid_poller.set(handle.thread().clone());
    }
}

/// `struct __CGEvent`, so `-[NSEvent CGEvent]` passes objc2's encoding check.
#[repr(C)]
struct OpaqueCgEvent {
    _private: [u8; 0],
}

unsafe impl objc2::encode::RefEncode for OpaqueCgEvent {
    const ENCODING_REF: objc2::encode::Encoding =
        objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("__CGEvent", &[]));
}

const MOUSE_MONITOR_MASK: u64 = (1 << EVENT_LEFT_MOUSE_DOWN)
    | (1 << EVENT_LEFT_MOUSE_UP)
    | (1 << EVENT_RIGHT_MOUSE_DOWN)
    | (1 << EVENT_RIGHT_MOUSE_UP)
    | (1 << EVENT_SCROLL_WHEEL);

/// `+[NSEvent addGlobalMonitorForEventsMatchingMask:handler:]` for mouse buttons and scrolls.
/// AppKit sends it events bound for other apps only, so clicks on Scrawl's own windows (the stop
/// control, the HUD) never arrive. The monitor lives as long as the app.
fn install_mouse_monitor(telemetry: Arc<SharedCaptureTelemetry>) -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    let Some(class) = AnyClass::get(c"NSEvent") else {
        return false;
    };
    let block = block2::RcBlock::new(move |event: ptr::NonNull<AnyObject>| {
        let event: &AnyObject = unsafe { event.as_ref() };
        let cg: *mut OpaqueCgEvent = unsafe { msg_send![event, CGEvent] };
        if !cg.is_null() {
            mouse_event(&telemetry, cg.cast());
        }
    });
    let monitor: Option<objc2::rc::Retained<AnyObject>> = unsafe {
        msg_send![class, addGlobalMonitorForEventsMatchingMask: MOUSE_MONITOR_MASK, handler: &*block]
    };
    monitor.map(std::mem::forget).is_some()
}

fn mouse_event(telemetry: &SharedCaptureTelemetry, event: EventRef) {
    if !telemetry.active.load(Ordering::Acquire) {
        return;
    }
    let event_type = unsafe { CGEventGetType(event) };
    let flags = unsafe { CGEventGetFlags(event) };
    let pure_shift =
        (flags & FLAG_SHIFT) != 0 && (flags & (FLAG_COMMAND | FLAG_CONTROL | FLAG_ALTERNATE)) == 0;
    let t_ms = telemetry.elapsed_ms();
    let loc = unsafe { CGEventGetLocation(event) };
    match event_type {
        EVENT_LEFT_MOUSE_DOWN | EVENT_RIGHT_MOUSE_DOWN => {
            if !pure_shift {
                telemetry.pointer_down(t_ms, loc.x, loc.y);
            } else if event_type == EVENT_LEFT_MOUSE_DOWN {
                telemetry.shift_down(t_ms, loc.x, loc.y);
            }
        }
        EVENT_LEFT_MOUSE_UP | EVENT_RIGHT_MOUSE_UP => {
            let right = event_type == EVENT_RIGHT_MOUSE_UP;
            let shift_press = !right && telemetry.shift_up(t_ms, loc.x, loc.y);
            if !shift_press && !pure_shift {
                telemetry.pointer_up(t_ms, loc.x, loc.y, right);
            }
        }
        EVENT_SCROLL_WHEEL => {
            let dy =
                unsafe { CGEventGetIntegerValueField(event, SCROLL_WHEEL_DELTA_AXIS_1) } as f32;
            let dx =
                unsafe { CGEventGetIntegerValueField(event, SCROLL_WHEEL_DELTA_AXIS_2) } as f32;
            if dx.abs() > 0.0 || dy.abs() > 0.0 {
                let (nx, ny, _, _) = telemetry.normalize_point(loc.x, loc.y);
                telemetry
                    .events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(InteractionEvent::Scroll {
                        t: t_ms,
                        x: nx,
                        y: ny,
                        dx,
                        dy,
                        label: None,
                    });
            }
        }
        _ => {}
    }
}

fn stop_key_tap(telemetry: &SharedCaptureTelemetry) {
    annotate_log("Accessibility is off; stopping the key tap");
    let tap = telemetry.tap_port.swap(0, Ordering::AcqRel) as *mut c_void;
    if !tap.is_null() {
        unsafe { CGEventTapEnable(tap, false) };
    }
    let old = telemetry.tap_run_loop.swap(0, Ordering::AcqRel) as *mut c_void;
    if !old.is_null() {
        unsafe {
            CFRunLoopStop(old);
            CFRelease(old.cast_const());
        }
    }
}

/// Makes the key tap on its own thread and runs it until `stop_key_tap`. It's an active tap
/// (`kCGEventTapOptionDefault`), which needs Accessibility; a listen-only one would need Input
/// Monitoring. It hands every event on unchanged.
fn spawn_key_tap(telemetry: Arc<SharedCaptureTelemetry>) {
    let starting = Arc::clone(&telemetry);
    let spawned = thread::Builder::new()
        .name("annotate-key-tap".into())
        .spawn(move || {
            let mask = 1_u64 << EVENT_KEY_DOWN;
            let user_info = Arc::into_raw(Arc::clone(&telemetry))
                .cast_mut()
                .cast::<c_void>();
            let tap = unsafe {
                CGEventTapCreate(
                    K_CG_SESSION_EVENT_TAP,
                    K_CG_TAIL_APPEND_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_DEFAULT,
                    mask,
                    key_tap_callback,
                    user_info,
                )
            };
            annotate_log(format!(
                "key tap: CGEventTapCreate -> {tap:p} (Accessibility {})",
                if crate::ui::platform::accessibility_granted() {
                    "on"
                } else {
                    "off"
                }
            ));
            let source = if tap.is_null() {
                ptr::null_mut()
            } else {
                unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) }
            };
            if source.is_null() {
                if tap.is_null() {
                    let _ = unsafe { Arc::from_raw(user_info.cast::<SharedCaptureTelemetry>()) };
                }
                telemetry.tap_starting.store(false, Ordering::Release);
                return;
            }
            let run_loop = unsafe { CFRunLoopGetCurrent() };
            let retained = unsafe { CFRetain(run_loop.cast_const()) } as u64;
            telemetry.tap_run_loop.store(retained, Ordering::Release);
            telemetry.tap_port.store(tap as u64, Ordering::Release);
            telemetry.tap_starting.store(false, Ordering::Release);
            unsafe {
                CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                CFRunLoopRun();
                CGEventTapEnable(tap, false);
                CFRunLoopRemoveSource(run_loop, source, kCFRunLoopCommonModes);
                CFRelease(source);
            }
            if telemetry
                .tap_run_loop
                .compare_exchange(retained, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                unsafe { CFRelease(retained as CfTypeRef) };
            }
        });
    if spawned.is_err() {
        starting.tap_starting.store(false, Ordering::Release);
    }
}

unsafe extern "C" fn key_tap_callback(
    _proxy: *mut c_void,
    event_type: u32,
    event: EventRef,
    user_info: *mut c_void,
) -> EventRef {
    if user_info.is_null() || event.is_null() {
        return event;
    }
    let telemetry = unsafe { &*user_info.cast::<SharedCaptureTelemetry>() };
    if event_type == EVENT_TAP_DISABLED_BY_TIMEOUT || event_type == EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        let tap = telemetry.tap_port.load(Ordering::Acquire) as *mut c_void;
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
        return event;
    }
    if event_type != EVENT_KEY_DOWN {
        return event;
    }

    let flags = unsafe { CGEventGetFlags(event) };
    let cmd = (flags & FLAG_COMMAND) != 0;
    let ctrl = (flags & FLAG_CONTROL) != 0;
    let alt = (flags & FLAG_ALTERNATE) != 0;
    let shift = (flags & FLAG_SHIFT) != 0;
    let keycode = unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_KEYCODE) } as u16;
    if telemetry.matches_shortcut(keycode, cmd, ctrl, alt, shift) {
        if unsafe { CGEventGetIntegerValueField(event, KEYBOARD_EVENT_AUTOREPEAT) } == 0 {
            telemetry.emit_capture_shortcut();
        }
        return event;
    }
    if telemetry.matches_cancel(keycode, flags) {
        telemetry.press_cancel();
    }
    if !telemetry.active.load(Ordering::Acquire) {
        return event;
    }

    let t_ms = telemetry.elapsed_ms();
    if cmd && !ctrl && !alt && !shift && (keycode == layout_z_keycode() || keycode == KEY_Z) {
        let _ = telemetry.ui_sender.try_send(LiveOverlayEvent::UndoStroke);
    } else if (cmd || ctrl)
        && let Some(key_name) = shortcut_key_name(keycode)
    {
        let mut chord = String::new();
        if ctrl {
            chord.push('⌃');
        }
        if alt {
            chord.push('⌥');
        }
        if shift {
            chord.push('⇧');
        }
        if cmd {
            chord.push('⌘');
        }
        chord.push_str(&key_name);
        telemetry.window_log_request.store(true, Ordering::Release);
        telemetry
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(InteractionEvent::Key {
                t: t_ms,
                shortcut: chord,
            });
    }
    event
}

fn current_mouse_location() -> Option<CGPoint> {
    let ev = unsafe { CGEventCreate(ptr::null()) };
    if ev.is_null() {
        return None;
    }
    let loc = unsafe { CGEventGetLocation(ev) };
    unsafe { CFRelease(ev.cast()) };
    Some(loc)
}

pub fn current_mouse_screen() -> Option<[f32; 2]> {
    current_mouse_location().map(|p| [p.x as f32, p.y as f32])
}

pub fn wait_for_modifiers_released(max_wait_ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(max_wait_ms);
    while Instant::now() < deadline {
        let flags = unsafe { CGEventSourceFlagsState(0) | CGEventSourceFlagsState(1) };
        let any_mod = (flags & (FLAG_COMMAND | FLAG_CONTROL | FLAG_ALTERNATE | FLAG_SHIFT)) != 0;
        if !any_mod {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn post_synthetic_cmd_v() {
    let v_code = layout_v_keycode();
    unsafe {
        let down = CGEventCreateKeyboardEvent(ptr::null(), v_code, true);
        if !down.is_null() {
            CGEventSetFlags(down, FLAG_COMMAND);
            CGEventPost(0, down);
            CFRelease(down.cast());
        }
        thread::sleep(Duration::from_millis(12));
        let up = CGEventCreateKeyboardEvent(ptr::null(), v_code, false);
        if !up.is_null() {
            CGEventSetFlags(up, FLAG_COMMAND);
            CGEventPost(0, up);
            CFRelease(up.cast());
        }
    }
}

pub fn post_synthetic_click(screen_x: f64, screen_y: f64) {
    let pt = CGPoint {
        x: screen_x,
        y: screen_y,
    };
    unsafe {
        let down = CGEventCreateMouseEvent(ptr::null(), EVENT_LEFT_MOUSE_DOWN, pt, 0);
        if !down.is_null() {
            CGEventPost(0, down);
            CFRelease(down.cast());
        }
        thread::sleep(Duration::from_millis(14));
        let up = CGEventCreateMouseEvent(ptr::null(), EVENT_LEFT_MOUSE_UP, pt, 0);
        if !up.is_null() {
            CGEventPost(0, up);
            CFRelease(up.cast());
        }
    }
}

const POLL_EVERY: Duration = Duration::from_millis(8);
const CHECK_TAP_EVERY: Duration = Duration::from_millis(500);

/// How long the HID poller may sleep when nothing wants its polls: until the key tap's next check.
fn idle_rest(since_tap_check: Option<Duration>) -> Duration {
    since_tap_check.map_or(POLL_EVERY, |since| CHECK_TAP_EVERY.saturating_sub(since))
}

/// Whether ⇧ must be let go before it draws: it was held with another modifier, as in a shortcut.
fn awaits_shift_release(awaiting: bool, shift: bool, other: bool) -> bool {
    shift && (awaiting || other)
}

/// Poller of modifier flags and mouse buttons, neither of which needs a permission, so
/// Shift-laser (`⇧` + move) and Shift-drag ink (`⇧` + drag) work across all apps (including
/// Karabiner's virtual HID). It polls at 120 Hz while `SharedCaptureTelemetry::polls_input`, which
/// unparks it, and otherwise wakes only for the key tap. Every 500 ms it keeps the key tap in step
/// with Accessibility. Key codes are never polled: reading them is Input Monitoring's.
fn run_global_hid_poller(telemetry: Arc<SharedCaptureTelemetry>) {
    let mut prev_shift_ink = false;
    let mut await_shift_release = false;
    let mut prev_mod_mask = 0_u8;
    let mut prev_buttons = [false; 2];
    let mut last_tap_check: Option<Instant> = None;
    loop {
        let polling = telemetry.polls_input();
        if polling {
            thread::sleep(POLL_EVERY);
        } else {
            thread::park_timeout(idle_rest(last_tap_check.map(|t| t.elapsed())));
        }
        if last_tap_check.is_none_or(|t| t.elapsed() >= CHECK_TAP_EVERY) {
            check_key_tap(&telemetry);
            last_tap_check = Some(Instant::now());
        }

        // Combine COMBINED_SESSION_STATE (0, includes Karabiner virtual HID) and HID_SYSTEM_STATE (1).
        let flags = unsafe { CGEventSourceFlagsState(0) | CGEventSourceFlagsState(1) };
        let cmd = (flags & FLAG_COMMAND) != 0;
        let ctrl = (flags & FLAG_CONTROL) != 0;
        let alt = (flags & FLAG_ALTERNATE) != 0;
        let shift = (flags & FLAG_SHIFT) != 0;
        await_shift_release = awaits_shift_release(await_shift_release, shift, cmd || ctrl || alt);
        let mod_mask =
            (u8::from(cmd) << 3) | (u8::from(ctrl) << 2) | (u8::from(alt) << 1) | u8::from(shift);
        if mod_mask != prev_mod_mask {
            annotate_log(format!(
                "hid_poller: cmd={cmd} ctrl={ctrl} alt={alt} shift={shift}"
            ));
            prev_mod_mask = mod_mask;
        }

        let buttons = unsafe {
            [
                CGEventSourceButtonState(1, 0) || CGEventSourceButtonState(0, 0),
                CGEventSourceButtonState(1, 1) || CGEventSourceButtonState(0, 1),
            ]
        };
        // The first read after a rest is only a baseline: a button already down isn't a click.
        if !polling || !telemetry.active.load(Ordering::Acquire) {
            prev_shift_ink = false;
            prev_buttons = buttons;
            continue;
        }

        let Some(loc) = current_mouse_location() else {
            continue;
        };
        *telemetry
            .pointer_screen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = [loc.x as f32, loc.y as f32];

        poll_clicks(
            &telemetry,
            &mut prev_buttons,
            buttons,
            (loc.x, loc.y),
            shift && !cmd && !ctrl && !alt,
            |x, y| telemetry.on_own_window(x, y),
        );

        let pure_shift = shift && !cmd && !ctrl && !alt && !await_shift_release;
        track_shift_ink(&telemetry, (loc.x, loc.y), pure_shift, prev_shift_ink);

        prev_shift_ink = pure_shift;
    }
}

fn shortcut_key_name(keycode: u16) -> Option<String> {
    let _ = init_keyboard_layout_map();
    let chars = LAYOUT_KEY_CHARS.get();
    key_name(keycode, |code| chars.and_then(|c| c.get(&code).copied()))
}

fn key_name(keycode: u16, layout_char: impl Fn(u16) -> Option<char>) -> Option<String> {
    let fixed = match keycode {
        36 | 76 => "↩",
        48 => "⇥",
        49 => "Space",
        51 => "⌫",
        53 => "Esc",
        117 => "⌦",
        123 => "←",
        124 => "→",
        125 => "↓",
        126 => "↑",
        115 => "Home",
        119 => "End",
        116 => "PgUp",
        121 => "PgDn",
        122 => "F1",
        120 => "F2",
        99 => "F3",
        118 => "F4",
        96 => "F5",
        97 => "F6",
        98 => "F7",
        100 => "F8",
        101 => "F9",
        109 => "F10",
        103 => "F11",
        111 => "F12",
        _ => "",
    };
    if !fixed.is_empty() {
        return Some(fixed.to_string());
    }
    layout_char(keycode)
        .or_else(|| ansi_key_char(keycode))
        .map(|c| c.to_uppercase().collect())
}

fn ansi_key_char(keycode: u16) -> Option<char> {
    const ANSI: &str = "asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj'k;\\,/nm.";
    ANSI.chars()
        .nth(usize::from(keycode))
        .filter(|&c| c != '\0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::model::TargetFrame;

    #[test]
    #[ignore = "records the screen; needs Screen Recording for the process that runs the test"]
    fn recording_ends_with_a_complete_mp4() {
        let target = TargetInfo {
            mode: CaptureMode::Display,
            app: None,
            bundle_id: None,
            window_title: None,
            window_id: None,
            display_id: main_display_id(),
            frame: TargetFrame {
                x: 0.0,
                y: 0.0,
                width: 1280.0,
                height: 800.0,
                scale: 2.0,
            },
        };
        let path =
            std::env::temp_dir().join(format!("{}.mp4", crate::annotate::bundle::make_bundle_id()));
        let (Some(recording), _) = setup_sck_capture(
            &target,
            Some(path.clone()),
            &[],
            Instant::now(),
            &AtomicU64::new(0),
            None,
        ) else {
            panic!("could not start recording (is Screen Recording granted?)");
        };
        thread::sleep(Duration::from_secs(2));
        let started = Instant::now();
        let video = recording.finish().expect("output failed");
        println!("finished in {:?}", started.elapsed());
        assert!(mp4_has_movie_box(&video), "MP4 has no moov box");
        std::fs::remove_file(video).unwrap();
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn file_has_movie_box(bytes: &[u8]) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("movie.mp4");
        std::fs::write(&path, bytes).unwrap();
        mp4_has_movie_box(&path)
    }

    #[test]
    fn a_finished_mp4_has_its_movie_box() {
        let finished = [
            mp4_box(b"ftyp", b"isom"),
            mp4_box(b"mdat", &[0; 64]),
            mp4_box(b"moov", &[0; 8]),
        ]
        .concat();
        assert!(file_has_movie_box(&finished));
    }

    #[test]
    fn a_movie_box_after_a_64_bit_sized_mdat_is_found() {
        let mut large = mp4_box(b"ftyp", b"isom");
        large.extend_from_slice(&1_u32.to_be_bytes());
        large.extend_from_slice(b"mdat");
        large.extend_from_slice(&(16_u64 + 32).to_be_bytes());
        large.extend_from_slice(&[0; 32]);
        large.extend(mp4_box(b"moov", &[]));
        assert!(file_has_movie_box(&large));
    }

    #[test]
    fn moov_bytes_inside_the_mdat_are_not_a_movie_box() {
        let mut media_says_moov = mp4_box(b"ftyp", b"isom");
        media_says_moov.extend(mp4_box(b"mdat", b"....moov...."));
        assert!(!file_has_movie_box(&media_says_moov));
    }

    #[test]
    fn a_missing_file_has_no_movie_box() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!mp4_has_movie_box(&dir.path().join("missing.mp4")));
    }

    #[test]
    fn shortcut_keys_are_named_by_the_layout_not_their_qwerty_position() {
        let dvorak = |code: u16| match code {
            45 => Some('b'),
            40 => Some('t'),
            13 => Some(','),
            _ => None,
        };
        assert_eq!(key_name(45, dvorak).as_deref(), Some("B"));
        assert_eq!(key_name(40, dvorak).as_deref(), Some("T"));
        assert_eq!(key_name(13, dvorak).as_deref(), Some(","));
        let odd = |_| Some('x');
        assert_eq!(key_name(36, odd).as_deref(), Some("↩"));
        assert_eq!(key_name(123, odd).as_deref(), Some("←"));
        assert_eq!(key_name(122, odd).as_deref(), Some("F1"));
        assert_eq!(key_name(53, odd).as_deref(), Some("Esc"));
    }

    #[test]
    fn shortcut_keys_fall_back_to_ansi_positions_without_a_layout() {
        let none = |_| None;
        assert_eq!(key_name(45, none).as_deref(), Some("N"));
        assert_eq!(key_name(10, none), None);
        assert_eq!(key_name(200, none), None);
    }

    #[test]
    fn the_mouse_monitor_reads_cg_events_from_appkit_events() {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        let class = AnyClass::get(c"NSEvent").expect("NSEvent");
        let point = CGPoint { x: 100.0, y: 200.0 };
        let cg = unsafe { CGEventCreateMouseEvent(ptr::null(), EVENT_LEFT_MOUSE_DOWN, point, 0) };
        assert!(!cg.is_null());
        // A new event carries the modifiers held on the real keyboard, and ⇧ makes it a drawing.
        unsafe { CGEventSetFlags(cg, 0) };
        let event: Option<objc2::rc::Retained<AnyObject>> =
            unsafe { msg_send![class, eventWithCGEvent: cg.cast::<OpaqueCgEvent>()] };
        let event = event.expect("an NSEvent");
        let back: *mut OpaqueCgEvent = unsafe { msg_send![&*event, CGEvent] };
        assert!(!back.is_null());
        assert_eq!(
            unsafe { CGEventGetType(back.cast()) },
            EVENT_LEFT_MOUSE_DOWN
        );

        let (sender, _receiver) = flume::unbounded();
        let telemetry = SharedCaptureTelemetry::new(sender);
        telemetry.reset_for_session(TargetFrame {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 1000.0,
            scale: 2.0,
        });
        mouse_event(&telemetry, back.cast());
        let up = unsafe { CGEventCreateMouseEvent(ptr::null(), EVENT_LEFT_MOUSE_UP, point, 0) };
        unsafe { CGEventSetFlags(up, 0) };
        mouse_event(&telemetry, up);
        unsafe {
            CFRelease(up.cast());
            CFRelease(cg.cast());
        }
        let (events, _) = telemetry.finish_session();
        assert!(
            matches!(events[..], [InteractionEvent::Click { x, y, .. }] if (x - 0.1).abs() < 1e-3 && (y - 0.2).abs() < 1e-3),
            "{events:?}"
        );
        assert_eq!(
            MOUSE_MONITOR_MASK & (1 << EVENT_KEY_DOWN),
            0,
            "keys need Accessibility"
        );
    }

    fn click(t: &SharedCaptureTelemetry, from: (f64, f64), to: (f64, f64), flags: [u64; 2]) {
        for (kind, (x, y), flags) in [
            (EVENT_LEFT_MOUSE_DOWN, from, flags[0]),
            (EVENT_LEFT_MOUSE_UP, to, flags[1]),
        ] {
            let cg = unsafe { CGEventCreateMouseEvent(ptr::null(), kind, CGPoint { x, y }, 0) };
            assert!(!cg.is_null());
            unsafe { CGEventSetFlags(cg, flags) };
            mouse_event(t, cg);
            unsafe { CFRelease(cg.cast()) };
        }
    }

    fn session(width: f64, height: f64) -> Arc<SharedCaptureTelemetry> {
        let (sender, _receiver) = flume::unbounded();
        let telemetry = SharedCaptureTelemetry::new(sender);
        telemetry.reset_for_session(TargetFrame {
            x: 0.0,
            y: 0.0,
            width,
            height,
            scale: 2.0,
        });
        telemetry
    }

    #[test]
    fn a_shift_click_drops_numbered_pins_and_is_not_a_click() {
        let telemetry = session(1000.0, 1000.0);
        let shift = [FLAG_SHIFT; 2];
        click(&telemetry, (100.0, 200.0), (103.0, 202.0), shift);
        click(&telemetry, (500.0, 500.0), (500.0, 500.0), shift);
        click(&telemetry, (700.0, 300.0), (700.0, 300.0), [FLAG_SHIFT, 0]);
        click(&telemetry, (100.0, 800.0), (300.0, 800.0), shift);
        let cmd_shift = [FLAG_SHIFT | FLAG_COMMAND; 2];
        click(&telemetry, (900.0, 900.0), (900.0, 900.0), cmd_shift);

        let (events, strokes) = telemetry.finish_session();
        let pins: Vec<_> = strokes
            .iter()
            .map(|s| (s.pin, s.normalized_points()[0]))
            .collect();
        assert_eq!(
            pins,
            vec![
                (Some(1), [0.1, 0.2]),
                (Some(2), [0.5, 0.5]),
                (Some(3), [0.7, 0.3])
            ]
        );
        let shape = crate::annotate::sketch::shape_of(&strokes[0]);
        assert_eq!(shape, crate::annotate::model::Shape::Pin);
        assert!(
            matches!(events[..], [InteractionEvent::Click { x, .. }] if (x - 0.9).abs() < 1e-3),
            "{events:?}"
        );
    }

    #[test]
    fn an_idle_poller_sleeps_until_the_key_taps_next_check() {
        let ms = Duration::from_millis;
        assert_eq!(idle_rest(None), POLL_EVERY, "the first check is at launch");
        assert_eq!(idle_rest(Some(ms(0))), CHECK_TAP_EVERY);
        assert_eq!(idle_rest(Some(ms(120))), ms(380), "after an early wake");
        assert_eq!(idle_rest(Some(ms(900))), ms(0));
    }

    #[test]
    fn only_a_shift_held_with_another_modifier_must_be_let_go_before_it_draws() {
        let hold = |reads: &[(bool, bool)]| {
            reads.iter().fold(false, |awaiting, &(shift, other)| {
                awaits_shift_release(awaiting, shift, other)
            })
        };
        assert!(!hold(&[(true, false)]), "held alone as the session starts");
        assert!(hold(&[(true, true), (true, false)]), "left from ⌥⇧S");
        assert!(!hold(&[(true, true), (false, true), (true, false)]));
    }
}
