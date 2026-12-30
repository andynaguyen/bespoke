mod handler;
pub mod handy_keys;
pub mod hotkey_impl;
pub mod keys;

use crate::app_handle::AppHandle;
use log::{debug, error, info, warn};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::settings::APPLE_INTELLIGENCE_DEFAULT_MODEL_ID;
use crate::settings::{
    self, APPLE_INTELLIGENCE_PROVIDER_ID, KeyboardImplementation, LLMPrompt, OverlayPosition,
    OverlayStyle, ShortcutBinding, VadBackend, get_settings,
};
use crate::tray;

pub fn init_shortcuts(app: &AppHandle) {
    let user_settings = settings::load_or_create_app_settings(app);

    match user_settings.keyboard_implementation {
        KeyboardImplementation::Tauri => {
            hotkey_impl::init_shortcuts(app);
        }
        KeyboardImplementation::HandyKeys => {
            if let Err(e) = handy_keys::init_shortcuts(app) {
                error!("Failed to initialize handy-keys shortcuts: {}", e);
                warn!(
                    "Falling back to Tauri global shortcut implementation and saving fallback to settings"
                );

                settings::update(app, |settings| {
                    settings.keyboard_implementation = KeyboardImplementation::Tauri;
                });

                hotkey_impl::init_shortcuts(app);
            }
        }
    }
}

pub fn register_cancel_shortcut(app: &AppHandle) {
    crate::secure_input::register_cancel_fallback(app);

    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => hotkey_impl::register_cancel_shortcut(app),
        KeyboardImplementation::HandyKeys => handy_keys::register_cancel_shortcut(app),
    }
}

pub fn unregister_cancel_shortcut(app: &AppHandle) {
    crate::secure_input::unregister_cancel_fallback(app);

    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => hotkey_impl::unregister_cancel_shortcut(app),
        KeyboardImplementation::HandyKeys => handy_keys::unregister_cancel_shortcut(app),
    }
}

pub fn registers_globally(id: &str) -> bool {
    id != "cancel" && id != crate::annotate::CANCEL_BINDING
}

fn registers_with(id: &str, settings: &settings::AppSettings) -> bool {
    registers_globally(id)
        && (id != "transcribe_with_post_process" || settings.post_process_enabled)
}

pub fn register_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => hotkey_impl::register_shortcut(app, binding),
        KeyboardImplementation::HandyKeys => handy_keys::register_shortcut(app, binding),
    }
}

pub fn unregister_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let settings = get_settings(app);
    match settings.keyboard_implementation {
        KeyboardImplementation::Tauri => hotkey_impl::unregister_shortcut(app, binding),
        KeyboardImplementation::HandyKeys => handy_keys::unregister_shortcut(app, binding),
    }
}

fn register_all(app: &AppHandle, binding: &ShortcutBinding) {
    for slot in binding.slots() {
        let slot_id = slot.id.clone();
        if let Err(e) = register_shortcut(app, slot) {
            debug!("Could not register '{slot_id}': {e}");
        }
    }
}

fn unregister_all(app: &AppHandle, binding: &ShortcutBinding) {
    for slot in binding.slots() {
        let slot_id = slot.id.clone();
        if let Err(e) = unregister_shortcut(app, slot) {
            debug!("Could not unregister '{slot_id}': {e}");
        }
    }
}

