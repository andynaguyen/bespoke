use gpui::{
    AnyElement, App, FontWeight, ImageSource, Resource, SharedString, div, img, prelude::*, px,
};

use super::super::agent_access::{self, AgentAccess};
use super::super::annotate::icon_button;
use super::heading;
use crate::i18n::t;
use crate::settings::McpReach;
use crate::ui::components::{Button, RowDirection, SettingContainer, SettingsGroup, Typography};
use crate::ui::theme::{Alpha, palette, radius};

const SAMPLE: &str = "collaborate-sample.svg";
const SAMPLE_SIZE: [f32; 2] = [320., 200.];

fn copy_prompt() -> Button {
    icon_button("collaborate-copy-prompt", "copy", t("common.copy"))
        .on_click(|_, _, cx| agent_access::copy(Ok(t("collaborate.prompt").to_string()), cx))
}

fn page(children: Vec<AnyElement>, cx: &App) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(5.))
        .text_color(palette(cx).text)
        .children(children)
}

fn description(text: SharedString, cx: &App) -> AnyElement {
    div()
        .text_px(13.)
        .text_color(palette(cx).mid_gray)
        .child(text)
        .into_any_element()
}

pub fn access_description(access: &AgentAccess, cx: &App) -> SharedString {
    match agent_access::reach(cx) {
        McpReach::Off => t("collaborate.setup.accessDescription"),
        reach => access.description(reach),
    }
}

pub fn empty(cx: &App) -> impl IntoElement {
    let p = palette(cx);
    let frames = (1..=3).map(|number| {
        div()
            .w(px(150.))
            .h(px(94.))
            .rounded(px(12.))
            .border_1()
            .border_dashed()
            .border_color(p.text.a(0.2))
            .bg(p.card)
            .flex()
            .items_center()
            .justify_center()
            .text_px(13.)
            .text_color(p.mid_gray)
            .child(number.to_string())
    });
    let prompt = div()
        .mt(px(14.))
        .py(px(6.))
        .pl(px(14.))
        .pr(px(6.))
        .flex()
        .row_dir()
        .items_center()
        .gap(px(12.))
        .rounded(radius::CARD)
        .border_1()
        .border_color(p.line)
        .bg(p.card)
        .text_px(13.)
        .child(t("collaborate.prompt"))
        .child(copy_prompt());
    page(
        vec![
            div()
                .pt_16()
                .pb(px(16.))
                .flex()
                .row_dir()
                .gap(px(12.))
                .children(frames)
                .into_any_element(),
            heading(t("collaborate.empty.title")).into_any_element(),
            description(t("collaborate.empty.description"), cx),
            prompt.into_any_element(),
        ],
        cx,
    )
}

pub fn steps(access: &AgentAccess, cx: &App) -> impl IntoElement {
    let p = palette(cx);
    let reach = agent_access::reach(cx);
    let off = reach == McpReach::Off;
    let waiting = !access.can_copy(reach);
    let step = |number: usize, dimmed: bool, row: SettingContainer| {
        div()
            .w_full()
            .flex()
            .row_dir()
            .items_center()
            .pl(px(12.))
            .child(
                div()
                    .size(px(24.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(p.text.a(0.08))
                    .text_px(12.)
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(dimmed, |el| el.opacity(0.5))
                    .child(number.to_string()),
            )
            .child(div().flex_1().min_w_0().child(row.disabled(dimmed)))
    };
    let [width, height] = SAMPLE_SIZE;
    page(
        vec![
            div()
                .mb(px(12.))
                .w(px(width))
                .h(px(height))
                .rounded(px(12.))
                .overflow_hidden()
                .border_1()
                .border_color(p.line)
                .child(
                    img(ImageSource::Resource(Resource::Embedded(SAMPLE.into())))
                        .w(px(width))
                        .h(px(height))
                        .rounded(px(12.)),
                )
                .into_any_element(),
            heading(t("collaborate.setup.title")).into_any_element(),
            description(t("collaborate.setup.description"), cx),
            div()
                .mt(px(14.))
                .w_full()
                .child(
                    SettingsGroup::new()
                        .child(step(
                            1,
                            false,
                            SettingContainer::new(t("collaborate.setup.access"))
                                .description(access_description(access, cx))
                                .child(agent_access::reach_control("collaborate-reach", cx)),
                        ))
                        .child(step(
                            2,
                            off,
                            SettingContainer::new(t("collaborate.setup.agent"))
                                .description(t("collaborate.setup.agentDescription"))
                                .child(
                                    div()
                                        .flex()
                                        .row_dir()
                                        .gap_2()
                                        .child(
                                            agent_access::claude_button("collaborate-copy-claude")
                                                .disabled(waiting),
                                        )
                                        .child(
                                            agent_access::codex_button("collaborate-copy-codex")
                                                .disabled(waiting),
                                        ),
                                ),
                        ))
                        .child(step(
                            3,
                            off,
                            SettingContainer::new(t("collaborate.setup.ask"))
                                .description(t("collaborate.prompt"))
                                .child(copy_prompt().disabled(off)),
                        )),
                )
                .into_any_element(),
        ],
        cx,
    )
}
