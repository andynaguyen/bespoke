use gpui::{
    Bounds, Context, Entity, FontWeight, Modifiers, MouseButton, MouseDownEvent,
    NavigationDirection, Pixels, SharedString, Window, canvas, div, prelude::*, px,
};

use crate::app_handle::{AppEvent, AppHandle};
use crate::i18n::{t, t_or, t_with};
use crate::shortcut::handy_keys::FrontendKeyEvent;
use crate::ui::clay::Clay;
use crate::ui::components::{
    KeyboardFocus, RowDirection, SettingContainer, Tooltip, Typography, icon, reset_button,
};
use crate::ui::event_bus::event_bus;
use crate::ui::keyboard::format_key_combination;
use crate::ui::stores::SettingsStore;
use crate::ui::theme::{Alpha, mix, palette};
use crate::ui::toast;

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Current,
    Extra { replacing: String },
    NewExtra,
}

pub struct ShortcutInput {
    binding_id: String,
    store: Entity<SettingsStore>,
    recording: bool,
    target: Target,
    current: String,
    original: String,
    keyed: String,
    modifier_only: String,
    committing: bool,
    chip: Bounds<Pixels>,
}

fn mouse_shortcut(button: MouseButton, modifiers: &Modifiers) -> Option<String> {
    let name = match button {
        MouseButton::Left => "mouseleft",
        MouseButton::Middle => "mousemiddle",
        MouseButton::Right => "mouseright",
        MouseButton::Navigate(NavigationDirection::Back) => "mousex1",
        MouseButton::Navigate(NavigationDirection::Forward) => "mousex2",
    };
    let modified = modifiers.control || modifiers.alt || modifiers.shift || modifiers.platform;
    if matches!(button, MouseButton::Left | MouseButton::Right) && !modified {
        return None;
    }
    let mut parts = Vec::new();
    if modifiers.control {
        parts.push("ctrl");
    }
    if modifiers.alt {
        parts.push("alt");
    }
    if modifiers.shift {
        parts.push("shift");
    }
    if modifiers.platform {
        parts.push("super");
    }
    parts.push(name);
    Some(parts.join("+"))
}

