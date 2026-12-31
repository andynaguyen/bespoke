use std::collections::HashSet;

use gpui::{App, Context, Entity, SharedString, Subscription, Window, div, prelude::*, px};
use gpui_component::input::InputState;

use crate::annotate::collaborate::control;
use crate::apps::AppInfo;
use crate::i18n::t;
use crate::settings::{AppAccess, AppRule};
use crate::ui::app_icons::app_icon;
use crate::ui::components::{
    Dropdown, DropdownOption, KeyboardFocus, RowDirection, SettingContainer, SettingsGroup,
    TextField, Typography, icon, notify_on_change,
};
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{Alpha, palette, radius};

use super::annotate::icon_button;
use super::rows::set;

const SETTING: &str = "annotate_app_rules";
const REMOVE: &str = "remove";
const PICKER_MAX_HEIGHT: f32 = 220.;

fn key(access: AppAccess) -> &'static str {
    match access {
        AppAccess::Ask => "ask",
        AppAccess::Always => "always",
        AppAccess::Never => "never",
    }
}

fn choices(app_id: &str) -> Vec<AppAccess> {
    [AppAccess::Ask, AppAccess::Always, AppAccess::Never]
        .into_iter()
        .filter(|access| *access != AppAccess::Always || control::can_always_allow(app_id))
        .collect()
}

