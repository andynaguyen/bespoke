pub mod audio;
pub mod history;
pub mod models;

use crate::app_handle::AppHandle;
use crate::settings::{self, LogLevel};

pub fn get_app_dir_path(app: AppHandle) -> Result<String, String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    Ok(app_data_dir.to_string_lossy().to_string())
}

pub fn get_log_dir_path(app: AppHandle) -> Result<String, String> {
    let log_dir = app
        .path()
        .app_log_dir()
        .map_err(|e| format!("Failed to get log directory: {}", e))?;

    Ok(log_dir.to_string_lossy().to_string())
}

pub fn set_log_level(app: AppHandle, level: LogLevel) -> Result<(), String> {
    let level_filter: log::LevelFilter = level.into();
    crate::FILE_LOG_LEVEL.store(level_filter as u8, std::sync::atomic::Ordering::Relaxed);

    settings::update(&app, |settings| settings.log_level = level);

    Ok(())
}

pub fn open_recordings_folder(app: AppHandle) -> Result<(), String> {
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to get app data directory: {}", e))?;

    let recordings_dir = app_data_dir.join("recordings");

    let path = recordings_dir.to_string_lossy().as_ref().to_string();
    open::that_detached(path).map_err(|e| format!("Failed to open recordings folder: {}", e))?;

    Ok(())
}

pub fn check_apple_intelligence_available() -> bool {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        crate::apple_intelligence::check_apple_intelligence_availability()
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        false
    }
}

pub fn initialize_enigo(app: AppHandle) -> Result<(), String> {
    use crate::input::EnigoState;

    if app.try_state::<EnigoState>().is_some() {
        log::debug!("Enigo already initialized");
        return Ok(());
    }

    app.manage(EnigoState::new()?);
    log::info!("Enigo initialized successfully after permission grant");
    Ok(())
}

pub struct ShortcutsInitialized;

pub fn initialize_shortcuts(app: AppHandle) {
    if app.try_state::<ShortcutsInitialized>().is_some() {
        log::debug!("Shortcuts already initialized");
        return;
    }

    crate::shortcut::init_shortcuts(&app);

    app.manage(ShortcutsInitialized);
    crate::secure_input::reconcile_fallback(&app);

    log::info!("Shortcuts initialized successfully");
}

/// Sets up pasting and the global shortcuts on a thread of their own. Each does nothing when it's
/// already set up.
pub fn initialize_input() {
    let app = AppHandle::global().clone();
    std::thread::spawn(move || {
        if let Err(e) = initialize_enigo(app.clone()) {
            log::warn!("Failed to initialize: {e}");
        }
        initialize_shortcuts(app);
    });
}
