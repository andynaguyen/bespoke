use gpui::{Context, Entity, Focusable, Subscription, Task, Window, div, prelude::*, px};
use gpui_component::input::{InputEvent, InputState};

use super::rows;
use crate::i18n::t;
use crate::settings::AgentColor;
use crate::ui::components::{
    KeyboardFocus, RowDirection, SettingContainer, TextField, reset_button,
};
use crate::ui::platform::color_panel::ColorPanel;
use crate::ui::stores::SettingsStore;
use crate::ui::theme::palette;

const SWATCH: f32 = 28.;
const FIELD: f32 = 88.;

/// The row that sets the agent's color: a hex field, and a swatch that opens the color wheel.
pub struct AgentColorRow {
    hex: Entity<InputState>,
    panel: Option<ColorPanel>,
    picked: flume::Sender<AgentColor>,
    _save_picked: Task<()>,
    _subscriptions: [Subscription; 2],
}

impl AgentColorRow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let color = current(cx);
        let hex = cx.new(|cx| InputState::new(window, cx).default_value(color.to_string()));
        let (picked, colors) = flume::unbounded();
        let save_picked = cx.spawn(async move |this, cx| {
            while let Ok(first) = colors.recv_async().await {
                let newest = colors.try_iter().last().unwrap_or(first);
                if this.update(cx, |_, cx| save(newest, cx)).is_err() {
                    break;
                }
            }
        });
        let subscriptions = [
            cx.observe_in(&SettingsStore::global(cx), window, |this, _, window, cx| {
                if !this.is_typing(window, cx) {
                    this.show_saved(window, cx);
                }
                cx.notify();
            }),
            cx.subscribe_in(&hex, window, |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change if this.is_typing(window, cx) => this.save_typed(cx),
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        this.show_saved(window, cx);
                    }
                    _ => {}
                }
                cx.notify();
            }),
        ];
        Self {
            hex,
            panel: None,
            picked,
            _save_picked: save_picked,
            _subscriptions: subscriptions,
        }
    }

    fn is_typing(&self, window: &Window, cx: &Context<Self>) -> bool {
        // The field keeps its focus while the color panel has the keys.
        window.is_window_active() && self.hex.read(cx).focus_handle(cx).is_focused(window)
    }

    fn typed(&self, cx: &Context<Self>) -> Option<AgentColor> {
        self.hex.read(cx).value().parse().ok()
    }

    fn save_typed(&self, cx: &mut Context<Self>) {
        if let Some(color) = self.typed(cx) {
            self.save_and_show_in_panel(color, cx);
        }
    }

    fn save_and_show_in_panel(&self, color: AgentColor, cx: &mut Context<Self>) {
        save(color, cx);
        if let Some(panel) = &self.panel {
            panel.show_color(color);
        }
    }

    fn show_saved(&self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = current(cx).to_string();
        if self.hex.read(cx).value().as_ref() != saved {
            self.hex
                .update(cx, |hex, cx| hex.set_value(saved, window, cx));
        }
    }

    pub fn close_panel(&mut self) {
        self.panel = None;
    }

    fn open_panel(&mut self, cx: &mut Context<Self>) {
        let color = current(cx);
        if let Some(panel) = &self.panel {
            panel.show_color(color);
            panel.bring_forward();
            return;
        }
        let picked = self.picked.clone();
        let changed = move |color| {
            let _ = picked.send(color);
        };
        self.panel = ColorPanel::open(color, changed, cx);
    }
}

fn current(cx: &gpui::App) -> AgentColor {
    SettingsStore::get(cx).collaborate_agent_color
}

fn save(color: AgentColor, cx: &mut gpui::App) {
    if color != current(cx) {
        rows::save(cx, "collaborate_agent_color", move |s| {
            s.collaborate_agent_color = color
        });
    }
}

impl Render for AgentColorRow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let color = current(cx);
        let invalid = self.is_typing(window, cx) && self.typed(cx).is_none();
        let reset = (color != AgentColor::default()).then(|| {
            reset_button(
                "agent-color-reset",
                false,
                cx.listener(|this, _, window, cx| {
                    this.save_and_show_in_panel(AgentColor::default(), cx);
                    this.show_saved(window, cx);
                }),
                cx,
            )
        });
        let swatch = div()
            .id("agent-color-swatch")
            .flex_none()
            .size(px(SWATCH))
            .rounded(px(8.))
            .border_1()
            .border_color(palette(cx).line)
            .bg(gpui::rgb(color.rgb()))
            .cursor_pointer()
            .keyboard_focus(cx)
            .on_click(cx.listener(|this, _, _, cx| this.open_panel(cx)));
        SettingContainer::new(t("collaborate.agentColor.title"))
            .description(t("collaborate.agentColor.description"))
            .child(
                div()
                    .flex()
                    .row_dir()
                    .items_center()
                    .gap(px(8.))
                    .children(reset)
                    .child(TextField::new(&self.hex).invalid(invalid).w(px(FIELD)))
                    .child(swatch),
            )
    }
}