pub fn change_binding(app: AppHandle, id: String, binding: String) -> Result<(), String> {
    if binding.trim().is_empty() {
        return Err("Binding cannot be empty".to_string());
    }

    let mut settings = settings::get_settings(&app);

    let Some(binding_to_modify) = settings.bindings.get(&id).cloned() else {
        let error_msg = format!("Binding with id '{}' not found", id);
        warn!("change_binding error: {}", error_msg);
        return Err(error_msg);
    };

    validate_shortcut_for_implementation(&binding, settings.keyboard_implementation)?;
    if shortcut_in_use(
        &settings,
        &id,
        Some(&binding_to_modify.current_binding),
        &binding,
    ) || crate::annotate::clashes_with_cancel(&settings, &id, &binding)
    {
        return Err(format!("Shortcut '{}' is already in use", binding));
    }

    if id == crate::annotate::CANCEL_BINDING {
        if crate::annotate::capture::shortcut_from_binding(&binding).is_none() {
            return Err(
                "Annotate's cancel shortcut must be a key, with or without modifiers".into(),
            );
        }
        let mut b = binding_to_modify;
        b.current_binding = binding;
        settings.bindings.insert(id.clone(), b.clone());
        crate::annotate::sync_shortcuts(&settings);
        settings::update(&app, |settings| {
            settings.bindings.insert(id, b);
        });
        return Ok(());
    }

    if id == "cancel" {
        let mut b = binding_to_modify;
        b.current_binding = binding;
        settings::update(&app, |settings| {
            settings.bindings.insert(id.clone(), b);
        });
        crate::secure_input::reconcile_fallback(&app);
        return Ok(());
    }

    if let Err(e) = unregister_shortcut(&app, binding_to_modify.clone()) {
        let error_msg = format!("Failed to unregister shortcut: {}", e);
        error!("change_binding error: {}", error_msg);
    }

    let mut updated_binding = binding_to_modify.clone();
    updated_binding.current_binding = binding;

    if let Err(e) = register_shortcut(&app, updated_binding.clone()) {
        let error_msg = format!("Failed to register shortcut: {}", e);
        error!("change_binding error: {}", error_msg);
        restore_registration(&app, &binding_to_modify);
        return Err(error_msg);
    }

    settings
        .bindings
        .insert(id.clone(), updated_binding.clone());

    if crate::annotate::is_annotate_binding(&id) {
        crate::annotate::sync_shortcuts(&settings);
    }
    settings::update(&app, |settings| {
        settings.bindings.insert(id.clone(), updated_binding);
    });
    crate::secure_input::reconcile_fallback(&app);

    Ok(())
}

fn shortcut_in_use(
    settings: &settings::AppSettings,
    id: &str,
    replacing: Option<&str>,
    requested: &str,
) -> bool {
    settings
        .bindings
        .iter()
        .filter(|(other_id, _)| can_clash(other_id, requested))
        .any(|(other_id, other)| {
            other
                .keys()
                .filter(|key| !(other_id == id && replacing == Some(*key)))
                .any(|key| same_shortcut(key, requested))
        })
}

fn can_clash(other_id: &str, requested: &str) -> bool {
    registers_globally(other_id) || handy_keys::is_mouse_shortcut(requested)
}

