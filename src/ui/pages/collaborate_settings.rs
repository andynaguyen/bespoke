use std::time::Duration;

use gpui::{AnyElement, App, Context, Entity, SharedString, Task, Window, prelude::*};

use crate::annotate::collaborate::sessions::{self, Usage};
use crate::annotate::collaborate::{self, shortcuts};
use crate::annotate::{cua, retention};
use crate::i18n::{t, t_count, t_with};
use crate::settings::{AppSettings, CaptionSize, KeepSessions, McpReach, SentencePause};
use crate::ui::components::{
    DropdownOption, SegmentedControl, SettingContainer, SettingsGroup, ToggleSwitchRow,
};
use crate::ui::stores::SettingsStore;

use super::agent_access::{self, AgentAccess};
use super::agent_color::AgentColorRow;
use super::annotate::icon_button;
use super::app_rules::AppRules;
use super::rows;
use super::shortcut_input::ShortcutInput;

const CONTROL: &str = "annotate_control_apps";
const POLL: Duration = Duration::from_millis(500);

const PAUSES: [SentencePause; 3] = [
    SentencePause::Short,
    SentencePause::Medium,
    SentencePause::Long,
];
const CAPTION_SIZES: [(CaptionSize, &str); 3] = [
    (CaptionSize::Small, "small"),
    (CaptionSize::Medium, "medium"),
    (CaptionSize::Large, "large"),
];
const KEEPS: [(KeepSessions, &str); 4] = [
    (KeepSessions::LikeCaptures, "likeCaptures"),
    (KeepSessions::Week, "week"),
    (KeepSessions::Month, "month"),
    (KeepSessions::Forever, "forever"),
];

fn segmented_row<T: Copy + PartialEq + 'static>(
    key: &'static str,
    prefix: &str,
    options: Vec<(T, SharedString)>,
    selected: T,
    on_select: impl Fn(T, &mut App) + 'static,
) -> AnyElement {
    let (values, labels): (Vec<T>, Vec<SharedString>) = options.into_iter().unzip();
    let position = values.iter().position(|value| *value == selected);
    let labels = labels
        .into_iter()
        .enumerate()
        .map(|(index, label)| (index.to_string().into(), label))
        .collect();
    SettingContainer::new(t(&format!("{prefix}.title")))
        .description(t(&format!("{prefix}.description")))
        .child(SegmentedControl::new(
            key,
            labels,
            position.unwrap_or_default().to_string(),
            move |index, _, cx| {
                let index = index.parse::<usize>().ok();
                if let Some(value) = index.and_then(|index| values.get(index)) {
                    on_select(*value, cx);
                }
            },
        ))
        .into_any_element()
}

fn pause_row(s: &AppSettings) -> AnyElement {
    let label = |pause: SentencePause| {
        let seconds = pause.ms() as f64 / 1_000.;
        t_with("collaborate.pause.seconds", &[("seconds", &seconds)])
    };
    segmented_row(
        "collaborate_pause",
        "collaborate.pause",
        PAUSES.map(|pause| (pause, label(pause))).into(),
        s.collaborate_pause,
        |pause, cx| {
            rows::set(
                cx,
                "collaborate_pause",
                move |s| s.collaborate_pause = pause,
                move |app| {
                    crate::settings::update(&app, |s| s.collaborate_pause = pause);
                    collaborate::set_pause(pause);
                    Ok(())
                },
            );
        },
    )
}

fn start_muted_row(s: &AppSettings, cx: &App) -> AnyElement {
    rows::toggle(
        "collaborate_start_muted",
        "collaborate.startMuted.title",
        "collaborate.startMuted.description",
        s.collaborate_start_muted,
        cx,
        |muted, cx| {
            rows::save(cx, "collaborate_start_muted", move |s| {
                s.collaborate_start_muted = muted
            });
        },
    )
}

