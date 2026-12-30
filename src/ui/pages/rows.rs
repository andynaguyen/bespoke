use gpui::{AnyElement, App, FontWeight, SharedString, div, prelude::*, rems};

use crate::app_handle::AppHandle;
use crate::audio_feedback::{SoundType, play_test_sound};
use crate::i18n::{t, t_with};
use crate::settings::{
    AppSettings, AutoSubmitKey, ClipboardHandling, KeyboardImplementation, LogLevel,
    OverlayPosition, OverlayStyle, PasteMethod, RecordingRetentionPeriod, ShortcutActivation,
    SoundTheme, Theme, VadBackend,
};
use crate::shortcut;
use crate::ui::components::{
    Button, ButtonSize, ButtonVariant, Dropdown, DropdownOption, RowDirection, SettingContainer,
    Slider, ToggleSwitchRow, Typography, icon, reset_button,
};
use crate::ui::stores::SettingsStore;
use crate::ui::theme::palette;

pub fn set(
    cx: &mut App,
    key: &'static str,
    apply: impl FnOnce(&mut AppSettings) + 'static,
    command: impl FnOnce(AppHandle) -> Result<(), String> + Send + 'static,
) {
    SettingsStore::global(cx).update(cx, |store, cx| store.update(key, apply, command, cx));
}

/// Changes a setting that needs no other work, in the UI's copy and on disk.
pub fn save(
    cx: &mut App,
    key: &'static str,
    change: impl FnOnce(&mut AppSettings) + Clone + Send + 'static,
) {
    let stored = change.clone();
    set(cx, key, change, move |app| {
        crate::settings::update(&app, stored);
        Ok(())
    });
}

fn store(cx: &App) -> &SettingsStore {
    SettingsStore::global(cx).read(cx)
}

pub fn toggle(
    key: &'static str,
    title: &str,
    description: &str,
    value: bool,
    cx: &App,
    on_change: impl Fn(bool, &mut App) + 'static,
) -> AnyElement {
    ToggleSwitchRow::new(SharedString::from(key), t(title), t(description), value)
        .updating(store(cx).is_updating(key))
        .on_change(move |value, _, cx| on_change(value, cx))
        .into_any_element()
}

pub fn dropdown(
    key: &'static str,
    title: &str,
    description: &str,
    options: Vec<DropdownOption>,
    selected: impl Into<SharedString>,
    cx: &App,
    on_select: impl Fn(&SharedString, &mut App) + 'static,
) -> AnyElement {
    SettingContainer::new(t(title))
        .description(t(description))
        .child(
            Dropdown::new(SharedString::from(key), options)
                .selected(Some(selected.into()))
                .disabled(store(cx).is_updating(key))
                .on_select(move |value, _, cx| on_select(value, cx)),
        )
        .into_any_element()
}

/// A dropdown that sets an enum, from each value and its label. List every variant, because one
/// left out shows as unselected.
fn choice<T: Copy + PartialEq + 'static>(
    key: &'static str,
    title: &str,
    description: &str,
    choices: impl IntoIterator<Item = (T, SharedString)>,
    current: T,
    cx: &App,
    on_select: impl Fn(T, &mut App) + 'static,
) -> AnyElement {
    let (values, labels): (Vec<T>, Vec<SharedString>) = choices.into_iter().unzip();
    let selected = values.iter().position(|value| *value == current);
    let options = labels
        .into_iter()
        .enumerate()
        .map(|(index, label)| DropdownOption::new(index.to_string(), label))
        .collect();
    dropdown(
        key,
        title,
        description,
        options,
        selected.map(|index| index.to_string()).unwrap_or_default(),
        cx,
        move |index, cx| {
            let index = index.parse::<usize>().ok();
            if let Some(value) = index.and_then(|index| values.get(index)) {
                on_select(*value, cx);
            }
        },
    )
}

pub fn shortcut_activation(s: &AppSettings, cx: &App) -> AnyElement {
    activation_row(
        "shortcut_activation",
        "settings.general.shortcutActivation",
        s.shortcut_activation,
        cx,
        |activation, cx| {
            save(cx, "shortcut_activation", move |s| {
                s.shortcut_activation = activation
            });
        },
    )
}

pub fn annotate_shortcut_activation(s: &AppSettings, cx: &App) -> AnyElement {
    activation_row(
        "annotate_shortcut_activation",
        "annotate.shortcutActivation",
        s.annotate_shortcut_activation,
        cx,
        |activation, cx| {
            save(cx, "annotate_shortcut_activation", move |s| {
                s.annotate_shortcut_activation = activation
            });
        },
    )
}

