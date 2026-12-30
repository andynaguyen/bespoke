//! macOS only: it captures the window with `CGWindowListCreateImageFromArray`, which
//! needs no Screen Recording permission for the app's own windows.

use std::cell::Cell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{AnyWindowHandle, App, AsyncApp};

use crate::ui::platform::{ns_view, ns_window};

thread_local! {
    static CAPTURE_OVERLAY: Cell<bool> = const { Cell::new(false) };
    static CAPTURE_CAPSULE: Cell<bool> = const { Cell::new(false) };
    static CAPTURE_COLLABORATE: Cell<bool> = const { Cell::new(false) };
    static CAPTURE_SCREEN: Cell<bool> = const { Cell::new(false) };
}

fn target_window(cx: &App) -> Option<AnyWindowHandle> {
    if CAPTURE_COLLABORATE.get() {
        return crate::annotate::collaborate::window_handle(cx);
    }
    if CAPTURE_CAPSULE.get() {
        return crate::annotate::capsule::window_handle(cx);
    }
    if CAPTURE_OVERLAY.get() {
        crate::ui::overlay::window_handle(cx)
    } else {
        crate::ui::main_window(cx).map(Into::into)
    }
}

/// The window that takes pressed keys: an open dialog's window while it covers the main window,
/// since the capture still comes from `target_window`, which includes the dialog.
fn key_window(cx: &App) -> Option<AnyWindowHandle> {
    if !CAPTURE_OVERLAY.get()
        && let Some(dialog) =
            crate::ui::main_view(cx).and_then(|main| main.read(cx).dialog_window())
    {
        return Some(dialog);
    }
    target_window(cx)
}

pub fn requested() -> bool {
    std::env::var_os("BESPOKE_DEV_SNAPSHOT").is_some()
}

pub fn start(cx: &mut App) {
    let Some(dir) = std::env::var_os("BESPOKE_DEV_SNAPSHOT").map(PathBuf::from) else {
        return;
    };
    let pages: Vec<String> = std::env::var("BESPOKE_DEV_PAGES")
        .unwrap_or_else(|_| "dictate".into())
        .split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if let Ok(language) = std::env::var("BESPOKE_DEV_LANGUAGE") {
        crate::ui::apply_language(&language, cx);
    }
    if let Ok(theme) = std::env::var("BESPOKE_DEV_THEME") {
        let setting = match theme.as_str() {
            "dark" => crate::settings::Theme::Dark,
            "light" => crate::settings::Theme::Light,
            _ => crate::settings::Theme::System,
        };
        crate::ui::theme::apply_theme_setting(setting, cx);
    }
    let _ = std::fs::create_dir_all(&dir);
    cx.spawn(async move |cx| {
        wait(cx, 1500).await;
        for page in pages {
            let (rest, key) = page.split_once('!').unwrap_or((page.as_str(), ""));
            let (target, tabs) = rest.split_once('#').unwrap_or((rest, ""));
            let _ = cx.update(|cx| navigate(target, cx));
            // A locked or covered screen stops GPUI's display link, so draw by hand. Three passes
            // pick up images that finish loading.
            for _ in 0..3 {
                wait(cx, 400).await;
                force_draw(cx);
            }
            if let Ok(count) = tabs.parse::<usize>() {
                let _ = cx.update(|cx| press_tab(count, cx));
                for _ in 0..2 {
                    wait(cx, 200).await;
                    force_draw(cx);
                }
            }
            if !key.is_empty() {
                let _ = cx.update(|cx| press_key(key, cx));
                for _ in 0..2 {
                    wait(cx, 200).await;
                    force_draw(cx);
                }
            }
            let path = dir.join(format!("{}.png", page.replace([':', '@', '#', '!'], "-")));
            let saved = cx.update(|cx| capture(&path, cx)).unwrap_or(false);
            log::info!("snapshot {} -> {} ({})", page, path.display(), saved);
        }
        let _ = cx.update(|cx| cx.quit());
    })
    .detach();
}

async fn wait(cx: &mut AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}