fn addable(apps: &[AppInfo], rules: &[AppRule], query: &str) -> Vec<AppInfo> {
    let ruled: HashSet<&str> = rules.iter().map(|rule| rule.id.as_str()).collect();
    let query = query.trim().to_lowercase();
    apps.iter()
        .filter(|app| !ruled.contains(app.bundle_id.as_str()))
        .filter(|app| app.name.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

fn installed_and(running: Vec<AppInfo>) -> Vec<AppInfo> {
    let mut apps = crate::apps::installed_apps();
    let installed: HashSet<String> = apps.iter().map(|app| app.bundle_id.clone()).collect();
    apps.extend(
        running
            .into_iter()
            .filter(|app| !installed.contains(&app.bundle_id)),
    );
    apps.retain(|app| app.bundle_id != crate::app_handle::APP_IDENTIFIER);
    apps.sort_by_cached_key(|app| app.name.to_lowercase());
    apps
}

fn save(rule: AppRule, cx: &mut App) {
    let shown = rule.clone();
    set(
        cx,
        SETTING,
        move |s| control::put(&mut s.annotate_app_rules, shown),
        move |app| {
            control::set_rule(&app, rule);
            Ok(())
        },
    );
}

fn remove(id: String, cx: &mut App) {
    let shown = id.clone();
    set(
        cx,
        SETTING,
        move |s| s.annotate_app_rules.retain(|rule| rule.id != shown),
        move |app| {
            control::remove(&app, &id);
            Ok(())
        },
    );
}

/// The apps an agent may see and control in a Collaborate session, each with its rule.
pub struct AppRules {
    apps: Option<Vec<AppInfo>>,
    adding: bool,
    search: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl AppRules {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("settings.style.shelf.search")));
        let subscriptions = vec![
            cx.observe(&SettingsStore::global(cx), |_, _, cx| cx.notify()),
            notify_on_change(&search, cx),
        ];
        Self {
            apps: None,
            adding: false,
            search,
            _subscriptions: subscriptions,
        }
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = !self.adding;
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
        });
        if self.adding {
            self.search
                .update(cx, |search, cx| search.focus(window, cx));
            self.load_apps(cx);
        }
        cx.notify();
    }

    fn load_apps(&mut self, cx: &mut Context<Self>) {
        let running = crate::utils::running_apps();
        cx.spawn(async move |this, cx| {
            let apps = crate::runtime::spawn_blocking(move || installed_and(running)).await;
            let _ = this.update(cx, |this, cx| {
                this.apps = Some(apps.unwrap_or_default());
                cx.notify();
            });
        })
        .detach();
    }

    fn rule_row(rule: &AppRule, cx: &App) -> impl IntoElement + use<> {
        let p = palette(cx);
        let mut options: Vec<_> = choices(&rule.id)
            .into_iter()
            .map(|access| {
                let label = t(&format!("collaborate.apps.access.{}", key(access)));
                DropdownOption::new(key(access), label)
            })
            .collect();
        options.push(DropdownOption::new(REMOVE, t("collaborate.apps.remove")));
        let changed = rule.clone();
        let locked = !control::can_always_allow(&rule.id);
        div()
            .w_full()
            .min_h(px(48.))
            .px_3()
            .py(px(7.))
            .flex()
            .row_dir()
            .items_center()
            .gap(px(10.))
            .child(app_icon(Some(&rule.id), &rule.name, px(24.), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_px(13.).one_line().child(rule.name.clone()))
                    .when(locked, |el| {
                        el.child(
                            div()
                                .text_px(12.)
                                .text_color(p.mid_gray)
                                .child(t("collaborate.apps.refused")),
                        )
                    }),
            )
            .child(
                Dropdown::new(SharedString::from(format!("app-rule-{}", rule.id)), options)
                    .selected(Some(key(rule.access)))
                    .on_select(move |value, _, cx| {
                        if value.as_ref() == REMOVE {
                            remove(changed.id.clone(), cx);
                            return;
                        }
                        let picked = choices(&changed.id)
                            .into_iter()
                            .find(|access| key(*access) == value.as_ref());
                        if let Some(access) = picked {
                            save(
                                AppRule {
                                    access,
                                    ..changed.clone()
                                },
                                cx,
                            );
                        }
                    }),
            )
    }

    fn picker(&self, rules: &[AppRule], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = palette(cx);
        let note = |text: SharedString| {
            div()
                .px(px(8.))
                .py(px(8.))
                .text_px(12.)
                .text_color(p.mid_gray)
                .child(text)
                .into_any_element()
        };
        let query = self.search.read(cx).value();
        let found = self
            .apps
            .as_deref()
            .map(|apps| addable(apps, rules, &query));
        let rows = match found {
            None => vec![note(t("settings.style.shelf.loading"))],
            Some(apps) if apps.is_empty() => vec![note(t("settings.style.shelf.noMatch"))],
            Some(apps) => apps
                .into_iter()
                .map(|app| self.addable_row(app, cx).into_any_element())
                .collect(),
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py(px(10.))
            .child(
                TextField::new(&self.search).regular_weight().prefix(
                    icon("search")
                        .size(px(13.))
                        .text_color(p.mid_gray)
                        .me(px(6.)),
                ),
            )
            .child(
                div()
                    .id("app-rules-picker")
                    .w_full()
                    .max_h(px(PICKER_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
    }

    fn addable_row(&self, app: AppInfo, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = palette(cx);
        div()
            .id(SharedString::from(format!("add-rule-{}", app.bundle_id)))
            .w_full()
            .flex_none()
            .flex()
            .row_dir()
            .items_center()
            .gap(px(10.))
            .px(px(8.))
            .py(px(5.))
            .rounded(radius::ROW)
            .cursor_pointer()
            .hover(|s| s.bg(p.text.a(0.06)))
            .keyboard_focus(cx)
            .child(app_icon(Some(&app.bundle_id), &app.name, px(20.), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_px(13.)
                    .one_line()
                    .child(app.name.clone()),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_picker(window, cx);
                let rule = AppRule {
                    id: app.bundle_id.clone(),
                    name: app.name.clone(),
                    access: AppAccess::Ask,
                };
                save(rule, cx);
            }))
    }
}

impl Render for AppRules {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rules = control::effective_rules(SettingsStore::get(cx));
        let (symbol, label) = if self.adding {
            ("x", "collaborate.apps.closePicker")
        } else {
            ("plus", "collaborate.apps.add")
        };
        SettingsGroup::new()
            .title(t("collaborate.apps.title"))
            .children(rules.iter().map(|rule| Self::rule_row(rule, cx)))
            .child(
                SettingContainer::new(t("collaborate.apps.default"))
                    .description(t("collaborate.apps.defaultDescription"))
                    .child(icon_button("app-rules-add", symbol, t(label)).on_click(
                        cx.listener(|this, _, window, cx| this.toggle_picker(window, cx)),
                    )),
            )
            .children(self.adding.then(|| self.picker(&rules, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> AppInfo {
        AppInfo {
            bundle_id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn a_sensitive_app_has_no_always_choice() {
        assert_eq!(
            choices("com.apple.Terminal"),
            [AppAccess::Ask, AppAccess::Never]
        );
        assert_eq!(choices("com.apple.Safari").len(), 3);
    }

    #[test]
    fn the_picker_leaves_out_apps_that_have_a_rule() {
        let apps = [app("a", "Ardia"), app("s", "Safari"), app("t", "Slack")];
        let rules = [AppRule {
            id: "s".into(),
            name: "Safari".into(),
            access: AppAccess::Ask,
        }];
        let names = |query| -> Vec<String> {
            let found = addable(&apps, &rules, query);
            found.into_iter().map(|app| app.name).collect()
        };
        assert_eq!(names(""), ["Ardia", "Slack"]);
        assert_eq!(names(" sl"), ["Slack"]);
        assert!(names("safari").is_empty());
    }
}