pub fn annotate_prepare_videos(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "annotate_prepare_videos",
        "annotate.prepareVideos.title",
        "annotate.prepareVideos.description",
        s.annotate_prepare_videos,
        cx,
        |enabled, cx| {
            save(cx, "annotate_prepare_videos", move |s| {
                s.annotate_prepare_videos = enabled
            });
        },
    )
}

fn activation_row(
    key: &'static str,
    prefix: &str,
    selected: ShortcutActivation,
    cx: &App,
    on_select: impl Fn(ShortcutActivation, &mut App) + 'static,
) -> AnyElement {
    let option = |value: &str, label: &str| {
        DropdownOption::new(
            value.to_string(),
            t(&format!(
                "settings.general.shortcutActivation.options.{label}"
            )),
        )
        .description(t(&format!("{prefix}.descriptions.{value}")))
    };
    let selected = match selected {
        ShortcutActivation::HoldOrToggle => "hold_or_toggle",
        ShortcutActivation::PushToTalk => "push_to_talk",
        ShortcutActivation::Toggle => "toggle",
    };
    SettingContainer::new(t(&format!("{prefix}.title")))
        .description(t(&format!("{prefix}.description")))
        .child(
            Dropdown::new(
                key,
                vec![
                    option("hold_or_toggle", "holdOrToggle"),
                    option("push_to_talk", "pushToTalk"),
                    option("toggle", "toggle"),
                ],
            )
            .selected(Some(selected))
            .menu_end_aligned(rems(20.))
            .disabled(store(cx).is_updating(key))
            .on_select(move |value, _, cx| {
                let activation = match value.as_ref() {
                    "push_to_talk" => ShortcutActivation::PushToTalk,
                    "toggle" => ShortcutActivation::Toggle,
                    _ => ShortcutActivation::HoldOrToggle,
                };
                on_select(activation, cx);
            }),
        )
        .into_any_element()
}

fn device_options(devices: &[String]) -> Vec<DropdownOption> {
    devices
        .iter()
        .map(|name| {
            let label = if name == "Default" {
                t("settings.sound.defaultDevice")
            } else {
                name.clone().into()
            };
            DropdownOption::new(name.clone(), label)
        })
        .collect()
}

fn device_selected(value: &Option<String>) -> SharedString {
    match value.as_deref() {
        None | Some("default") | Some("Default") => "Default".into(),
        Some(name) => name.to_string().into(),
    }
}

pub fn output_device(s: &AppSettings, disabled: bool, cx: &App) -> AnyElement {
    let store = store(cx);
    device_row(
        DeviceRow {
            id: "selected_output_device",
            reset_id: "reset-output",
            title: "settings.sound.outputDevice.title",
            description: "settings.sound.outputDevice.description",
            loading: "settings.sound.outputDevice.loading",
            placeholder: "settings.sound.outputDevice.placeholder",
            devices: &store.output_devices,
            selected: &s.selected_output_device,
            disabled,
            refresh: SettingsStore::refresh_output_devices,
        },
        |name, cx| {
            let stored = (name != "Default").then_some(name);
            save(cx, "selected_output_device", move |s| {
                s.selected_output_device = stored
            });
        },
        cx,
    )
}

pub fn clamshell_microphone(s: &AppSettings, cx: &App) -> AnyElement {
    let store = store(cx);
    device_row(
        DeviceRow {
            id: "clamshell_microphone",
            reset_id: "reset-clamshell",
            title: "settings.debug.clamshellMicrophone.title",
            description: "settings.debug.clamshellMicrophone.description",
            loading: "common.loading",
            placeholder: "settings.sound.microphone.placeholder",
            devices: &store.audio_devices,
            selected: &s.clamshell_microphone,
            disabled: false,
            refresh: SettingsStore::refresh_audio_devices,
        },
        |name, cx| {
            let stored = (name != "Default").then_some(name);
            save(cx, "clamshell_microphone", move |s| {
                s.clamshell_microphone = stored
            });
        },
        cx,
    )
}

struct DeviceRow<'a> {
    id: &'static str,
    reset_id: &'static str,
    title: &'static str,
    description: &'static str,
    loading: &'static str,
    placeholder: &'static str,
    devices: &'a [String],
    selected: &'a Option<String>,
    disabled: bool,
    refresh: fn(&mut SettingsStore, &mut gpui::Context<SettingsStore>),
}