fn same_shortcut(a: &str, b: &str) -> bool {
    match (a.parse::<keys::Hotkey>(), b.parse::<keys::Hotkey>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

/// Adds `binding` to binding `id`'s shortcuts, or with `previous`, puts it in place of that
/// extra shortcut. The first shortcut changes through `change_binding`.
pub fn set_extra_binding(
    app: AppHandle,
    id: String,
    previous: Option<String>,
    binding: String,
) -> Result<(), String> {
    let binding = binding.trim().to_string();
    if binding.is_empty() {
        return Err("Binding cannot be empty".to_string());
    }
    if !settings::allows_extra_bindings(&id) {
        return Err(format!("'{id}' takes one shortcut"));
    }

    let mut settings = settings::get_settings(&app);
    let Some(existing) = settings.bindings.get(&id).cloned() else {
        return Err(format!("Binding with id '{}' not found", id));
    };
    let position = match &previous {
        Some(previous) => Some(
            existing
                .extra_bindings
                .iter()
                .position(|key| key == previous)
                .ok_or_else(|| format!("'{previous}' is not a shortcut of '{id}'"))?,
        ),
        None if existing.keys().count() >= settings::MAX_SHORTCUTS_PER_BINDING => {
            return Err(format!(
                "An action can have at most {} shortcuts",
                settings::MAX_SHORTCUTS_PER_BINDING
            ));
        }
        None => None,
    };
    if previous.as_deref() == Some(binding.as_str()) {
        return Ok(());
    }

    validate_shortcut_for_implementation(&binding, settings.keyboard_implementation)?;
    if shortcut_in_use(&settings, &id, previous.as_deref(), &binding)
        || crate::annotate::clashes_with_cancel(&settings, &id, &binding)
    {
        return Err(format!("Shortcut '{}' is already in use", binding));
    }

    if registers_with(&id, &settings) {
        if let Some(previous) = &previous
            && let Err(e) = unregister_shortcut(&app, existing.slot(previous))
        {
            error!("set_extra_binding: failed to unregister '{previous}': {e}");
        }
        if let Err(e) = register_shortcut(&app, existing.slot(&binding)) {
            let error_msg = format!("Failed to register shortcut: {}", e);
            error!("set_extra_binding error: {}", error_msg);
            if let Some(previous) = &previous {
                restore_registration(&app, &existing.slot(previous));
            }
            return Err(error_msg);
        }
    }

    let mut updated = existing;
    match position {
        Some(position) => updated.extra_bindings[position] = binding,
        None => updated.extra_bindings.push(binding),
    }
    settings.bindings.insert(id.clone(), updated.clone());
    if crate::annotate::is_annotate_binding(&id) {
        crate::annotate::sync_shortcuts(&settings);
    }
    settings::update(&app, |settings| {
        settings.bindings.insert(id, updated);
    });
    crate::secure_input::reconcile_fallback(&app);

    Ok(())
}

/// Removes shortcut `binding` from binding `id`. Removing the first shortcut moves the next one
/// into its place. A binding keeps at least one shortcut, so removing its only one fails.
pub fn remove_shortcut(app: AppHandle, id: String, binding: String) -> Result<(), String> {
    let settings = settings::get_settings(&app);
    let Some(existing) = settings.bindings.get(&id).cloned() else {
        return Err(format!("Binding with id '{}' not found", id));
    };
    if !existing.keys().any(|key| key == binding) {
        return Ok(());
    }
    let Some(updated) = existing.without(&binding) else {
        return Err("An action needs at least one shortcut".to_string());
    };

    if registers_with(&id, &settings)
        && let Err(e) = replace_registrations(&app, &existing, &updated)
    {
        error!("remove_shortcut error: {e}");
        return Err(e);
    }

    let settings = settings::update(&app, |settings| {
        settings.bindings.insert(id.clone(), updated);
        settings.clone()
    });
    if crate::annotate::is_annotate_binding(&id) {
        crate::annotate::sync_shortcuts(&settings);
    }
    crate::secure_input::reconcile_fallback(&app);

    Ok(())
}

fn replace_registrations(
    app: &AppHandle,
    before: &ShortcutBinding,
    after: &ShortcutBinding,
) -> Result<(), String> {
    let same = |a: &ShortcutBinding, b: &ShortcutBinding| {
        a.id == b.id && a.current_binding == b.current_binding
    };
    let (before, after) = (before.slots(), after.slots());
    let stale: Vec<_> = before
        .iter()
        .filter(|old| !after.iter().any(|new| same(old, new)))
        .collect();
    let fresh: Vec<_> = after
        .iter()
        .filter(|new| !before.iter().any(|old| same(old, new)))
        .collect();

    for slot in &stale {
        if let Err(e) = unregister_shortcut(app, (*slot).clone()) {
            error!("Failed to unregister '{}': {e}", slot.id);
        }
    }
    for (registered, slot) in fresh.iter().enumerate() {
        if let Err(e) = register_shortcut(app, (*slot).clone()) {
            for slot in &fresh[..registered] {
                let _ = unregister_shortcut(app, (*slot).clone());
            }
            for slot in &stale {
                restore_registration(app, slot);
            }
            return Err(format!("Failed to register shortcut: {e}"));
        }
    }
    Ok(())
}

fn restore_registration(app: &AppHandle, binding: &ShortcutBinding) {
    if let Err(e) = register_shortcut(app, binding.clone()) {
        error!(
            "Failed to restore previous binding '{}' ({}): {}",
            binding.id, binding.current_binding, e
        );
    }
}

pub fn reset_binding(app: AppHandle, id: String) -> Result<(), String> {
    let binding = settings::get_stored_binding(&settings::get_settings(&app), &id)?;
    change_binding(app, id, binding.default_binding)
}

fn startup_bindings(app: &AppHandle) -> Vec<(String, ShortcutBinding)> {
    let user_settings = settings::load_or_create_app_settings(app);
    settings::get_default_settings()
        .bindings
        .into_iter()
        .filter(|(id, _)| registers_with(id, &user_settings))
        .flat_map(|(id, default_binding)| {
            user_settings
                .bindings
                .get(&id)
                .cloned()
                .unwrap_or(default_binding)
                .slots()
        })
        .map(|slot| (slot.id.clone(), slot))
        .collect()
}

pub fn suspend_all_shortcuts(app: &AppHandle) {
    crate::annotate::capture::pause_shortcuts(true);
    for (id, binding) in settings::get_bindings(app) {
        if registers_globally(&id) {
            unregister_all(app, &binding);
        }
    }
}

pub fn resume_all_shortcuts(app: &AppHandle) {
    crate::annotate::capture::pause_shortcuts(false);
    let settings = get_settings(app);
    for (id, binding) in &settings.bindings {
        if registers_with(id, &settings) {
            register_all(app, binding);
        }
    }
}

pub fn change_keyboard_implementation_setting(
    app: AppHandle,
    new_impl: KeyboardImplementation,
) -> Result<Vec<String>, String> {
    let current_settings = settings::get_settings(&app);
    let current_impl = current_settings.keyboard_implementation;

    if current_impl == new_impl {
        return Ok(Vec::new());
    }

    info!(
        "Switching keyboard implementation from {:?} to {:?}",
        current_impl, new_impl
    );

    unregister_all_shortcuts(&app, current_impl);

    settings::update(&app, |settings| settings.keyboard_implementation = new_impl);

    if new_impl == KeyboardImplementation::Tauri {
        crate::secure_input::reconcile_fallback(&app);
    }

    if new_impl == KeyboardImplementation::HandyKeys && initialize_handy_keys_with_rollback(&app)? {
        crate::secure_input::reconcile_fallback(&app);
        return Ok(Vec::new());
    }

    let reset_bindings = register_all_shortcuts_for_implementation(&app, new_impl);
    crate::secure_input::reconcile_fallback(&app);

    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "keyboard_implementation",
            "value": new_impl,
            "reset_bindings": reset_bindings
        }),
    );

    info!("Keyboard implementation switched to {:?}", new_impl);

    Ok(reset_bindings)
}