fn show_cursor_row(s: &AppSettings, cx: &App) -> AnyElement {
    rows::toggle(
        "collaborate_show_cursor",
        "collaborate.showCursor.title",
        "collaborate.showCursor.description",
        s.collaborate_show_cursor,
        cx,
        |shown, cx| {
            rows::save(cx, "collaborate_show_cursor", move |s| {
                s.collaborate_show_cursor = shown
            });
        },
    )
}

fn caption_size_row(s: &AppSettings) -> AnyElement {
    let label = |key: &str| t(&format!("collaborate.captionSize.options.{key}"));
    segmented_row(
        "collaborate_caption_size",
        "collaborate.captionSize",
        CAPTION_SIZES.map(|(size, key)| (size, label(key))).into(),
        s.collaborate_caption_size,
        |size, cx| {
            rows::save(cx, "collaborate_caption_size", move |s| {
                s.collaborate_caption_size = size
            });
        },
    )
}

fn save_sessions_row(s: &AppSettings, cx: &App) -> AnyElement {
    rows::toggle(
        "collaborate_save_sessions",
        "collaborate.saveSessions.title",
        "collaborate.saveSessions.description",
        s.collaborate_save_sessions,
        cx,
        |saved, cx| {
            rows::save(cx, "collaborate_save_sessions", move |s| {
                s.collaborate_save_sessions = saved
            });
        },
    )
}

fn keep_sessions_row(s: &AppSettings, cx: &App) -> AnyElement {
    let key = KEEPS
        .iter()
        .find(|(keep, _)| *keep == s.collaborate_keep_sessions)
        .map_or("likeCaptures", |(_, key)| key);
    let options = KEEPS
        .map(|(_, key)| {
            DropdownOption::new(key, t(&format!("collaborate.keepSessions.options.{key}")))
        })
        .into();
    rows::dropdown(
        "collaborate_keep_sessions",
        "collaborate.keepSessions.title",
        &format!("collaborate.keepSessions.notes.{key}"),
        options,
        key,
        cx,
        |value, cx| {
            let Some((keep, _)) = KEEPS.into_iter().find(|(_, key)| *key == value.as_ref()) else {
                return;
            };
            rows::set(
                cx,
                "collaborate_keep_sessions",
                move |s| s.collaborate_keep_sessions = keep,
                move |app| {
                    crate::settings::update(&app, |s| s.collaborate_keep_sessions = keep);
                    retention::nudge();
                    Ok(())
                },
            );
        },
    )
}

/// A page of Collaborate's settings in the Settings dialog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CollaborateSettingsPage {
    Session,
    Access,
    History,
}

/// Collaborate's pages of the Settings dialog: how a session runs, what agents may reach and
/// control, and the saved sessions.
pub struct CollaborateSettings {
    start_shortcut: Entity<ShortcutInput>,
    mute_shortcut: Entity<ShortcutInput>,
    end_shortcut: Entity<ShortcutInput>,
    agent_color: Entity<AgentColorRow>,
    access: Entity<AgentAccess>,
    rules: Entity<AppRules>,
    control: cua::Status,
    usage: Option<Usage>,
    _poll: Task<()>,
}