fn device_row(
    row: DeviceRow,
    select: impl Fn(String, &mut App) + Clone + 'static,
    cx: &App,
) -> AnyElement {
    let loading = row.devices.is_empty();
    let blocked = row.disabled || store(cx).is_updating(row.id) || loading;
    let refresh = row.refresh;
    let reset = select.clone();
    SettingContainer::new(t(row.title))
        .description(t(row.description))
        .disabled(row.disabled)
        .child(
            div()
                .flex()
                .row_dir()
                .items_center()
                .gap_1()
                .child(
                    Dropdown::new(row.id, device_options(row.devices))
                        .selected(Some(device_selected(row.selected)))
                        .placeholder(t(if loading {
                            row.loading
                        } else {
                            row.placeholder
                        }))
                        .disabled(blocked)
                        .on_open(move |_, cx| SettingsStore::global(cx).update(cx, refresh))
                        .on_select(move |name, _, cx| select(name.to_string(), cx)),
                )
                .child(reset_button(
                    row.reset_id,
                    blocked,
                    move |_, _, cx| reset("Default".into(), cx),
                    cx,
                )),
        )
        .into_any_element()
}

pub fn recording_output_volume(s: &AppSettings) -> AnyElement {
    Slider::new(
        "recording_output_volume",
        t("settings.sound.recordingOutputVolume.title"),
        t("settings.sound.recordingOutputVolume.description"),
        s.recording_output_volume,
        0.0..=1.0,
    )
    .format(|v| format!("{}%", (v * 100.).round() as i64))
    .on_change(|v, _, cx| {
        save(cx, "recording_output_volume", move |s| {
            s.recording_output_volume = v
        })
    })
    .into_any_element()
}

pub fn translate_to_english(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "translate_to_english",
        "settings.advanced.translateToEnglish.label",
        "settings.advanced.translateToEnglish.description",
        s.translate_to_english,
        cx,
        |v, cx| {
            save(cx, "translate_to_english", move |s| {
                s.translate_to_english = v
            })
        },
    )
}

pub fn vad_enabled(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "vad_enabled",
        "settings.advanced.voiceActivityDetection.title",
        "settings.advanced.voiceActivityDetection.description",
        s.vad_enabled,
        cx,
        |v, cx| save(cx, "vad_enabled", move |s| s.vad_enabled = v),
    )
}

pub fn audio_feedback(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "audio_feedback",
        "settings.sound.audioFeedback.label",
        "settings.sound.audioFeedback.description",
        s.audio_feedback,
        cx,
        |v, cx| save(cx, "audio_feedback", move |s| s.audio_feedback = v),
    )
}

pub fn volume(s: &AppSettings, disabled: bool) -> AnyElement {
    Slider::new(
        "audio_feedback_volume",
        t("settings.sound.volume.title"),
        t("settings.sound.volume.description"),
        s.audio_feedback_volume,
        0.0..=1.0,
    )
    .disabled(disabled)
    .format(|v| format!("{}%", (v * 100.).round() as i64))
    .on_change(|v, _, cx| {
        save(cx, "audio_feedback_volume", move |s| {
            s.audio_feedback_volume = v
        })
    })
    .into_any_element()
}

pub fn filler_word_removal(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "filler_word_removal_enabled",
        "settings.advanced.fillerWordRemoval.title",
        "settings.advanced.fillerWordRemoval.description",
        s.filler_word_removal_enabled,
        cx,
        |v, cx| {
            save(cx, "filler_word_removal_enabled", move |s| {
                s.filler_word_removal_enabled = v
            })
        },
    )
}

pub fn append_trailing_space(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "append_trailing_space",
        "settings.debug.appendTrailingSpace.label",
        "settings.debug.appendTrailingSpace.description",
        s.append_trailing_space,
        cx,
        |v, cx| {
            save(cx, "append_trailing_space", move |s| {
                s.append_trailing_space = v
            })
        },
    )
}

fn paste_method_value(method: PasteMethod) -> &'static str {
    match method {
        PasteMethod::CtrlV => "ctrl_v",
        PasteMethod::Direct => "direct",
        PasteMethod::None => "none",
    }
}

fn paste_method_options(current: PasteMethod) -> Vec<DropdownOption> {
    let mut options = vec![DropdownOption::new(
        "ctrl_v",
        t_with(
            "settings.advanced.pasteMethod.options.clipboard",
            &[("modifier", &"Cmd")],
        ),
    )];
    if current == PasteMethod::Direct {
        options.push(
            DropdownOption::new("direct", t("settings.advanced.pasteMethod.options.direct"))
                .disabled(true),
        );
    }
    options.push(DropdownOption::new(
        "none",
        t("settings.advanced.pasteMethod.options.none"),
    ));
    options
}