fn validate_shortcut_for_implementation(
    raw: &str,
    implementation: KeyboardImplementation,
) -> Result<(), String> {
    match implementation {
        KeyboardImplementation::Tauri => hotkey_impl::validate_shortcut(raw),
        KeyboardImplementation::HandyKeys => handy_keys::validate_shortcut(raw),
    }
}

fn unregister_all_shortcuts(app: &AppHandle, implementation: KeyboardImplementation) {
    let bindings = settings::get_bindings(app);

    for (id, binding) in bindings {
        if !registers_globally(&id) {
            continue;
        }

        for slot in binding.slots() {
            let slot_id = slot.id.clone();
            let result = match implementation {
                KeyboardImplementation::Tauri => hotkey_impl::unregister_shortcut(app, slot),
                KeyboardImplementation::HandyKeys => handy_keys::unregister_shortcut(app, slot),
            };

            if let Err(e) = result {
                warn!("Failed to unregister shortcut '{slot_id}' during switch: {e}");
            }
        }
    }
}

fn register_all_shortcuts_for_implementation(
    app: &AppHandle,
    implementation: KeyboardImplementation,
) -> Vec<String> {
    let mut reset_bindings = Vec::new();
    let default_bindings = settings::get_default_settings().bindings;
    let mut current_settings = settings::get_settings(app);

    for (id, default_binding) in &default_bindings {
        if !registers_with(id, &current_settings) {
            continue;
        }

        let mut binding = current_settings
            .bindings
            .get(id)
            .cloned()
            .unwrap_or_else(|| default_binding.clone());

        if let Err(e) =
            validate_shortcut_for_implementation(&binding.current_binding, implementation)
        {
            info!(
                "Shortcut '{}' ({}) is invalid for {:?}: {}. Resetting to default.",
                id, binding.current_binding, implementation, e
            );

            binding.current_binding = default_binding.current_binding.clone();
            current_settings
                .bindings
                .insert(id.clone(), binding.clone());
            reset_bindings.push(id.clone());
        }

        let extras = binding.extra_bindings.len();
        binding.extra_bindings.retain(|key| {
            let valid = validate_shortcut_for_implementation(key, implementation).is_ok()
                && !same_shortcut(key, &binding.current_binding);
            if !valid {
                info!("Extra shortcut '{key}' of '{id}' is invalid for {implementation:?}. Removing it.");
            }
            valid
        });
        if binding.extra_bindings.len() != extras {
            current_settings
                .bindings
                .insert(id.clone(), binding.clone());
            if !reset_bindings.contains(id) {
                reset_bindings.push(id.clone());
            }
        }

        for slot in binding.slots() {
            let slot_id = slot.id.clone();
            let result = match implementation {
                KeyboardImplementation::Tauri => hotkey_impl::register_shortcut(app, slot),
                KeyboardImplementation::HandyKeys => handy_keys::register_shortcut(app, slot),
            };

            if let Err(e) = result {
                error!("Failed to register shortcut '{slot_id}' for {implementation:?}: {e}");
            }
        }
    }

    if !reset_bindings.is_empty() {
        settings::update(app, |settings| {
            for id in &reset_bindings {
                if let Some(binding) = current_settings.bindings.remove(id) {
                    settings.bindings.insert(id.clone(), binding);
                }
            }
        });
    }

    reset_bindings
}