fn navigate(page: &str, cx: &mut App) {
    if let Some(action) = page.strip_prefix("scrawl:") {
        CAPTURE_SCREEN.set(true);
        let action = match action {
            "latest" => crate::annotate::coordinator::MenuAction::OpenLatest,
            _ => crate::annotate::coordinator::MenuAction::ChooseTarget,
        };
        crate::annotate::coordinator::menu(action);
        return;
    }
    CAPTURE_SCREEN.set(false);
    CAPTURE_COLLABORATE.set(false);
    if let Some(form) = page.strip_prefix("collaborate:") {
        CAPTURE_COLLABORATE.set(true);
        crate::annotate::collaborate::dev_preview(form, cx);
        return;
    }
    if let Some(kind) = page.strip_prefix("capsule:") {
        CAPTURE_CAPSULE.set(true);
        crate::annotate::capsule::dev_preview(kind);
        return;
    }
    CAPTURE_CAPSULE.set(false);
    if let Some(kind) = page.strip_prefix("overlay:") {
        CAPTURE_OVERLAY.set(true);
        crate::ui::overlay::dev_preview(kind, cx);
        return;
    }
    if CAPTURE_OVERLAY.replace(false) {
        crate::ui::overlay::hide(cx);
    }
    if let Some(kind) = page.strip_prefix("toast:") {
        sample_toast(kind, cx);
        return;
    }
    if let Some(kind) = page.strip_prefix("dialog:") {
        open_dialog(kind, cx);
        return;
    }
    if page == "annotate:latest" {
        if let Some(capture) = crate::annotate::handoff::recent_captures(1).first() {
            crate::ui::pages::captures::inspect(capture.dir().to_path_buf(), cx);
        }
        return;
    }
    let Some(main) = crate::ui::main_view(cx) else {
        log::warn!("snapshot: no main view");
        return;
    };
    let Some(handle) = crate::ui::main_window(cx) else {
        log::warn!("snapshot: no main window");
        return;
    };
    let page = page.to_string();
    let result = handle.update(cx, move |_, window, cx| {
        main.update(cx, |main, cx| main.dev_navigate(&page, window, cx));
    });
    if let Err(e) = result {
        log::warn!("snapshot: navigation failed: {e}");
    }
}

fn sample_toast(kind: &str, cx: &mut App) {
    use crate::ui::toast::{ToastKind, show};
    let kind = match kind {
        "info" => ToastKind::Info,
        "warning" => ToastKind::Warning,
        _ => ToastKind::Error,
    };
    show(
        kind,
        "Microphone unavailable",
        Some("Bespoke could not open the selected microphone.".into()),
        cx,
    );
}

fn open_dialog(kind: &str, cx: &mut App) {
    let Some(handle) = crate::ui::main_window(cx) else {
        return;
    };
    let kind = kind.to_string();
    let _ = handle.update(cx, move |_, window, cx| match kind.as_str() {
        "whatsnew" => {
            if let Some(note) = crate::ui::whats_new::latest_release_note() {
                crate::ui::whats_new::open_modal(note, false, window, cx);
            }
        }
        "word" => crate::ui::pages::dev_open_entry_dialog(true, window, cx),
        "triage" => crate::ui::pages::triage::open(window, cx),
        _ => crate::ui::pages::dev_open_entry_dialog(false, window, cx),
    });
}

fn press_key(key: &str, cx: &mut App) {
    let Some(handle) = key_window(cx) else {
        return;
    };
    let Ok(keystroke) = gpui::Keystroke::parse(key) else {
        log::warn!("snapshot: unknown key {key}");
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        crate::ui::components::set_keyboard_modality(true, window, cx);
        window.dispatch_keystroke(keystroke, cx);
    });
}

fn press_tab(count: usize, cx: &mut App) {
    let Some(handle) = key_window(cx) else {
        return;
    };
    let _ = handle.update(cx, |_, window, cx| {
        crate::ui::components::set_keyboard_modality(true, window, cx);
        for _ in 0..count {
            window.focus_next();
        }
    });
}

fn target_window_before_its_popups(cx: &mut App) -> Vec<AnyWindowHandle> {
    let mut handles: Vec<AnyWindowHandle> = target_window(cx).into_iter().collect();
    for handle in cx.windows() {
        if !handles.contains(&handle) {
            handles.push(handle);
        }
    }
    handles
}

