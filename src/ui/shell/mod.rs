mod banners;
mod inspector;
mod sidebar;
mod toolbar;

use gpui::{
    AnyView, App, Context, Entity, FocusHandle, Focusable, FontWeight, ScrollHandle, SharedString,
    Window, div, point, prelude::*, px, rems,
};
use gpui_component::scroll::ScrollableElement;

use crate::annotate::collaborate;
use crate::app_handle::AppEvent;
use crate::i18n::{t, t_with};
use crate::managers::transcription::ModelStateEvent;
use crate::settings::TourProgress;
use crate::ui::components::{KeyboardFocus, RowDirection};
use crate::ui::event_bus::event_bus;
use crate::ui::glass::{GlassSpec, GlassStyle, glass_with};
#[cfg(debug_assertions)]
use crate::ui::onboarding::tour::CoachPreview;
use crate::ui::onboarding::{
    AccessibilityOnboarding, KeycapCoach, ModelOnboarding, OnboardingPreview,
};
use crate::ui::pages::{self, PageHandle, PageLayout};
use crate::ui::popup::DialogWindow;
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{Alpha, palette, radius};
use crate::ui::toast;
use crate::ui::whats_new::WhatsNewGate;

use banners::{AccessibilityBanner, SecureInputWarning};
pub use inspector::inspector;
pub use sidebar::{logo, nav_row};
pub use toolbar::Toolbar;

#[derive(Clone)]
struct OpenDialog {
    view: AnyView,
    window: DialogWindow,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Dictate,
    Dictionary,
    Stats,
    Models,
    Annotate,
    Collaborate,
    Mcp,
    Debug,
}