fn initialize_handy_keys_with_rollback(app: &AppHandle) -> Result<bool, String> {
    if app.try_state::<handy_keys::HandyKeysState>().is_some() {
        return Ok(false);
    }

    if let Err(e) = handy_keys::init_shortcuts(app) {
        error!("Failed to initialize HandyKeys: {}", e);
        settings::update(app, |settings| {
            settings.keyboard_implementation = KeyboardImplementation::Tauri;
        });
        crate::secure_input::reconcile_fallback(app);
        hotkey_impl::init_shortcuts(app);
        return Err(format!(
            "Failed to initialize HandyKeys: {}. Reverted to Tauri.",
            e
        ));
    }

    Ok(true)
}

pub fn change_overlay_position_setting(
    app: AppHandle,
    position: OverlayPosition,
) -> Result<(), String> {
    settings::update(&app, |settings| settings.overlay_position = position);

    crate::utils::update_overlay_position(&app);

    Ok(())
}

pub fn change_overlay_style_setting(app: AppHandle, style: OverlayStyle) -> Result<(), String> {
    settings::update(&app, |settings| settings.overlay_style = style);

    crate::overlay::update_overlay_enabled_cache(style != OverlayStyle::None);

    crate::utils::update_overlay_position(&app);

    Ok(())
}

pub fn change_debug_mode_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    settings::update(&app, |settings| settings.debug_mode = enabled);

    crate::LOG_STREAMING.store(enabled, std::sync::atomic::Ordering::Relaxed);

    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "debug_mode",
            "value": enabled
        }),
    );

    Ok(())
}

pub fn change_autostart_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    settings::update(&app, |settings| settings.autostart_enabled = enabled);

    crate::autostart::apply_autostart(enabled);

    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "autostart_enabled",
            "value": enabled
        }),
    );

    Ok(())
}

pub fn normalize_keyword(raw: &str) -> Option<String> {
    let words: Vec<&str> = raw.split_whitespace().collect();
    let valid = !words.is_empty()
        && words
            .iter()
            .all(|word| word.chars().any(char::is_alphanumeric));
    valid.then(|| words.join(" "))
}

pub fn change_post_process_enabled_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let binding = settings::update(&app, |settings| {
        settings.post_process_enabled = enabled;
        settings
            .bindings
            .get("transcribe_with_post_process")
            .cloned()
    });

    if let Some(binding) = binding {
        if enabled {
            register_all(&app, &binding);
        } else {
            unregister_all(&app, &binding);
        }
    }

    crate::secure_input::reconcile_fallback(&app);
    Ok(())
}

