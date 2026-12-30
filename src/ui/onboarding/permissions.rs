use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Context, SharedString, Task, Window, div, prelude::*, rems};

use super::top_padding;
use crate::i18n::t;
use crate::ui::WindowCallback;
use crate::ui::components::{KeyboardFocus, RowDirection, Spinner, Typography, icon};
use crate::ui::platform::{accessibility_granted, microphone_granted};
use crate::ui::shell::logo;
use crate::ui::theme::{Alpha, palette, tw};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Needed,
    Waiting,
    Granted,
}

pub struct AccessibilityOnboarding {
    preview: bool,
    accessibility: Status,
    microphone: Status,
    on_complete: WindowCallback,
    polling: Option<Task<()>>,
}

impl AccessibilityOnboarding {
    pub fn new(
        preview: bool,
        on_complete: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            preview,
            accessibility: Status::Needed,
            microphone: Status::Needed,
            on_complete: Rc::new(on_complete),
            polling: None,
        };
        if preview {
            return this;
        }
        if accessibility_granted() {
            this.accessibility = Status::Granted;
            crate::commands::initialize_input();
        }
        if microphone_granted() {
            this.microphone = Status::Granted;
        }
        if this.all_granted() {
            this.complete(window, cx);
        }
        this
    }

    fn all_granted(&self) -> bool {
        self.accessibility == Status::Granted && self.microphone == Status::Granted
    }

    fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_complete = self.on_complete.clone();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = cx.update(|window, cx| on_complete(window, cx));
        })
        .detach();
    }

    fn start_polling(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.polling.is_some() {
            return;
        }
        self.polling = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                match this.update_in(cx, |this, window, cx| this.poll(window, cx)) {
                    Ok(false) => {}
                    _ => break,
                }
            }
        }));
    }

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.accessibility != Status::Granted && accessibility_granted() {
            self.accessibility = Status::Granted;
            crate::commands::initialize_input();
        }
        if self.microphone != Status::Granted && microphone_granted() {
            self.microphone = Status::Granted;
        }
        cx.notify();
        if self.all_granted() {
            self.complete(window, cx);
            return true;
        }
        false
    }

    fn grant_accessibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview {
            return;
        }
        crate::ui::platform::request_accessibility();
        self.accessibility = Status::Waiting;
        self.start_polling(window, cx);
        cx.notify();
    }

    fn grant_microphone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview {
            return;
        }
        crate::ui::platform::request_microphone();
        self.microphone = Status::Waiting;
        self.start_polling(window, cx);
        cx.notify();
    }

    fn render_card(
        id: &'static str,
        glyph: &'static str,
        title: SharedString,
        description: SharedString,
        status: Status,
        on_grant: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let action = match status {
            Status::Granted => div()
                .flex()
                .row_dir()
                .items_center()
                .gap_2()
                .text_color(tw::emerald_400())
                .sm_text()
                .child(icon("check").size(rems(1.)))
                .child(t("onboarding.permissions.granted"))
                .into_any_element(),
            Status::Waiting => div()
                .flex()
                .row_dir()
                .items_center()
                .gap_2()
                .text_color(p.text.a(0.5))
                .sm_text()
                .child(Spinner::loader(rems(1.), p.text.a(0.5)))
                .child(t("onboarding.permissions.waiting"))
                .into_any_element(),
            Status::Needed => div()
                .id(id)
                .flex()
                .row_dir()
                .px_4()
                .py_2()
                .rounded_lg()
                .bg(p.accent)
                .hover(|s| s.bg(p.accent.a(0.9)))
                .text_color(p.accent_contrast)
                .sm_text()
                .font_weight(gpui::FontWeight::MEDIUM)
                .cursor_pointer()
                .keyboard_focus(cx)
                .on_click(cx.listener(move |this, _, window, cx| on_grant(this, window, cx)))
                .child(t("onboarding.permissions.grant"))
                .into_any_element(),
        };
        div()
            .w_full()
            .p_4()
            .rounded_lg()
            .bg(gpui::white().a(0.05))
            .border_1()
            .border_color(p.mid_gray.a(0.2))
            .child(
                div()
                    .flex()
                    .row_dir()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .p_3()
                            .rounded_full()
                            .bg(p.mid_gray.a(0.15))
                            .flex_shrink_0()
                            .text_color(p.accent)
                            .child(icon(glyph).size(rems(1.5))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_start()
                            .child(div().font_weight(gpui::FontWeight::MEDIUM).child(title))
                            .child(
                                div()
                                    .sm_text()
                                    .text_color(p.text.a(0.6))
                                    .mb_3()
                                    .child(description),
                            )
                            .child(action),
                    ),
            )
    }
}

impl Render for AccessibilityOnboarding {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        if self.all_granted() {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .child(
                    div()
                        .p_4()
                        .rounded_full()
                        .bg(tw::emerald_500().a(0.2))
                        .text_color(tw::emerald_400())
                        .child(icon("check").size(rems(3.))),
                )
                .child(
                    div()
                        .lg_text()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(t("onboarding.permissions.allGranted")),
                )
                .into_any_element();
        }

        div()
            .id("permissions-onboarding")
            .size_full()
            .overflow_y_scroll()
            .child(
                div()
                    .min_h_full()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_6()
                    .p_6()
                    .pt(top_padding())
                    .child(logo(200., cx))
                    .child(
                        div()
                            .max_w(rems(28.))
                            .w_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .text_center()
                                    .mb_2()
                                    .child(
                                        div()
                                            .xl_text()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .mb_2()
                                            .child(t("onboarding.permissions.title")),
                                    )
                                    .child(
                                        div()
                                            .text_color(p.text.a(0.7))
                                            .child(t("onboarding.permissions.description")),
                                    ),
                            )
                            .child(Self::render_card(
                                "grant-microphone",
                                "mic",
                                t("onboarding.permissions.microphone.title"),
                                t("onboarding.permissions.microphone.description"),
                                self.microphone,
                                Self::grant_microphone,
                                cx,
                            ))
                            .child(Self::render_card(
                                "grant-accessibility",
                                "keyboard",
                                t("onboarding.permissions.accessibility.title"),
                                t("onboarding.permissions.accessibility.description"),
                                self.accessibility,
                                Self::grant_accessibility,
                                cx,
                            )),
                    ),
            )
            .into_any_element()
    }
}