pub fn paste_method(s: &AppSettings, cx: &App) -> AnyElement {
    dropdown(
        "paste_method",
        "settings.advanced.pasteMethod.title",
        "settings.advanced.pasteMethod.description",
        paste_method_options(s.paste_method),
        paste_method_value(s.paste_method),
        cx,
        |value, cx| {
            let method = match value.as_ref() {
                "direct" => PasteMethod::Direct,
                "none" => PasteMethod::None,
                _ => PasteMethod::CtrlV,
            };
            save(cx, "paste_method", move |s| s.paste_method = method);
        },
    )
}

pub fn clipboard_handling(s: &AppSettings, cx: &App) -> AnyElement {
    choice(
        "clipboard_handling",
        "settings.advanced.clipboardHandling.title",
        "settings.advanced.clipboardHandling.description",
        [
            (
                ClipboardHandling::DontModify,
                t("settings.advanced.clipboardHandling.options.dontModify"),
            ),
            (
                ClipboardHandling::CopyToClipboard,
                t("settings.advanced.clipboardHandling.options.copyToClipboard"),
            ),
        ],
        s.clipboard_handling,
        cx,
        |handling, cx| {
            save(cx, "clipboard_handling", move |s| {
                s.clipboard_handling = handling
            })
        },
    )
}

fn submit_key_value(key: AutoSubmitKey) -> &'static str {
    match key {
        AutoSubmitKey::Enter => "enter",
        AutoSubmitKey::CtrlEnter => "ctrl_enter",
        AutoSubmitKey::CmdEnter => "cmd_enter",
    }
}

fn parse_submit_key(value: &str) -> AutoSubmitKey {
    match value {
        "ctrl_enter" => AutoSubmitKey::CtrlEnter,
        "cmd_enter" => AutoSubmitKey::CmdEnter,
        _ => AutoSubmitKey::Enter,
    }
}

fn submit_key_options() -> Vec<DropdownOption> {
    vec![
        DropdownOption::new("enter", t("settings.advanced.autoSubmit.options.enter")),
        DropdownOption::new(
            "ctrl_enter",
            t("settings.advanced.autoSubmit.options.ctrlEnter"),
        ),
        DropdownOption::new(
            "cmd_enter",
            t("settings.advanced.autoSubmit.options.cmdEnter"),
        ),
    ]
}

fn set_submit_key(value: &str, cx: &mut App) {
    let key = parse_submit_key(value);
    save(cx, "auto_submit_key", move |s| s.auto_submit_key = key);
}

pub fn auto_submit(s: &AppSettings, cx: &App) -> AnyElement {
    let mut options = vec![DropdownOption::new(
        "off",
        t("settings.advanced.autoSubmit.options.off"),
    )];
    options.extend(submit_key_options());
    let selected = if s.auto_submit {
        submit_key_value(s.auto_submit_key)
    } else {
        "off"
    };
    let was_enabled = s.auto_submit;
    let store = store(cx);
    SettingContainer::new(t("settings.advanced.autoSubmit.title"))
        .description(t("settings.advanced.autoSubmit.description"))
        .child(
            Dropdown::new("auto_submit", options)
                .selected(Some(selected))
                .disabled(store.is_updating("auto_submit") || store.is_updating("auto_submit_key"))
                .on_select(move |value, _, cx| {
                    if value.as_ref() == "off" {
                        save(cx, "auto_submit", |s| s.auto_submit = false);
                        return;
                    }
                    set_submit_key(value, cx);
                    if !was_enabled {
                        save(cx, "auto_submit", |s| s.auto_submit = true);
                    }
                }),
        )
        .into_any_element()
}

pub fn submit_key(s: &AppSettings, cx: &App) -> AnyElement {
    dropdown(
        "auto_submit_key",
        "settings.advanced.voiceSubmit.key.title",
        "settings.advanced.voiceSubmit.key.description",
        submit_key_options(),
        submit_key_value(s.auto_submit_key),
        cx,
        |value, cx| set_submit_key(value, cx),
    )
}

pub fn app_language(s: &AppSettings, cx: &App) -> AnyElement {
    let options = crate::i18n::LANGUAGES
        .iter()
        .map(|l| DropdownOption::new(l.code, format!("{} ({})", l.native_name, l.name)))
        .collect();
    let selected =
        crate::i18n::supported_language(&s.app_language).unwrap_or(crate::i18n::language());
    dropdown(
        "app_language",
        "appLanguage.title",
        "appLanguage.description",
        options,
        selected,
        cx,
        |code, cx| {
            crate::ui::apply_language(code, cx);
            let code = code.to_string();
            let stored = code.clone();
            set(
                cx,
                "app_language",
                move |s| s.app_language = stored,
                move |app| shortcut::change_app_language_setting(app, code),
            )
        },
    )
}