pub fn change_post_process_base_url_setting(
    app: AppHandle,
    provider_id: String,
    base_url: String,
) -> Result<(), String> {
    settings::update(&app, |settings| {
        let label = settings
            .post_process_provider(&provider_id)
            .map(|provider| provider.label.clone())
            .ok_or_else(|| format!("Provider '{}' not found", provider_id))?;

        let provider = settings
            .post_process_provider_mut(&provider_id)
            .expect("Provider looked up above must exist");

        if provider.id != "custom" {
            return Err(format!(
                "Provider '{}' does not allow editing the base URL",
                label
            ));
        }

        provider.base_url = base_url;
        Ok(())
    })
}

fn validate_provider_exists(
    settings: &settings::AppSettings,
    provider_id: &str,
) -> Result<(), String> {
    if !settings
        .post_process_providers
        .iter()
        .any(|provider| provider.id == provider_id)
    {
        return Err(format!("Provider '{}' not found", provider_id));
    }
    Ok(())
}

pub fn change_post_process_api_key_setting(
    app: AppHandle,
    provider_id: String,
    api_key: String,
) -> Result<(), String> {
    settings::update(&app, |settings| {
        validate_provider_exists(settings, &provider_id)?;
        settings.post_process_api_keys.insert(provider_id, api_key);
        Ok(())
    })
}

pub fn change_post_process_model_setting(
    app: AppHandle,
    provider_id: String,
    model: String,
) -> Result<(), String> {
    settings::update(&app, |settings| {
        validate_provider_exists(settings, &provider_id)?;
        settings.post_process_models.insert(provider_id, model);
        Ok(())
    })
}

pub fn set_post_process_provider(app: AppHandle, provider_id: String) -> Result<(), String> {
    settings::update(&app, |settings| {
        validate_provider_exists(settings, &provider_id)?;
        settings.post_process_provider_id = provider_id;
        Ok(())
    })
}

pub fn add_post_process_prompt(
    app: AppHandle,
    name: String,
    prompt: String,
) -> Result<LLMPrompt, String> {
    let id = format!("prompt_{}", chrono::Utc::now().timestamp_millis());

    let new_prompt = LLMPrompt {
        id: id.clone(),
        name,
        prompt,
    };

    settings::update(&app, |settings| {
        settings.post_process_prompts.push(new_prompt.clone());
    });

    Ok(new_prompt)
}

pub fn update_post_process_prompt(
    app: AppHandle,
    id: String,
    name: String,
    prompt: String,
) -> Result<(), String> {
    settings::update(&app, |settings| {
        let existing_prompt = settings
            .post_process_prompts
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("Prompt with id '{}' not found", id))?;
        existing_prompt.name = name;
        existing_prompt.prompt = prompt;
        Ok(())
    })
}

pub fn delete_post_process_prompt(app: AppHandle, id: String) -> Result<(), String> {
    settings::update(&app, |settings| {
        if settings.post_process_prompts.len() <= 1 {
            return Err("Cannot delete the last prompt".to_string());
        }

        let original_len = settings.post_process_prompts.len();
        settings.post_process_prompts.retain(|p| p.id != id);

        if settings.post_process_prompts.len() == original_len {
            return Err(format!("Prompt with id '{}' not found", id));
        }

        if settings.post_process_selected_prompt_id.as_ref() == Some(&id) {
            settings.post_process_selected_prompt_id =
                settings.post_process_prompts.first().map(|p| p.id.clone());
        }

        Ok(())
    })
}

pub async fn fetch_post_process_models(
    app: AppHandle,
    provider_id: String,
) -> Result<Vec<String>, String> {
    let settings = settings::get_settings(&app);

    let provider = settings
        .post_process_providers
        .iter()
        .find(|p| p.id == provider_id)
        .ok_or_else(|| format!("Provider '{}' not found", provider_id))?;

    if provider.id == APPLE_INTELLIGENCE_PROVIDER_ID {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            return Ok(vec![APPLE_INTELLIGENCE_DEFAULT_MODEL_ID.to_string()]);
        }

        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            return Err("Apple Intelligence is only available on Apple silicon Macs running macOS 15 or later.".to_string());
        }
    }

    let api_key = settings
        .post_process_api_keys
        .get(&provider_id)
        .cloned()
        .unwrap_or_default();

    if api_key.trim().is_empty() && provider.id != "custom" {
        return Err(format!(
            "API key is required for {}. Please add an API key to list available models.",
            provider.label
        ));
    }

    crate::llm_client::fetch_models(provider, api_key).await
}

