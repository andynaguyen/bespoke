//! Registration runs on the main thread, because Carbon binds hotkeys to the
//! main run loop.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use global_hotkey::hotkey::HotKey as Shortcut;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use log::{debug, error};

use crate::app_handle::AppHandle;

use crate::settings::ShortcutBinding;
use crate::settings::get_settings;

use super::handler::handle_shortcut_event;

struct Registration {
    binding_id: String,
    shortcut: Shortcut,
}

fn registrations() -> &'static Mutex<HashMap<u32, Registration>> {
    static REGISTRATIONS: OnceLock<Mutex<HashMap<u32, Registration>>> = OnceLock::new();
    REGISTRATIONS.get_or_init(Default::default)
}

static MANAGER: OnceLock<GlobalHotKeyManager> = OnceLock::new();

pub fn install(app: &AppHandle) {
    match GlobalHotKeyManager::new() {
        Ok(manager) => {
            let _ = MANAGER.set(manager);
        }
        Err(e) => {
            error!("Failed to create the global hotkey manager: {}", e);
            return;
        }
    }

    let app = app.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let Some((binding_id, shortcut)) = registrations()
            .lock()
            .unwrap()
            .get(&event.id())
            .map(|r| (r.binding_id.clone(), r.shortcut))
        else {
            return;
        };
        let shortcut_string = shortcut.into_string();
        let is_pressed = event.state() == HotKeyState::Pressed;
        debug!(
            "global-hotkey event: binding={}, shortcut={}, state={:?}",
            binding_id,
            shortcut_string,
            event.state()
        );
        handle_shortcut_event(&app, &binding_id, is_pressed);
    }));
}

fn with_manager<R: Send + 'static>(
    app: &AppHandle,
    f: impl FnOnce(&GlobalHotKeyManager) -> Result<R, String> + Send + 'static,
) -> Result<R, String> {
    app.run_on_main_thread_sync(move || match MANAGER.get() {
        Some(manager) => f(manager),
        None => Err("Global hotkey manager is not available".to_string()),
    })
    .map_err(|e| e.to_string())?
}

pub fn init_shortcuts(app: &AppHandle) {
    for (id, binding) in super::startup_bindings(app) {
        if let Err(e) = register_shortcut(app, binding) {
            error!("Failed to register shortcut {} during init: {}", id, e);
        }
    }
}

/// Validate a shortcut string for the global-hotkey implementation.
/// global-hotkey requires at least one non-modifier key and doesn't support the fn key.
pub fn validate_shortcut(raw: &str) -> Result<(), String> {
    if super::handy_keys::is_mouse_shortcut(raw) {
        return super::handy_keys::validate_shortcut(raw);
    }
    if raw.trim().is_empty() {
        return Err("Shortcut cannot be empty".into());
    }

    let modifiers = [
        "ctrl", "control", "shift", "alt", "option", "meta", "command", "cmd", "super", "win",
        "windows",
    ];

    let parts: Vec<String> = raw.split('+').map(|p| p.trim().to_lowercase()).collect();
    for part in &parts {
        if part == "fn" || part == "function" {
            return Err("The 'fn' key is not supported by global shortcuts".into());
        }
    }

    let has_non_modifier = parts.iter().any(|part| !modifiers.contains(&part.as_str()));

    if has_non_modifier {
        Ok(())
    } else {
        Err("Global shortcuts must include a main key (letter, number, F-key, etc.) in addition to modifiers".into())
    }
}

pub fn register_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    if super::handy_keys::is_mouse_shortcut(&binding.current_binding) {
        return super::handy_keys::register_shortcut(app, binding);
    }
    let current_binding = binding.current_binding;
    let shortcut = current_binding
        .parse::<Shortcut>()
        .map_err(|e| format!("Failed to parse shortcut '{current_binding}': {e}"))?;

    if registrations().lock().unwrap().contains_key(&shortcut.id()) {
        return Err(format!("Shortcut '{current_binding}' is already in use"));
    }

    with_manager(app, move |manager| {
        manager
            .register(shortcut)
            .map_err(|e| format!("Couldn't register shortcut '{current_binding}': {e}"))
    })?;

    registrations().lock().unwrap().insert(
        shortcut.id(),
        Registration {
            binding_id: binding.id,
            shortcut,
        },
    );
    Ok(())
}

pub fn unregister_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    if super::handy_keys::is_mouse_shortcut(&binding.current_binding) {
        return super::handy_keys::unregister_shortcut(app, binding);
    }
    let current_binding = binding.current_binding;
    let shortcut = current_binding.parse::<Shortcut>().map_err(|e| {
        format!("Failed to parse shortcut '{current_binding}' for unregistration: {e}")
    })?;

    registrations().lock().unwrap().remove(&shortcut.id());
    with_manager(app, move |manager| {
        manager
            .unregister(shortcut)
            .map_err(|e| format!("Failed to unregister shortcut '{current_binding}': {e}"))
    })
}

pub fn register_cancel_shortcut(app: &AppHandle) {
    let app_clone = app.clone();
    crate::runtime::spawn(async move {
        if let Some(cancel_binding) = get_settings(&app_clone).bindings.get("cancel").cloned()
            && let Err(e) = register_shortcut(&app_clone, cancel_binding)
        {
            error!("Failed to register cancel shortcut: {}", e);
        }
    });
}

pub fn unregister_cancel_shortcut(app: &AppHandle) {
    let app_clone = app.clone();
    crate::runtime::spawn(async move {
        if let Some(cancel_binding) = get_settings(&app_clone).bindings.get("cancel").cloned() {
            let _ = unregister_shortcut(&app_clone, cancel_binding);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::validate_shortcut;

    #[test]
    fn mouse_bindings_use_handy_keys_validation() {
        assert!(validate_shortcut("fn+MouseRight").is_ok());
        assert_eq!(
            validate_shortcut("MouseLeft"),
            Err("Left and right mouse buttons require a modifier key".into())
        );
    }

    #[test]
    fn keyboard_bindings_keep_hotkey_requirements() {
        assert!(validate_shortcut("ctrl+Space").is_ok());
        assert!(validate_shortcut("ctrl+shift").is_err());
        assert!(validate_shortcut("fn+Space").is_err());
        assert!(validate_shortcut("").is_err());
    }
}
