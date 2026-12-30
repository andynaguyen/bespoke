use gpui::{AnyElement, App, FontWeight, SharedString, div, prelude::*, px};

use crate::i18n::t;
use crate::settings::{AppStyleRule, WritingStyle};
use crate::shortcut;
use crate::ui::components::{RowDirection, Typography};
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{Alpha, palette};

use super::app_board::{AppBoard, BoardApp, Column, DefaultChip};
use super::rows::set;

pub type StyleBoard = AppBoard<WritingStyle>;

fn set_app_styles(rules: Vec<AppStyleRule>, cx: &mut App) {
    let stored = rules.clone();
    set(
        cx,
        "app_styles",
        move |s| s.app_styles = stored,
        move |app| shortcut::update_app_styles(app, rules),
    );
}

fn specimen(style: WritingStyle) -> &'static str {
    match style {
        WritingStyle::Formal => "Aa.",
        WritingStyle::Casual => "Aa",
        WritingStyle::VeryCasual => "aa",
    }
}

fn with_rule(
    rules: &[AppStyleRule],
    bundle_id: &str,
    name: &str,
    style: WritingStyle,
) -> Vec<AppStyleRule> {
    let mut next = rules.to_vec();
    match next.iter_mut().find(|rule| rule.bundle_id == bundle_id) {
        Some(rule) => rule.style = style,
        None => next.push(AppStyleRule {
            bundle_id: bundle_id.to_string(),
            app_name: name.to_string(),
            style,
        }),
    }
    next
}

fn without_rule(rules: &[AppStyleRule], bundle_id: &str) -> Vec<AppStyleRule> {
    rules
        .iter()
        .filter(|rule| rule.bundle_id != bundle_id)
        .cloned()
        .collect()
}

impl Column for WritingStyle {
    const BOARD: &'static str = "style";
    const ALL: &'static [Self] = &[Self::Formal, Self::Casual, Self::VeryCasual];

    fn key(self) -> &'static str {
        match self {
            Self::Formal => "formal",
            Self::Casual => "casual",
            Self::VeryCasual => "veryCasual",
        }
    }

    fn name(self) -> SharedString {
        t(&format!("settings.style.styles.{}.name", self.key()))
    }

    fn header(self, cx: &App) -> Vec<AnyElement> {
        let p = palette(cx);
        let name = div()
            .flex()
            .row_dir()
            .items_baseline()
            .gap_2()
            .child(
                div()
                    .text_px(22.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(specimen(self)),
            )
            .child(
                div()
                    .text_px(13.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.name()),
            );
        let example = div()
            .px(px(9.))
            .py(px(6.))
            .rounded(px(7.))
            .bg(p.background.a(0.5))
            .text_px(12.)
            .text_color(p.text.a(0.75))
            .child(t(&format!("settings.style.styles.{}.example", self.key())));
        vec![name.into_any_element(), example.into_any_element()]
    }

    fn intro(cx: &App) -> AnyElement {
        div()
            .sm_text()
            .text_color(palette(cx).text.a(0.65))
            .child(t("settings.style.intro"))
            .into_any_element()
    }

    fn remove_label() -> SharedString {
        t("settings.style.board.remove")
    }

    fn none_left() -> SharedString {
        t("settings.style.shelf.noneLeft")
    }

    fn default_chip() -> DefaultChip {
        DefaultChip {
            label: t("settings.style.board.default"),
            note: None,
            movable: Some((
                t("settings.style.board.defaultTitle"),
                t("settings.style.board.defaultHelp"),
            )),
        }
    }

    fn of_default(cx: &App) -> Self {
        SettingsStore::get(cx).default_style
    }

    fn move_default(self, cx: &mut App) {
        set(
            cx,
            "default_style",
            move |s| s.default_style = self,
            move |app| shortcut::update_default_style(app, self),
        );
    }

    fn placed(cx: &App) -> Vec<(BoardApp, Self)> {
        let place = |rule: &AppStyleRule| {
            let app = BoardApp {
                bundle_id: rule.bundle_id.clone(),
                name: rule.app_name.clone(),
            };
            (app, rule.style)
        };
        SettingsStore::get(cx)
            .app_styles
            .iter()
            .map(place)
            .collect()
    }

    fn place(self, app: &BoardApp, cx: &mut App) {
        let rules = &SettingsStore::get(cx).app_styles;
        set_app_styles(with_rule(rules, &app.bundle_id, &app.name, self), cx);
    }

    fn remove(app: &BoardApp, cx: &mut App) {
        let rules = &SettingsStore::get(cx).app_styles;
        set_app_styles(without_rule(rules, &app.bundle_id), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(bundle_id: &str, style: WritingStyle) -> AppStyleRule {
        AppStyleRule {
            bundle_id: bundle_id.into(),
            app_name: bundle_id.into(),
            style,
        }
    }

    #[test]
    fn a_rule_changes_in_place_or_goes_last() {
        let rules = vec![
            rule("com.apple.MobileSMS", WritingStyle::VeryCasual),
            rule("com.apple.mail", WritingStyle::Formal),
        ];
        let changed = with_rule(&rules, "com.apple.mail", "Mail", WritingStyle::Casual);
        assert_eq!(changed[1].style, WritingStyle::Casual);
        assert_eq!(changed.len(), 2);
        let added = with_rule(&rules, "com.apple.Notes", "Notes", WritingStyle::Formal);
        assert_eq!(added.len(), 3);
        assert_eq!(added[2].app_name, "Notes");
        assert_eq!(
            without_rule(&added, "com.apple.mail"),
            vec![added[0].clone(), added[2].clone()]
        );
    }
}