pub fn theme(s: &AppSettings, cx: &App) -> AnyElement {
    choice(
        "theme",
        "theme.title",
        "theme.description",
        [
            (Theme::System, t("theme.options.system")),
            (Theme::Light, t("theme.options.light")),
            (Theme::Dark, t("theme.options.dark")),
        ],
        s.theme,
        cx,
        |theme, cx| {
            crate::ui::theme::apply_theme_setting(theme, cx);
            save(cx, "theme", move |s| s.theme = theme)
        },
    )
}

pub fn overlay(s: &AppSettings, cx: &App) -> Vec<AnyElement> {
    let mut rows = vec![choice(
        "overlay_style",
        "settings.advanced.overlay.style.title",
        "settings.advanced.overlay.style.description",
        [
            (
                OverlayStyle::None,
                t("settings.advanced.overlay.style.options.none"),
            ),
            (
                OverlayStyle::Minimal,
                t("settings.advanced.overlay.style.options.minimal"),
            ),
            (
                OverlayStyle::Live,
                t("settings.advanced.overlay.style.options.live"),
            ),
        ],
        s.overlay_style,
        cx,
        |style, cx| {
            set(
                cx,
                "overlay_style",
                move |s| s.overlay_style = style,
                move |app| shortcut::change_overlay_style_setting(app, style),
            )
        },
    )];
    if s.overlay_style != OverlayStyle::None {
        rows.push(choice(
            "overlay_position",
            "settings.advanced.overlay.position.title",
            "settings.advanced.overlay.position.description",
            [
                (
                    OverlayPosition::Bottom,
                    t("settings.advanced.overlay.position.options.bottom"),
                ),
                (
                    OverlayPosition::Top,
                    t("settings.advanced.overlay.position.options.top"),
                ),
            ],
            s.overlay_position,
            cx,
            |position, cx| {
                set(
                    cx,
                    "overlay_position",
                    move |s| s.overlay_position = position,
                    move |app| shortcut::change_overlay_position_setting(app, position),
                )
            },
        ));
    }
    rows
}

pub fn start_hidden(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "start_hidden",
        "settings.advanced.startHidden.label",
        "settings.advanced.startHidden.description",
        s.start_hidden,
        cx,
        |v, cx| save(cx, "start_hidden", move |s| s.start_hidden = v),
    )
}

pub fn autostart(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "autostart_enabled",
        "settings.advanced.autostart.label",
        "settings.advanced.autostart.description",
        s.autostart_enabled,
        cx,
        |v, cx| {
            set(
                cx,
                "autostart_enabled",
                move |s| s.autostart_enabled = v,
                move |app| shortcut::change_autostart_setting(app, v),
            )
        },
    )
}

pub fn show_tray_icon(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "show_tray_icon",
        "settings.advanced.showTrayIcon.label",
        "settings.advanced.showTrayIcon.description",
        s.show_tray_icon,
        cx,
        |v, cx| {
            set(
                cx,
                "show_tray_icon",
                move |s| s.show_tray_icon = v,
                move |app| shortcut::change_show_tray_icon_setting(app, v),
            )
        },
    )
}

pub fn show_whats_new(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "show_whats_new_on_update",
        "settings.about.whatsNewUpdates.label",
        "settings.about.whatsNewUpdates.description",
        s.show_whats_new_on_update,
        cx,
        |v, cx| {
            save(cx, "show_whats_new_on_update", move |s| {
                s.show_whats_new_on_update = v
            })
        },
    )
}

pub fn update_status() -> AnyElement {
    let version = env!("CARGO_PKG_VERSION");
    let enabled = crate::updater::is_enabled();
    let pending = crate::updater::pending_version();
    let description = match (&pending, enabled) {
        (Some(new), _) => t_with("settings.updates.available", &[("version", new)]),
        (None, false) => t("settings.updates.disabled"),
        (None, true) => match crate::updater::last_checked() {
            Some(time) => {
                let time = chrono::DateTime::<chrono::Local>::from(time);
                let when = format!(
                    "{}, {}",
                    crate::ui::dates::day_label(time.date_naive()),
                    crate::ui::dates::time_label(time)
                );
                t_with("settings.updates.lastChecked", &[("when", &when)])
            }
            None => t("settings.updates.neverChecked"),
        },
    };
    let (variant, label) = if pending.is_some() {
        (ButtonVariant::Primary, "settings.updates.update")
    } else {
        (ButtonVariant::Secondary, "settings.updates.checkNow")
    };
    SettingContainer::new(t_with("settings.updates.version", &[("version", &version)]))
        .description(description)
        .child(
            Button::new("update-check")
                .variant(variant)
                .size(ButtonSize::Sm)
                .disabled(!enabled)
                .on_click(|_, _, _| crate::updater::check_now())
                .child(t(label)),
        )
        .into_any_element()
}