impl Section {
    pub const PRIMARY: &[Section] = &[
        Section::Dictate,
        Section::Annotate,
        Section::Collaborate,
        Section::Dictionary,
        Section::Stats,
        Section::Mcp,
        Section::Models,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            Section::Dictate => "sidebar.dictate",
            Section::Dictionary => "sidebar.dictionary",
            Section::Stats => "sidebar.stats",
            Section::Models => "sidebar.models",
            Section::Annotate => "sidebar.annotate",
            Section::Collaborate => "sidebar.collaborate",
            Section::Mcp => "sidebar.mcp",
            Section::Debug => "sidebar.debug",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Section::Dictate => "nav-mic",
            Section::Dictionary => "nav-book-a",
            Section::Stats => "nav-chart-no-axes-column",
            Section::Models => "nav-cpu",
            Section::Annotate => "nav-pen-line",
            Section::Collaborate => "nav-messages-square",
            Section::Mcp => "nav-bot",
            Section::Debug => "nav-flask-conical",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OnboardingStep {
    Accessibility,
    Model,
    Coach,
    Done,
}

pub const TITLEBAR_HEIGHT: f32 = 28.;

pub struct MainWindow {
    onboarding: Option<AnyView>,
    preview: Option<AnyView>,
    section: Section,
    page: PageHandle,
    scroll: ScrollHandle,
    focus: FocusHandle,
    accessibility_banner: Entity<AccessibilityBanner>,
    secure_input_warning: Entity<SecureInputWarning>,
    _whats_new: Entity<WhatsNewGate>,
    dialog: Option<OpenDialog>,
    previous_focus: Option<FocusHandle>,
    collaborating: bool,
}

impl MainWindow {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = SettingsStore::global(cx);
        cx.observe(&settings, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&event_bus(cx), |this, _, event: &AppEvent, cx| {
            this.handle_event(event, cx)
        })
        .detach();
        cx.observe_window_appearance(window, |_, window, cx| {
            crate::ui::theme::system_appearance_changed(window, cx);
        })
        .detach();
        cx.observe_window_activation(window, Self::hand_keys_to_open_dialog)
            .detach();
        cx.spawn(async move |this, cx| {
            let mut changes = collaborate::changes();
            while changes.changed().await.is_ok() {
                let updated = this.update(cx, |this, cx| {
                    let collaborating = collaborate::is_running();
                    if this.collaborating != collaborating {
                        this.collaborating = collaborating;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        let step = initial_onboarding_step(cx);
        #[cfg(debug_assertions)]
        let step = if crate::ui::dev_snapshot::requested() {
            OnboardingStep::Done
        } else {
            step
        };
        if step == OnboardingStep::Accessibility {
            cx.defer(crate::ui::show_main_window);
        }
        let focus = cx.focus_handle();
        focus.focus(window);

        let mut this = Self {
            onboarding: None,
            preview: None,
            section: Section::Dictate,
            page: pages::build(Section::Dictate, window, cx),
            scroll: ScrollHandle::new(),
            focus,
            accessibility_banner: cx.new(|_| AccessibilityBanner::new()),
            secure_input_warning: cx.new(SecureInputWarning::new),
            _whats_new: cx.new(|cx| WhatsNewGate::new(window, cx)),
            dialog: None,
            previous_focus: None,
            collaborating: collaborate::is_running(),
        };
        this.enter_step(step, window, cx);
        this
    }

    fn enter_step(&mut self, step: OnboardingStep, window: &mut Window, cx: &mut Context<Self>) {
        self.onboarding = match step {
            OnboardingStep::Accessibility => {
                let weak = cx.entity().downgrade();
                Some(
                    cx.new(|cx| {
                        AccessibilityOnboarding::new(
                            false,
                            move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.enter_step(OnboardingStep::Done, window, cx);
                                });
                            },
                            window,
                            cx,
                        )
                    })
                    .into(),
                )
            }
            OnboardingStep::Model => {
                let weak = cx.entity().downgrade();
                Some(
                    cx.new(|cx| {
                        ModelOnboarding::new(
                            false,
                            move |window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.enter_step(OnboardingStep::Coach, window, cx);
                                });
                            },
                            window,
                            cx,
                        )
                    })
                    .into(),
                )
            }
            OnboardingStep::Coach => {
                let tour = SettingsStore::get(cx).onboarding_tour;
                let finished = cx.entity().downgrade();
                let pick = finished.clone();
                Some(
                    cx.new(|cx| {
                        KeycapCoach::new(
                            tour,
                            move |window, cx| {
                                let _ = finished.update(cx, |this, cx| {
                                    this.enter_step(OnboardingStep::Done, window, cx);
                                });
                            },
                            move |window, cx| {
                                let _ = pick.update(cx, |this, cx| {
                                    this.enter_step(OnboardingStep::Model, window, cx);
                                });
                            },
                            window,
                            cx,
                        )
                    })
                    .into(),
                )
            }
            OnboardingStep::Done => {
                Self::run_post_onboarding_init(cx);
                None
            }
        };
        cx.notify();
    }

    fn run_post_onboarding_init(cx: &mut Context<Self>) {
        crate::commands::initialize_input();
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.refresh_audio_devices(cx);
            store.refresh_output_devices(cx);
        });
    }

    pub fn select_section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.section != section {
            crate::ui::hover_card::hide(cx);
            self.section = section;
            self.page = pages::build(section, window, cx);
        }
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub fn preview_onboarding(
        &mut self,
        preview: OnboardingPreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preview = Some(match preview {
            OnboardingPreview::Accessibility => cx
                .new(|cx| AccessibilityOnboarding::new(true, |_, _| {}, window, cx))
                .into(),
            OnboardingPreview::Model => cx
                .new(|cx| ModelOnboarding::new(true, |_, _| {}, window, cx))
                .into(),
            OnboardingPreview::Coach(state) => cx.new(|cx| KeycapCoach::preview(state, cx)).into(),
        });
        cx.notify();
    }

    #[cfg(debug_assertions)]
    pub fn dev_navigate(&mut self, page: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (page, scroll) = page.split_once('@').unwrap_or((page, ""));
        let (name, detail) = page.split_once(':').unwrap_or((page, ""));
        self.preview = None;
        if name != "settings" && self.dialog.is_some() {
            self.close_dialog(window, cx);
        }
        let section = match name {
            "onboarding" => {
                let preview = match detail.strip_prefix("coach-") {
                    Some(state) => OnboardingPreview::Coach(CoachPreview::parse(state)),
                    None if detail == "model" => OnboardingPreview::Model,
                    None => OnboardingPreview::Accessibility,
                };
                self.preview_onboarding(preview, window, cx);
                return;
            }
            "dictionary" => Section::Dictionary,
            "stats" => Section::Stats,
            "models" => Section::Models,
            "annotate" => Section::Annotate,
            "sessions" => Section::Collaborate,
            "mcp" => Section::Mcp,
            "debug" => Section::Debug,
            "settings" => {
                let section = pages::settings::SettingsSection::from_id(detail);
                let offset = scroll.parse::<f32>().ok();
                window.defer(cx, move |window, cx| {
                    pages::settings::open(section, window, cx);
                    if let Some(offset) = offset {
                        pages::settings::SettingsDialog::dev_scroll(offset, cx);
                    }
                });
                return;
            }
            _ => Section::Dictate,
        };
        self.select_section(section, window, cx);
        if !detail.is_empty() {
            pages::select_tab(&self.page.view, detail, window, cx);
        }
        if let Ok(offset) = scroll.parse::<f32>() {
            self.scroll.set_offset(gpui::point(px(0.), px(-offset)));
        }
    }

    fn exit_preview(&mut self, cx: &mut Context<Self>) {
        self.preview = None;
        cx.notify();
    }

    pub fn open_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Window, &mut App) -> AnyView + 'static,
    ) {
        if let Some(dialog) = self.dialog.take() {
            dialog.window.close(cx);
        }
        self.previous_focus = window.focused(cx);
        let built = std::rc::Rc::new(std::cell::Cell::new(None));
        let slot = built.clone();
        self.dialog = DialogWindow::open(
            window,
            move |window, cx| {
                let view = build(window, cx);
                slot.set(Some(view.clone()));
                view
            },
            cx,
        )
        .and_then(|dialog_window| {
            Some(OpenDialog {
                view: built.take()?,
                window: dialog_window,
            })
        });
        cx.notify();
    }

    /// The open dialog, when it is a `T`.
    pub fn dialog<T: 'static>(&self) -> Option<Entity<T>> {
        self.dialog.as_ref()?.view.clone().downcast::<T>().ok()
    }

    /// Whether a dialog covers the window.
    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    /// Whether the app shows, rather than onboarding or its preview, so a dialog can go over it.
    pub fn shows_app(&self) -> bool {
        self.onboarding.is_none() && self.preview.is_none()
    }

    fn hand_keys_to_open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.as_ref().filter(|_| window.is_window_active()) {
            dialog.window.take_keys_from_host(cx);
        }
    }

    /// Hands keys back to the open dialog's window.
    pub fn focus_dialog(&self, cx: &App) {
        if let Some(dialog) = &self.dialog {
            dialog.window.focus(cx);
        }
    }

    /// The open dialog's window, for dev snapshots to send keys to.
    #[cfg(debug_assertions)]
    pub fn dialog_window(&self) -> Option<gpui::AnyWindowHandle> {
        Some(self.dialog.as_ref()?.window.handle())
    }

    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            dialog.window.close(cx);
            window.activate_window();
        }
        match self.previous_focus.take() {
            Some(focus) => focus.focus(window),
            None => self.focus.focus(window),
        }
        cx.notify();
    }

    fn handle_event(&mut self, event: &AppEvent, cx: &mut Context<Self>) {
        match event.name.as_str() {
            "recording-error" => {
                let error_type = event.payload.get("error_type").and_then(|v| v.as_str());
                let detail = event.payload.get("detail").and_then(|v| v.as_str());
                match error_type {
                    Some("no_input_device") => toast::error_with(
                        t("errors.noInputDeviceTitle"),
                        t("errors.noInputDevice"),
                        cx,
                    ),
                    _ => toast::error(
                        t_with(
                            "errors.recordingFailed",
                            &[("error", &detail.unwrap_or_default())],
                        ),
                        cx,
                    ),
                }
            }
            "paste-error" => {
                toast::error_with(t("errors.pasteFailedTitle"), t("errors.pasteFailed"), cx)
            }
            "transcription-error" => {
                let detail = event.payload.as_str().unwrap_or_default().to_string();
                toast::error_with(t("errors.transcriptionFailedTitle"), detail, cx)
            }
            "model-state-changed" => {
                if let Some(state) = event.parse::<ModelStateEvent>()
                    && state.event_type == "loading_failed"
                {
                    let model = state
                        .model_name
                        .map(SharedString::from)
                        .unwrap_or_else(|| t("errors.modelLoadFailedUnknown"));
                    toast::show(
                        toast::ToastKind::Error,
                        t_with("errors.modelLoadFailed", &[("model", &model)]),
                        state.error.map(Into::into),
                        cx,
                    );
                }
            }
            crate::updater::STATE_CHANGED => cx.notify(),
            _ => {}
        }
    }

    fn toggle_debug_mode(&mut self, cx: &mut Context<Self>) {
        let store = SettingsStore::global(cx);
        store.update(cx, |store, cx| {
            let enabled = !store.settings.debug_mode;
            store.update(
                "debug_mode",
                |s| s.debug_mode = enabled,
                move |app| crate::shortcut::change_debug_mode_setting(app, enabled),
                cx,
            );
        });
    }

    fn render_app(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let sidebar = sidebar::render(self, cx);
        let rtl = crate::i18n::is_rtl();
        let toolbar = self.page.toolbar(cx);
        let toolbar = toolbar::render(t(self.section.label_key()), toolbar, cx);
        let inspector = self.page.inspector(cx);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .cursor_default()
            .child(glass_with(
                "window",
                GlassSpec {
                    style: GlassStyle::Window,
                    radius: radius::WINDOW,
                    tint: Some(p.surface),
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(rtl, |el| el.flex_row_reverse())
                    .child(sidebar)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_none()
                                    .child(toolbar)
                                    .child(self.accessibility_banner.clone())
                                    .child(self.secure_input_warning.clone()),
                            )
                            .child(self.render_body(cx)),
                    )
                    .children(inspector),
            )
    }

    fn render_body(&self, cx: &App) -> impl IntoElement {
        let page = self.page.view.clone();
        let layout = self.page.layout(cx);
        if layout == PageLayout::Fill {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(page)
                .into_any_element();
        }
        // Centered by a row, where width is the main axis and `max_w` applies
        // before the height is measured. A column with `items_center`
        // measured the height at the unclamped width (Taffy 0.9), so text
        // wrapped onto more lines than measured and the end of the page could
        // not scroll into view.
        let content = div().flex().justify_center().px_6().pt_5().pb_8().child(
            div()
                .w_full()
                .max_w(rems(48.))
                .flex()
                .flex_col()
                .child(page),
        );
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id("content-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            )
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }
}