impl ShortcutInput {
    pub fn new(binding_id: &str, cx: &mut Context<Self>) -> Self {
        let store = SettingsStore::global(cx);
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&event_bus(cx), |this, _, event: &AppEvent, cx| {
            if event.name == "handy-keys-event"
                && let Some(key_event) = event.parse::<FrontendKeyEvent>()
            {
                this.on_handy_keys_event(key_event, cx);
            }
        })
        .detach();
        cx.on_release(|this, _| {
            if this.recording && !this.committing {
                this.stop_backend_recording();
            }
        })
        .detach();
        Self {
            binding_id: binding_id.to_string(),
            store,
            recording: false,
            target: Target::Current,
            current: String::new(),
            original: String::new(),
            keyed: String::new(),
            modifier_only: String::new(),
            committing: false,
            chip: Bounds::default(),
        }
    }

    fn app() -> AppHandle {
        AppHandle::global().clone()
    }

    /// Records the next shortcut through the key tap, which sees keys that other apps and
    /// macOS would otherwise take.
    fn start(&mut self, target: Target, cx: &mut Context<Self>) {
        if self.recording {
            return;
        }
        self.committing = false;
        self.original = match &target {
            Target::Current => self
                .store
                .read(cx)
                .settings
                .bindings
                .get(&self.binding_id)
                .map(|b| b.current_binding.clone())
                .unwrap_or_default(),
            Target::Extra { replacing } => replacing.clone(),
            Target::NewExtra => String::new(),
        };

        if let Err(error) = crate::shortcut::handy_keys::start_handy_keys_recording(Self::app()) {
            if error.contains("secure-input-active") {
                toast::error(t("secureInput.recorderBlocked"), cx);
            } else {
                toast::error(
                    t_with("settings.general.shortcut.errors.set", &[("error", &error)]),
                    cx,
                );
            }
            return;
        }
        self.recording = true;
        self.target = target;
        self.current.clear();
        self.keyed.clear();
        self.modifier_only.clear();
        cx.notify();
    }

    fn stop_backend_recording(&self) {
        if let Err(e) = crate::shortcut::handy_keys::stop_handy_keys_recording(Self::app()) {
            log::error!("{e}");
        }
    }

    fn reset_state(&mut self, cx: &mut Context<Self>) {
        self.recording = false;
        self.target = Target::Current;
        self.current.clear();
        self.keyed.clear();
        self.modifier_only.clear();
        self.original.clear();
        cx.notify();
    }

    fn commit(&mut self, keys: String, cx: &mut Context<Self>) {
        if self.committing {
            return;
        }
        self.committing = true;
        let previous = match &self.target {
            Target::Current => None,
            Target::Extra { replacing } => Some(Some(replacing.clone())),
            Target::NewExtra => Some(None),
        };
        if let Some(previous) = previous {
            let id = self.binding_id.clone();
            self.store.update(cx, |s, cx| {
                s.set_extra_binding(
                    id,
                    previous,
                    keys,
                    |result, cx| {
                        if let Err(error) = result {
                            toast::error(
                                t_with(
                                    "settings.general.shortcut.errors.set",
                                    &[("error", &error)],
                                ),
                                cx,
                            );
                        }
                    },
                    cx,
                )
            });
            self.stop_backend_recording();
            self.reset_state(cx);
            return;
        }
        let original = self.original.clone();
        let id = self.binding_id.clone();
        let store = self.store.clone();
        self.store.update(cx, |s, cx| {
            s.update_binding(
                id.clone(),
                keys,
                move |result, cx| {
                    if let Err(error) = result {
                        toast::error(
                            t_with("settings.general.shortcut.errors.set", &[("error", &error)]),
                            cx,
                        );
                        if !original.is_empty() {
                            store.update(cx, |s, cx| {
                                s.update_binding(
                                    id,
                                    original,
                                    |result, cx| {
                                        if result.is_err() {
                                            toast::error(
                                                t("settings.general.shortcut.errors.reset"),
                                                cx,
                                            );
                                        }
                                    },
                                    cx,
                                )
                            });
                        }
                    }
                },
                cx,
            )
        });
        self.stop_backend_recording();
        self.reset_state(cx);
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.recording || self.committing {
            return;
        }
        self.committing = true;
        self.stop_backend_recording();
        if self.target == Target::Current && !self.original.is_empty() {
            let original = self.original.clone();
            let id = self.binding_id.clone();
            self.store.update(cx, |s, cx| {
                s.update_binding(
                    id,
                    original,
                    |result, cx| {
                        if result.is_err() {
                            toast::error(t("settings.general.shortcut.errors.restore"), cx);
                        }
                    },
                    cx,
                )
            });
        }
        self.reset_state(cx);
    }

    fn on_handy_keys_event(&mut self, event: FrontendKeyEvent, cx: &mut Context<Self>) {
        if !self.recording || self.committing {
            return;
        }
        if event.is_key_down && !event.hotkey_string.is_empty() {
            if event.key.is_some() {
                self.keyed = event.hotkey_string.clone();
            } else {
                self.modifier_only = event.hotkey_string.clone();
            }
            self.current = event.hotkey_string;
            cx.notify();
        } else if !event.is_key_down && event.key.is_some() {
            // The main key was released: commit the keyed combo. Never fall
            // back to a modifier-only capture here (issue #1578).
            let keys = if self.keyed.is_empty() {
                event.hotkey_string
            } else {
                self.keyed.clone()
            };
            if !keys.is_empty() {
                self.commit(keys, cx);
            }
        } else if !event.is_key_down && event.key.is_none() && event.modifiers.is_empty() {
            let primary_button = self
                .keyed
                .rsplit('+')
                .next()
                .is_some_and(|last| last == "mouseleft" || last == "mouseright");
            if primary_button {
                self.commit(self.keyed.clone(), cx);
            } else if self.keyed.is_empty() && !self.modifier_only.is_empty() {
                self.commit(self.modifier_only.clone(), cx);
            }
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if !self.recording {
            return;
        }
        let shortcut = mouse_shortcut(event.button, &event.modifiers);
        let keyed_has_mouse = self.keyed.split('+').any(|k| k.starts_with("mouse"));
        let key_tap_records_it = shortcut.is_some() || keyed_has_mouse;
        if self.committing || key_tap_records_it {
            return;
        }
        if event.button == MouseButton::Left && !self.chip.contains(&event.position) {
            self.cancel(cx);
        }
    }

    fn render_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let store = self.store.read(cx);
        let Some(binding) = store.settings.bindings.get(&self.binding_id).cloned() else {
            return div().into_any_element();
        };
        let updating = store.is_updating(&format!("binding_{}", self.binding_id));
        let title = t_or(
            &format!(
                "settings.general.shortcut.bindings.{}.name",
                self.binding_id
            ),
            &binding.name,
        );
        let description = t_or(
            &format!(
                "settings.general.shortcut.bindings.{}.description",
                self.binding_id
            ),
            &binding.description,
        );

        let removable = binding.keys().count() > 1;
        let mut chips: Vec<gpui::AnyElement> = binding
            .keys()
            .enumerate()
            .map(|(index, key)| {
                let target = match index {
                    0 => Target::Current,
                    _ => Target::Extra {
                        replacing: key.to_string(),
                    },
                };
                if self.recording && self.target == target {
                    self.recording_chip(index, cx)
                } else {
                    self.shortcut_chip(index, key, target, removable, cx)
                }
            })
            .collect();

        let row = SettingContainer::new(title).description(description);
        if !crate::settings::allows_extra_bindings(&self.binding_id) {
            let id = self.binding_id.clone();
            let store = self.store.clone();
            return row
                .child(
                    div()
                        .flex()
                        .row_dir()
                        .items_center()
                        .gap_1()
                        .children(chips)
                        .child(reset_button(
                            SharedString::from(format!("reset-{}", self.binding_id)),
                            updating,
                            move |_, _, cx| {
                                let id = id.clone();
                                store.update(cx, |s, cx| s.reset_binding(id, cx));
                            },
                            cx,
                        )),
                )
                .into_any_element();
        }

        if self.recording && self.target == Target::NewExtra {
            chips.push(self.recording_chip(chips.len(), cx));
        } else if chips.len() < crate::settings::MAX_SHORTCUTS_PER_BINDING {
            chips.push(self.add_link(updating, cx));
        }
        let column = div().flex().flex_col().gap(px(6.));
        let column = if crate::i18n::is_rtl() {
            column.items_start()
        } else {
            column.items_end()
        };
        row.top_aligned(true)
            .child(column.children(chips))
            .into_any_element()
    }

    fn chip(&self, index: usize) -> gpui::Stateful<gpui::Div> {
        div()
            .id(SharedString::from(match index {
                0 => format!("shortcut-{}", self.binding_id),
                _ => format!("shortcut-{}-{index}", self.binding_id),
            }))
            .h(px(26.))
            .px(px(9.))
            .flex()
            .row_dir()
            .items_center()
            .text_px(12.5)
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
    }

    fn shortcut_chip(
        &self,
        index: usize,
        key: &str,
        target: Target,
        removable: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let p = palette(cx);
        let remove = removable.then(|| self.remove_button(index, key.to_string(), cx));
        let has_remove = remove.is_some();
        self.chip(index)
            .muted_clay(p.clay, 26., px(6.), p.is_dark)
            .hover(|s| s.bg(mix(p.clay, p.text, 0.05)))
            .cursor_pointer()
            .keyboard_focus(cx)
            .when(has_remove, |chip| chip.pr(px(3.)).gap(px(3.)))
            .on_click(cx.listener(move |this, _, _, cx| this.start(target.clone(), cx)))
            .child(format_key_combination(key))
            .children(remove)
            .into_any_element()
    }

    fn remove_button(&self, index: usize, key: String, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let id = self.binding_id.clone();
        let store = self.store.clone();
        div()
            .id(SharedString::from(format!(
                "remove-shortcut-{}-{index}",
                self.binding_id
            )))
            .size(px(18.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(p.text.a(0.5))
            .hover(|s| s.bg(p.mid_gray.a(0.2)).text_color(p.text))
            .cursor_pointer()
            .keyboard_focus(cx)
            .tooltip(|_, cx| Tooltip::text(t("settings.general.shortcut.remove"), cx))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let (id, key) = (id.clone(), key.clone());
                store.update(cx, |s, cx| {
                    s.remove_shortcut(
                        id,
                        key,
                        |result, cx| {
                            if let Err(error) = result {
                                toast::error(
                                    t_with(
                                        "settings.general.shortcut.errors.remove",
                                        &[("error", &error)],
                                    ),
                                    cx,
                                );
                            }
                        },
                        cx,
                    )
                });
            })
            .child(icon("x").size(px(11.)))
            .into_any_element()
    }

    fn add_link(&self, disabled: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        div()
            .id(SharedString::from(format!(
                "add-shortcut-{}",
                self.binding_id
            )))
            .flex()
            .row_dir()
            .items_center()
            .gap(px(3.))
            .px(px(2.))
            .rounded(px(4.))
            .text_px(12.)
            .text_color(p.accent)
            .when(disabled, |el| el.opacity(0.5).cursor_not_allowed())
            .when(!disabled, |el| {
                el.cursor_pointer()
                    .keyboard_focus(cx)
                    .hover(|s| s.text_color(mix(p.accent, p.text, 0.25)))
                    .on_click(cx.listener(|this, _, _, cx| this.start(Target::NewExtra, cx)))
            })
            .child(icon("plus").size(px(12.)))
            .child(t("settings.general.shortcut.add"))
            .into_any_element()
    }

    fn recording_chip(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let p = palette(cx);
        let text: SharedString = if self.current.is_empty() {
            t("settings.general.shortcut.pressKeysOrMouse")
        } else {
            format_key_combination(&self.current).into()
        };
        let chip = self
            .chip(index)
            .rounded(px(6.))
            .bg(p.background)
            .border_1()
            .border_color(p.accent)
            .shadow(vec![gpui::BoxShadow {
                color: p.accent.a(0.15),
                offset: gpui::point(gpui::px(0.), gpui::px(0.)),
                blur_radius: gpui::px(0.),
                spread_radius: gpui::px(2.),
            }])
            .child(text);

        let entity = cx.entity().downgrade();
        let paint_entity = entity.clone();
        let tracker = canvas(
            move |bounds, _, cx| {
                let _ = entity.update(cx, |this, _| this.chip = bounds);
            },
            move |_, _, window, _| {
                let down = paint_entity.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        let _ = down.update(cx, |this, cx| this.on_mouse_down(event, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();

        div()
            .relative()
            .child(chip)
            .child(tracker)
            .into_any_element()
    }
}

impl Render for ShortcutInput {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_row(cx)
    }
}