pub fn automatic_updates() -> AnyElement {
    ToggleSwitchRow::new(
        "automatic_updates",
        t("settings.updates.automatic.label"),
        t("settings.updates.automatic.description"),
        crate::updater::automatically_checks(),
    )
    .on_change(|value, _, _| crate::updater::set_automatically_checks(value))
    .into_any_element()
}

pub fn experimental(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "experimental_enabled",
        "settings.advanced.experimentalToggle.label",
        "settings.advanced.experimentalToggle.description",
        s.experimental_enabled,
        cx,
        |v, cx| {
            save(cx, "experimental_enabled", move |s| {
                s.experimental_enabled = v
            })
        },
    )
}

pub fn post_processing_toggle(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "post_process_enabled",
        "settings.debug.postProcessingToggle.label",
        "settings.debug.postProcessingToggle.description",
        s.post_process_enabled,
        cx,
        |v, cx| {
            set(
                cx,
                "post_process_enabled",
                move |s| s.post_process_enabled = v,
                move |app| shortcut::change_post_process_enabled_setting(app, v),
            )
        },
    )
}

pub fn lazy_stream_close(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "lazy_stream_close",
        "settings.advanced.lazyStreamClose.label",
        "settings.advanced.lazyStreamClose.description",
        s.lazy_stream_close,
        cx,
        |v, cx| save(cx, "lazy_stream_close", move |s| s.lazy_stream_close = v),
    )
}

pub fn vad_backend(s: &AppSettings, cx: &App) -> AnyElement {
    choice(
        "vad_backend",
        "settings.advanced.vadBackend.title",
        "settings.advanced.vadBackend.description",
        [
            (
                VadBackend::Silero,
                t("settings.advanced.vadBackend.options.silero"),
            ),
            (
                VadBackend::Earshot,
                t("settings.advanced.vadBackend.options.earshot"),
            ),
        ],
        s.vad_backend,
        cx,
        |backend, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                let app = store.app().clone();
                store.update_async_then(
                    "vad_backend",
                    move |s| s.vad_backend = backend,
                    shortcut::change_vad_backend_setting(app, backend),
                    |result, cx| {
                        if let Err(error) = result {
                            crate::ui::toast::error(error, cx);
                        }
                    },
                    cx,
                )
            });
        },
    )
}