impl CollaborateSettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let access = cx.new(AgentAccess::new);
        cx.observe(&access, |_, _, cx| cx.notify()).detach();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let control = cua::status();
                let updated = this.update(cx, |this, cx| {
                    if this.control != control {
                        this.control = control;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let this = Self {
            start_shortcut: cx.new(|cx| ShortcutInput::new(shortcuts::START, cx)),
            mute_shortcut: cx.new(|cx| ShortcutInput::new(shortcuts::MUTE, cx)),
            end_shortcut: cx.new(|cx| ShortcutInput::new(shortcuts::END, cx)),
            agent_color: cx.new(|cx| AgentColorRow::new(window, cx)),
            access,
            rules: cx.new(|cx| AppRules::new(window, cx)),
            control: cua::status(),
            usage: None,
            _poll: poll,
        };
        this.measure(cx);
        this
    }

    pub fn close_color_panel(&self, cx: &mut App) {
        self.agent_color.update(cx, |row, _| row.close_panel());
    }

    fn measure(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let usage = crate::runtime::spawn_blocking(sessions::usage).await.ok();
            let _ = this.update(cx, |this, cx| {
                this.usage = usage;
                cx.notify();
            });
        })
        .detach();
    }

    fn access_row(&self, cx: &App) -> AnyElement {
        let reach = agent_access::reach(cx);
        SettingContainer::new(t("mcp.access.title"))
            .description(self.access.read(cx).description(reach))
            .child(agent_access::reach_control("settings-reach", cx))
            .into_any_element()
    }

    fn control_row(&self, cx: &App) -> AnyElement {
        let enabled = SettingsStore::get(cx).annotate_control_apps;
        let description = match (&self.control, enabled) {
            (cua::Status::Downloading(percent), true) => {
                t_with("collaborate.control.downloading", &[("percent", percent)])
            }
            (cua::Status::Failed(error), true) => {
                t_with("collaborate.control.failed", &[("error", error)])
            }
            (cua::Status::Ready, true) if agent_access::reach(cx) == McpReach::Local => {
                t("collaborate.control.onLocal")
            }
            (cua::Status::Ready, true) => t("collaborate.control.on"),
            _ => t("collaborate.control.off"),
        };
        ToggleSwitchRow::new(
            CONTROL,
            t("collaborate.control.title"),
            description,
            enabled,
        )
        .on_change(|enabled, _, cx| {
            rows::set(
                cx,
                CONTROL,
                move |s| s.annotate_control_apps = enabled,
                move |app| cua::set_enabled(app, enabled),
            );
        })
        .into_any_element()
    }

    fn sessions_row(&self) -> AnyElement {
        let description = match &self.usage {
            Some(usage) => t_count(
                "collaborate.saved.usage",
                usage.sessions as i64,
                &[("size", &usage.size)],
            ),
            None => t("annotate.captures.measuring"),
        };
        SettingContainer::new(t("collaborate.sessions"))
            .description(description)
            .child(
                icon_button(
                    "settings-show-sessions",
                    "folder-open",
                    t("annotate.library.showInFinder"),
                )
                .on_click(|_, _, _| sessions::show_folder()),
            )
            .into_any_element()
    }

    /// The settings groups on `page`, drawn by the Settings dialog.
    pub fn groups(
        &mut self,
        page: CollaborateSettingsPage,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let s = SettingsStore::get(cx).clone();
        match page {
            CollaborateSettingsPage::Session => vec![
                SettingsGroup::new()
                    .title(t("collaborate.groups.shortcuts"))
                    .child(self.start_shortcut.clone())
                    .child(self.mute_shortcut.clone())
                    .child(self.end_shortcut.clone())
                    .into_any_element(),
                SettingsGroup::new()
                    .title(t("collaborate.groups.talking"))
                    .child(pause_row(&s))
                    .child(start_muted_row(&s, cx))
                    .into_any_element(),
                SettingsGroup::new()
                    .title(t("collaborate.groups.onScreen"))
                    .child(show_cursor_row(&s, cx))
                    .child(self.agent_color.clone())
                    .child(caption_size_row(&s))
                    .into_any_element(),
            ],
            CollaborateSettingsPage::Access => {
                let mut groups = vec![
                    SettingsGroup::new()
                        .child(self.access_row(cx))
                        .child(self.control_row(cx))
                        .into_any_element(),
                ];
                if s.annotate_control_apps {
                    groups.push(self.rules.clone().into_any_element());
                }
                groups
            }
            CollaborateSettingsPage::History => vec![
                SettingsGroup::new()
                    .child(save_sessions_row(&s, cx))
                    .child(keep_sessions_row(&s, cx))
                    .child(self.sessions_row())
                    .into_any_element(),
            ],
        }
    }
}