fn initial_onboarding_step(cx: &App) -> OnboardingStep {
    if SettingsStore::get(cx).onboarding_tour != TourProgress::Done {
        return OnboardingStep::Coach;
    }
    if !crate::ui::platform::accessibility_granted() || !crate::ui::platform::microphone_granted() {
        return OnboardingStep::Accessibility;
    }
    OnboardingStep::Done
}

pub fn close_dialog(window: &mut Window, cx: &mut App) {
    if let Some(main) = crate::ui::main_view(cx) {
        crate::ui::popup::in_host(window, cx, move |window, cx| {
            main.update(cx, |main, cx| main.close_dialog(window, cx))
        });
    }
}

pub fn open_dialog(
    window: &mut Window,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> AnyView + 'static,
) {
    if let Some(main) = crate::ui::main_view(cx) {
        main.update(cx, |main, cx| main.open_dialog(window, cx, build));
    }
}

impl Focusable for MainWindow {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let content = if let Some(preview) = self.preview.clone() {
            div()
                .size_full()
                .relative()
                .child(preview)
                .child(
                    div()
                        .id("exit-preview")
                        .absolute()
                        .top_4()
                        .inset_end(rems(1.))
                        .rounded_lg()
                        .border_1()
                        .border_color(p.mid_gray.a(0.2))
                        .bg(p.background)
                        .px_4()
                        .py_2()
                        .text_size(rems(0.875))
                        .font_weight(FontWeight::MEDIUM)
                        .shadow_lg()
                        .hover(|s| s.bg(p.mid_gray.a(0.1)))
                        .cursor_pointer()
                        .keyboard_focus(cx)
                        .on_click(cx.listener(|this, _, _, cx| this.exit_preview(cx)))
                        .child(t("settings.debug.onboardingPreview.exitButton")),
                )
                .into_any_element()
        } else if let Some(onboarding) = self.onboarding.clone() {
            onboarding.into_any_element()
        } else {
            self.render_app(cx).into_any_element()
        };