pub fn keyboard_implementation(s: &AppSettings, cx: &App) -> AnyElement {
    choice(
        "keyboard_implementation",
        "settings.debug.keyboardImplementation.title",
        "settings.debug.keyboardImplementation.description",
        [
            (
                KeyboardImplementation::Tauri,
                t("settings.debug.keyboardImplementation.options.globalHotkey"),
            ),
            (
                KeyboardImplementation::HandyKeys,
                t("settings.debug.keyboardImplementation.options.keyboardListener"),
            ),
        ],
        s.keyboard_implementation,
        cx,
        |implementation, cx| {
            let app = AppHandle::global().clone();
            cx.spawn(async move |cx| {
                let result = crate::runtime::spawn_blocking(move || {
                    shortcut::change_keyboard_implementation_setting(app, implementation)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                let _ = cx.update(|cx| {
                    match result {
                        Err(error) => crate::ui::toast::error(error, cx),
                        Ok(reset_bindings) => {
                            if !reset_bindings.is_empty() {
                                crate::ui::toast::warning(
                                    t("settings.debug.keyboardImplementation.bindingsReset"),
                                    cx,
                                );
                            }
                        }
                    }
                    SettingsStore::global(cx).update(cx, |s, cx| s.reload_unless_writing(cx));
                });
            })
            .detach();
        },
    )
}

pub fn directory_row(
    title: &str,
    description: &str,
    path: Result<String, String>,
    error_replaces_row: bool,
    cx: &App,
) -> AnyElement {
    if let (Err(error), true) = (&path, error_replaces_row) {
        return div()
            .p_4()
            .bg(crate::ui::theme::tw::red_50())
            .border_1()
            .border_color(crate::ui::theme::tw::red_200())
            .rounded_lg()
            .sm_text()
            .text_color(crate::ui::theme::tw::red_600())
            .child(t_with("errors.loadDirectory", &[("error", error)]))
            .into_any_element();
    }
    let body = match path {
        Ok(path) => crate::ui::components::path_display(
            SharedString::from(format!("open-{title}")),
            path.clone().into(),
            move |_, _, _| {
                if let Err(e) = open::that_detached(&path) {
                    log::error!("Failed to open {path}: {e}");
                }
            },
            cx,
        )
        .into_any_element(),
        Err(error) => div()
            .p_3()
            .bg(crate::ui::theme::tw::red_50())
            .border_1()
            .border_color(crate::ui::theme::tw::red_200())
            .rounded_sm()
            .xs_text()
            .text_color(crate::ui::theme::tw::red_600())
            .child(t_with("errors.loadDirectory", &[("error", &error)]))
            .into_any_element(),
    };
    SettingContainer::new(t(title))
        .description(t(description))
        .layout(crate::ui::components::SettingLayout::Stacked)
        .child(body)
        .into_any_element()
}

pub fn log_level(s: &AppSettings, cx: &App) -> AnyElement {
    choice(
        "log_level",
        "settings.debug.logLevel.title",
        "settings.debug.logLevel.description",
        [
            (LogLevel::Error, t("settings.debug.logLevel.options.error")),
            (LogLevel::Warn, t("settings.debug.logLevel.options.warn")),
            (LogLevel::Info, t("settings.debug.logLevel.options.info")),
            (LogLevel::Debug, t("settings.debug.logLevel.options.debug")),
            (LogLevel::Trace, t("settings.debug.logLevel.options.trace")),
        ],
        s.log_level,
        cx,
        |level, cx| {
            set(
                cx,
                "log_level",
                move |s| s.log_level = level,
                move |app| crate::commands::set_log_level(app, level),
            )
        },
    )
}

pub fn sound_theme(s: &AppSettings, cx: &App) -> AnyElement {
    let p = palette(cx);
    let custom = store(cx).custom_sounds;
    let mut options = vec![
        DropdownOption::new("marimba", t("settings.debug.soundTheme.options.marimba")),
        DropdownOption::new("pop", t("settings.debug.soundTheme.options.pop")),
    ];
    if custom.start && custom.stop {
        options.push(DropdownOption::new(
            "custom",
            t("settings.debug.soundTheme.options.custom"),
        ));
    }
    let selected = match s.sound_theme {
        SoundTheme::Marimba => "marimba",
        SoundTheme::Pop => "pop",
        SoundTheme::Custom => "custom",
    };
    SettingContainer::new(t("settings.debug.soundTheme.label"))
        .description(t("settings.debug.soundTheme.description"))
        .child(
            div()
                .flex()
                .row_dir()
                .items_center()
                .gap_2()
                .child(
                    Dropdown::new("sound_theme", options)
                        .selected(Some(selected))
                        .disabled(store(cx).is_updating("sound_theme"))
                        .on_select(|value, _, cx| {
                            let theme = match value.as_ref() {
                                "pop" => SoundTheme::Pop,
                                "custom" => SoundTheme::Custom,
                                _ => SoundTheme::Marimba,
                            };
                            save(cx, "sound_theme", move |s| s.sound_theme = theme)
                        }),
                )
                .child(
                    Button::new("preview-sound")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .title(t("settings.debug.soundTheme.preview"))
                        .child(icon("play").size(rems(1.)).text_color(p.text))
                        .on_click(|_, _, _| {
                            let app = AppHandle::global().clone();
                            crate::runtime::spawn(async move {
                                play_test_sound(&app, SoundType::Start);
                                play_test_sound(&app, SoundType::Stop);
                            });
                        }),
                ),
        )
        .into_any_element()
}

pub fn word_correction_threshold(s: &AppSettings) -> AnyElement {
    Slider::new(
        "word_correction_threshold",
        t("settings.debug.wordCorrectionThreshold.title"),
        t("settings.debug.wordCorrectionThreshold.description"),
        s.word_correction_threshold as f32,
        0.0..=1.0,
    )
    .on_change(|v, _, cx| {
        let v = v as f64;
        save(cx, "word_correction_threshold", move |s| {
            s.word_correction_threshold = v
        })
    })
    .on_reset(|_, cx| {
        let v = SettingsStore::global(cx)
            .read(cx)
            .defaults
            .word_correction_threshold;
        save(cx, "word_correction_threshold", move |s| {
            s.word_correction_threshold = v
        })
    })
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn ms_slider(
    key: &'static str,
    title: &str,
    description: &str,
    value: u64,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    apply: fn(&mut AppSettings, u64),
    default: fn(&AppSettings) -> u64,
) -> AnyElement {
    Slider::new(key, t(title), t(description), value as f32, range)
        .step(step)
        .format(|v| format!("{}ms", v.round() as i64))
        .on_change(move |v, _, cx| {
            let v = v.round() as u64;
            save(cx, key, move |s| apply(s, v));
        })
        .on_reset(move |_, cx| {
            let v = default(&SettingsStore::global(cx).read(cx).defaults);
            save(cx, key, move |s| apply(s, v));
        })
        .into_any_element()
}

pub fn paste_delay(s: &AppSettings) -> AnyElement {
    ms_slider(
        "paste_delay_ms",
        "settings.debug.pasteDelay.title",
        "settings.debug.pasteDelay.description",
        s.paste_delay_ms,
        10.0..=5000.0,
        10.,
        |s, v| s.paste_delay_ms = v,
        |d| d.paste_delay_ms,
    )
}

pub fn paste_delay_after(s: &AppSettings) -> AnyElement {
    ms_slider(
        "paste_delay_after_ms",
        "settings.debug.pasteDelayAfter.title",
        "settings.debug.pasteDelayAfter.description",
        s.paste_delay_after_ms,
        10.0..=5000.0,
        10.,
        |s, v| s.paste_delay_after_ms = v,
        |d| d.paste_delay_after_ms,
    )
}

pub fn hold_threshold(s: &AppSettings) -> AnyElement {
    ms_slider(
        "hold_threshold_ms",
        "settings.debug.holdThreshold.title",
        "settings.debug.holdThreshold.description",
        s.hold_threshold_ms,
        100.0..=1000.0,
        50.,
        |s, v| s.hold_threshold_ms = v,
        |d| d.hold_threshold_ms,
    )
}

pub fn recording_buffer(s: &AppSettings) -> AnyElement {
    ms_slider(
        "extra_recording_buffer_ms",
        "settings.debug.recordingBuffer.title",
        "settings.debug.recordingBuffer.description",
        s.extra_recording_buffer_ms,
        0.0..=1500.0,
        50.,
        |s, v| s.extra_recording_buffer_ms = v,
        |d| d.extra_recording_buffer_ms,
    )
}

pub fn reliable_paste(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "reliable_paste",
        "settings.debug.reliablePaste.title",
        "settings.debug.reliablePaste.description",
        s.reliable_paste,
        cx,
        |v, cx| save(cx, "reliable_paste", move |s| s.reliable_paste = v),
    )
}

pub fn always_on_microphone(s: &AppSettings, cx: &App) -> AnyElement {
    toggle(
        "always_on_microphone",
        "settings.debug.alwaysOnMicrophone.label",
        "settings.debug.alwaysOnMicrophone.description",
        s.always_on_microphone,
        cx,
        |v, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                let app = store.app().clone();
                store.update_async(
                    "always_on_microphone",
                    move |s| s.always_on_microphone = v,
                    async move { crate::commands::audio::update_microphone_mode(app, v).await },
                    cx,
                )
            })
        },
    )
}