pub fn set_post_process_selected_prompt(app: AppHandle, id: String) -> Result<(), String> {
    settings::update(&app, |settings| {
        if !settings.post_process_prompts.iter().any(|p| p.id == id) {
            return Err(format!("Prompt with id '{}' not found", id));
        }

        settings.post_process_selected_prompt_id = Some(id);
        Ok(())
    })
}

pub async fn change_vad_backend_setting(app: AppHandle, backend: VadBackend) -> Result<(), String> {
    if settings::get_settings(&app).vad_backend == backend {
        return Ok(());
    }

    let manager = app
        .state::<std::sync::Arc<crate::managers::audio::AudioRecordingManager>>()
        .inner()
        .clone();
    tokio::task::spawn_blocking(move || manager.update_vad_backend(backend))
        .await
        .map_err(|e| format!("audio task join failed: {e}"))?
        .map_err(|e| format!("Failed to update VAD backend: {e}"))?;

    settings::update(&app, |settings| settings.vad_backend = backend);
    Ok(())
}

pub fn change_app_language_setting(app: AppHandle, language: String) -> Result<(), String> {
    settings::update(&app, |settings| settings.app_language = language.clone());

    tray::sync_tray(&app);

    Ok(())
}

pub fn change_show_tray_icon_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    settings::update(&app, |settings| settings.show_tray_icon = enabled);

    tray::set_tray_visibility(&app, enabled);

    Ok(())
}

pub async fn gpu_devices() -> &'static [crate::managers::transcription::GpuDeviceOption] {
    crate::runtime::spawn_blocking(crate::managers::transcription::gpu_devices)
        .await
        .expect("gpu_devices panicked")
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_extra_shortcut_cannot_reuse_any_shortcut_of_a_listening_binding() {
        use super::shortcut_in_use;
        let mut settings = crate::settings::get_default_settings();
        if let Some(transcribe) = settings.bindings.get_mut("transcribe") {
            transcribe.extra_bindings.push("f13".into());
        }

        assert!(shortcut_in_use(&settings, "annotate", None, "f13"));
        assert!(shortcut_in_use(&settings, "annotate", None, "option+space"));
        assert!(shortcut_in_use(&settings, "transcribe", None, "f13"));
        assert!(shortcut_in_use(
            &settings,
            "transcribe",
            None,
            "option+space"
        ));
        assert!(!shortcut_in_use(
            &settings,
            "transcribe",
            Some("f13"),
            "f13"
        ));
        assert!(!shortcut_in_use(&settings, "transcribe", None, "f14"));
    }

    #[test]
    fn the_cancel_shortcuts_only_block_mouse_shortcuts() {
        use super::shortcut_in_use;
        let mut settings = crate::settings::get_default_settings();
        if let Some(cancel) = settings.bindings.get_mut("cancel") {
            cancel.current_binding = "mousemiddle".into();
        }

        assert!(!shortcut_in_use(&settings, "transcribe", None, "escape"));
        assert!(shortcut_in_use(
            &settings,
            "transcribe",
            None,
            "mousemiddle"
        ));
    }

    #[test]
    fn keyword_needs_a_letter_or_digit_per_word() {
        use super::normalize_keyword;
        assert_eq!(
            normalize_keyword("scrub  that ").as_deref(),
            Some("scrub that")
        );
        assert_eq!(normalize_keyword("go 2").as_deref(), Some("go 2"));
        assert_eq!(normalize_keyword("   "), None);
        assert_eq!(normalize_keyword("scrub !!"), None);
    }

    use super::keys::Hotkey;
    use global_hotkey::hotkey::HotKey as Shortcut;

    #[test]
    fn compound_shortcut_keys_parse_on_both_backends() {
        for key in [
            "scrolllock",
            "capslock",
            "numlock",
            "pageup",
            "pagedown",
            "printscreen",
        ] {
            assert!(
                key.parse::<Shortcut>().is_ok(),
                "global-hotkey rejected {key}"
            );
            assert!(key.parse::<Hotkey>().is_ok(), "HandyKeys rejected {key}");
        }
    }
}
