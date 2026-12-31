use std::time::Duration;

use gpui::{AnyElement, App, Context, Entity, Task, Window, prelude::*};

use crate::annotate::collaborate::sessions::{self, Usage};
use crate::annotate::cua;
use crate::i18n::{t, t_count, t_with};
use crate::settings::McpReach;
use crate::ui::components::{SettingContainer, SettingsGroup, ToggleSwitchRow};
use crate::ui::stores::SettingsStore;

use super::agent_access::{self, AgentAccess};
use super::annotate::icon_button;
use super::app_rules::AppRules;
use super::rows;

const CONTROL: &str = "annotate_control_apps";
const POLL: Duration = Duration::from_millis(500);

/// A page of Collaborate's settings in the Settings dialog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CollaborateSettingsPage {
    Access,
    History,
}

/// Collaborate's pages of the Settings dialog: what agents may reach and control, and its saved
/// sessions.
pub struct CollaborateSettings {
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
            access,
            rules: cx.new(|cx| AppRules::new(window, cx)),
            control: cua::status(),
            usage: None,
            _poll: poll,
        };
        this.measure(cx);
        this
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
        match page {
            CollaborateSettingsPage::Access => {
                let mut groups = vec![
                    SettingsGroup::new()
                        .child(self.access_row(cx))
                        .child(self.control_row(cx))
                        .into_any_element(),
                ];
                if SettingsStore::get(cx).annotate_control_apps {
                    groups.push(self.rules.clone().into_any_element());
                }
                groups
            }
            CollaborateSettingsPage::History => vec![
                SettingsGroup::new()
                    .child(self.sessions_row())
                    .into_any_element(),
            ],
        }
    }
}
