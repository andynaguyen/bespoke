use gpui::{AnyElement, App, Div, FontWeight, SharedString, div, prelude::*, px};

use crate::annotate::collaborate::control;
use crate::i18n::t;
use crate::settings::{AppAccess, AppRule, McpReach};
use crate::ui::components::{RowDirection, Typography};
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{Alpha, palette};

use super::app_board::{AppBoard, BoardApp, Column, DefaultChip};
use super::rows::set;

const SETTING: &str = "annotate_app_rules";

/// Allowed Apps, on the MCP page: which apps a Collaborate session's agent may use.
pub type AccessBoard = AppBoard<AppAccess>;

impl Column for AppAccess {
    const BOARD: &'static str = "access";
    const ALL: &'static [Self] = &[Self::Ask, Self::Always, Self::Never];

    fn key(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    fn name(self) -> SharedString {
        t(&format!("mcp.apps.columns.{}.name", self.key()))
    }

    fn header(self, cx: &App) -> Vec<AnyElement> {
        let p = palette(cx);
        let color = match self {
            Self::Ask => p.accent,
            Self::Always => p.done,
            Self::Never => p.error,
        };
        let name = div()
            .flex()
            .row_dir()
            .items_center()
            .gap_2()
            .child(div().size(px(8.)).flex_none().rounded_full().bg(color))
            .child(
                div()
                    .text_px(13.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.name()),
            );
        let description = div()
            .text_px(12.)
            .text_color(p.text.a(0.65))
            .child(t(&format!("mcp.apps.columns.{}.description", self.key())));
        vec![name.into_any_element(), description.into_any_element()]
    }

    fn intro(cx: &App) -> AnyElement {
        let description = match SettingsStore::get(cx).annotate_mcp_reach {
            McpReach::Local => t("mcp.apps.descriptionLocal"),
            _ => t("mcp.apps.description"),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_px(13.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t("mcp.apps.title")),
            )
            .child(
                div()
                    .text_px(12.)
                    .text_color(palette(cx).text.a(0.65))
                    .child(description),
            )
            .into_any_element()
    }

    fn remove_label() -> SharedString {
        t("mcp.apps.remove")
    }

    fn none_left() -> SharedString {
        t("mcp.apps.noneLeft")
    }

    fn default_chip() -> DefaultChip {
        DefaultChip {
            label: t("settings.style.board.default"),
            note: Some(t("mcp.apps.default")),
            movable: None,
        }
    }

    fn of_default(_cx: &App) -> Self {
        Self::Ask
    }

    fn move_default(self, _cx: &mut App) {}

    fn placed(cx: &App) -> Vec<(BoardApp, Self)> {
        let place = |rule: AppRule| {
            let app = BoardApp {
                bundle_id: rule.id,
                name: rule.name,
            };
            (app, rule.access)
        };
        control::rules(SettingsStore::get(cx))
            .into_iter()
            .map(place)
            .collect()
    }

    fn place(self, app: &BoardApp, cx: &mut App) {
        let rule = AppRule {
            id: app.bundle_id.clone(),
            name: app.name.clone(),
            access: self,
        };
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

    fn remove(app: &BoardApp, cx: &mut App) {
        let (shown, stored) = (app.bundle_id.clone(), app.bundle_id.clone());
        set(
            cx,
            SETTING,
            move |s| s.annotate_app_rules.retain(|rule| rule.id != shown),
            move |app| {
                control::remove(&app, &stored);
                Ok(())
            },
        );
    }

    fn style_preview(preview: Div, cx: &App) -> Div {
        let p = palette(cx);
        preview.bg(p.background).text_color(p.text)
    }

    fn refuses(self, app: &BoardApp) -> Option<SharedString> {
        (self == Self::Always && !control::can_save(&app.bundle_id)).then(|| t("mcp.apps.refused"))
    }
}