pub fn recording_retention(s: &AppSettings, cx: &App) -> AnyElement {
    choice(
        "recording_retention_period",
        "settings.debug.recordingRetention.title",
        "settings.debug.recordingRetention.description",
        [
            (
                RecordingRetentionPeriod::Never,
                t("settings.debug.recordingRetention.never"),
            ),
            (
                RecordingRetentionPeriod::PreserveLimit,
                t_with(
                    "settings.debug.recordingRetention.preserveLimit",
                    &[("count", &s.history_limit)],
                ),
            ),
            (
                RecordingRetentionPeriod::Days3,
                t("settings.debug.recordingRetention.days3"),
            ),
            (
                RecordingRetentionPeriod::Weeks2,
                t("settings.debug.recordingRetention.weeks2"),
            ),
            (
                RecordingRetentionPeriod::Months3,
                t("settings.debug.recordingRetention.months3"),
            ),
        ],
        s.recording_retention_period,
        cx,
        |period, cx| {
            SettingsStore::global(cx).update(cx, |store, cx| {
                let app = store.app().clone();
                store.update_async(
                    "recording_retention_period",
                    move |s| s.recording_retention_period = period,
                    async move {
                        let hm =
                            app.state::<std::sync::Arc<crate::managers::history::HistoryManager>>();
                        crate::commands::history::update_recording_retention_period(
                            app.clone(),
                            hm,
                            period,
                        )
                        .await
                    },
                    cx,
                )
            });
        },
    )
}

pub fn field_label(text: SharedString) -> impl IntoElement {
    div()
        .sm_text()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}