        div()
            .id("bespoke-main")
            .key_context("BespokeMain")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .when(
                self.preview.is_some()
                    || self.onboarding.is_some()
                    || !crate::ui::glass::native_available(),
                |el| el.bg(p.shell),
            )
            .text_color(p.text)
            .text_size(px(13.))
            .line_height(px(18.))
            .when(crate::i18n::is_rtl(), |el| el.text_right())
            .on_action(
                cx.listener(|this, _: &crate::ui::ToggleDebugMode, _, cx| {
                    this.toggle_debug_mode(cx)
                }),
            )
            .on_action(cx.listener(|_, _: &crate::ui::OpenSettings, window, cx| {
                window.defer(cx, |window, cx| pages::settings::open(None, window, cx));
            }))
            .capture_key_down(|_, window, cx| {
                crate::ui::components::set_keyboard_modality(true, window, cx)
            })
            .capture_any_mouse_down(|_, window, cx| {
                crate::ui::components::set_keyboard_modality(false, window, cx)
            })
            .on_action(|_: &crate::ui::Minimize, window, _| window.minimize_window())
            .on_action(|_: &crate::ui::CloseWindow, window, cx| {
                crate::ui::hide_main_window(window, cx);
            })
            .child(crate::ui::popup::frame_marker())
            .child(
                div()
                    .id("title-strip")
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(TITLEBAR_HEIGHT))
                    .on_click(|event, window, _| {
                        if event.click_count() == 2 {
                            window.titlebar_double_click();
                        }
                    }),
            )
            .child(content)
            .children(self.dialog.clone().map(|dialog| {
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(gpui::black().a(0.5))
                    .child(
                        gpui::canvas(
                            |_, _, _| {},
                            move |_, _, window, cx| dialog.window.sync(window.bounds(), cx),
                        )
                        .absolute()
                        .size_full(),
                    )
            }))
            .child(crate::ui::toast::toasts(cx))
    }
}