fn force_draw(cx: &mut AsyncApp) {
    let views: Vec<usize> = cx
        .update(|cx| {
            target_window_before_its_popups(cx)
                .into_iter()
                .filter_map(|handle| {
                    handle
                        .update(cx, |_, window, _| {
                            ns_view(window).map(|view| std::ptr::from_ref(view) as usize)
                        })
                        .ok()
                        .flatten()
                })
                .collect()
        })
        .unwrap_or_default();
    for view in views {
        let view = view as *mut objc2::runtime::AnyObject;
        // SAFETY: GPUI's content view implements displayLayer:, and nothing
        // borrows the app while it draws.
        unsafe {
            let _: () = objc2::msg_send![view, displayLayer: std::ptr::null_mut::<objc2::runtime::AnyObject>()];
        }
    }
}

fn capture(path: &std::path::Path, cx: &mut App) -> bool {
    if CAPTURE_SCREEN.get() {
        // Annotate's picker and capsule span several windows, so these pages
        // capture the main display. Needs the Screen Recording permission.
        return std::process::Command::new("screencapture")
            .args(["-x", "-m"])
            .arg(path)
            .status()
            .is_ok_and(|status| status.success());
    }
    capture_window(path, cx)
}

fn capture_window(path: &std::path::Path, cx: &mut App) -> bool {
    use objc2_core_foundation::{CFArray, CFRetained, CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{
        CGRectNull, CGWindowImageOption, CGWindowListCreate, CGWindowListOption,
    };

    let Some(handle) = target_window(cx) else {
        return false;
    };
    let found = handle
        .update(cx, |_, window, _| {
            let ns_window = ns_window(window)?;
            let screen_height = ns_window.screen()?.frame().size.height;
            let frame = ns_window.frame();
            // CoreGraphics counts y down from the top of the main screen.
            let top = screen_height - frame.origin.y - frame.size.height;
            let rect = CGRect::new(
                CGPoint::new(frame.origin.x, top),
                CGSize::new(frame.size.width, frame.size.height),
            );
            let children: Vec<u32> = ns_window
                .childWindows()
                .map(|children| {
                    children
                        .iter()
                        .filter(|child| child.isVisible())
                        .map(|child| child.windowNumber() as u32)
                        .collect()
                })
                .unwrap_or_default();
            Some((ns_window.windowNumber() as u32, rect, children))
        })
        .ok()
        .flatten();
    let Some((number, frame, children)) = found else {
        return false;
    };
    let overlays = crate::ui::popup::overlay_numbers(cx);

    // `BESPOKE_DEV_DESKTOP=1` keeps what is on screen below the window, so
    // glass shows what it refracts. It needs the Screen Recording permission.
    let desktop = std::env::var_os("BESPOKE_DEV_DESKTOP").is_some();
    let mut ids: Vec<*const c_void> = overlays
        .iter()
        .chain(&children)
        .chain(std::iter::once(&number))
        .map(|&id| id as usize as *const c_void)
        .collect();
    if desktop
        && let Some(below) =
            CGWindowListCreate(CGWindowListOption::OptionOnScreenBelowWindow, number)
    {
        // SAFETY: the array holds window numbers, and every index is in range.
        ids.extend((0..below.count()).map(|index| unsafe { below.value_at_index(index) }));
    }
    // SAFETY: the values are window numbers, not objects, so the array gets no callbacks.
    let windows: Option<CFRetained<CFArray>> =
        unsafe { CFArray::new(None, ids.as_mut_ptr(), ids.len() as isize, std::ptr::null()) };
    let Some(windows) = windows else {
        return false;
    };
    // ScreenCaptureKit needs the Screen Recording permission even for the app's own windows.
    #[allow(deprecated)]
    // SAFETY: `windows` holds window numbers, as the call expects.
    let image = unsafe {
        objc2_core_graphics::CGWindowListCreateImageFromArray(
            if desktop { frame } else { CGRectNull },
            &windows,
            CGWindowImageOption::BoundsIgnoreFraming,
        )
    };
    image
        .and_then(|image| crate::apps::png(&image))
        .is_some_and(|png| std::fs::write(path, png).is_ok())
}
