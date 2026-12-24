use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, Bounds, Context, Div, Entity, Global, Pixels,
    SharedString, Size, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowKind, WindowOptions, canvas, div, prelude::*, px, size,
};
use gpui_component::Root;

use super::glass::{GlassStyle, glass};
use super::theme::palette;

type Builder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

const START_SIZE: (f32, f32) = (480., 640.);
const EDGE_MARGIN: f32 = 8.;
const HOST_VISIBILITY_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Placement {
    Below { gap: Pixels, end: bool },
    At,
    BottomRight { margin: Pixels },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PopupWindow {
    ChildOfMain,
    UnrecordedOverlay,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spec {
    pub placement: Placement,
    pub width: Option<Pixels>,
    pub frame_radius: Option<Pixels>,
    pub interactive: bool,
    pub window: PopupWindow,
}

pub fn popovers_hidden(cx: &App) -> bool {
    super::main_view(cx).is_some_and(|main| main.read(cx).has_dialog())
}

pub fn hosts(window: &Window, cx: &App) -> bool {
    super::main_window(cx)
        .is_some_and(|handle| handle.window_id() == window.window_handle().window_id())
}

pub fn in_host(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Window, &mut App)) {
    match super::main_window(cx) {
        Some(handle) if handle.window_id() != window.window_handle().window_id() => {
            let _ = handle.update(cx, |_, window, cx| f(window, cx));
        }
        _ => f(window, cx),
    }
}

pub fn surface(id: impl Into<SharedString>, radius: Pixels) -> Div {
    div()
        .relative()
        .rounded(radius)
        .child(glass(id, GlassStyle::Regular, radius))
}

pub fn anchor(
    id: impl Into<SharedString>,
    spec: Spec,
    content: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
) -> impl IntoElement {
    let id = id.into();
    let content: Builder = Rc::new(content);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let host = global_bounds(window);
            let anchor = Bounds::new(host.origin + bounds.origin, bounds.size);
            let popups = cx.default_global::<Popups>();
            let frame = popups.frame;
            if let Some(popup) = popups.entries.get_mut(&id) {
                popup.seen = frame;
            }
            cx.defer(move |cx| show(id, spec, anchor, host, content, cx));
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The window's bounds across all displays. GPUI's own start at the display the window is on.
fn global_bounds(window: &Window) -> Bounds<Pixels> {
    super::platform::capsule::CapsuleWindow::of(window)
        .and_then(|native| native.frame())
        .map_or_else(
            || window.bounds(),
            |[x, y, width, height]| {
                let px = |v: f64| px(v as f32);
                Bounds::new(gpui::point(px(x), px(y)), size(px(width), px(height)))
            },
        )
}

pub fn frame_marker() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, _, cx| {
            cx.default_global::<Popups>().frame += 1;
            cx.defer(sweep);
        },
    )
    .absolute()
    .size_0()
}

struct PopupView {
    id: SharedString,
    content: Option<Builder>,
    width: Option<Pixels>,
}

impl Render for PopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let Some(content) = self.content.clone() else {
            return div().into_any_element();
        };
        let id = self.id.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_start()
            .text_color(p.text)
            .text_size(px(13.))
            .line_height(px(18.))
            .when(crate::i18n::is_rtl(), |el| el.text_right())
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(content) = bounds.first() {
                    let (id, measured) = (id.clone(), content.size);
                    cx.defer(move |cx| fit(&id, measured, cx));
                }
            })
            .child(
                div()
                    .flex_none()
                    .when_some(self.width, |el, width| el.w(width))
                    .child(content(window, cx)),
            )
            .into_any_element()
    }
}

struct Popup {
    view: Entity<PopupView>,
    native: super::platform::capsule::CapsuleWindow,
    spec: Spec,
    anchor: Bounds<Pixels>,
    host: Bounds<Pixels>,
    size: Option<Size<Pixels>>,
    seen: u64,
    shown: bool,
    revealed: bool,
}

#[derive(Default)]
struct Popups {
    entries: HashMap<SharedString, Popup>,
    frame: u64,
}

impl Global for Popups {}

fn show(
    id: SharedString,
    spec: Spec,
    anchor: Bounds<Pixels>,
    host: Bounds<Pixels>,
    content: Builder,
    cx: &mut App,
) {
    if !cx.default_global::<Popups>().entries.contains_key(&id) {
        let Some(popup) = open(&id, spec, cx) else {
            return;
        };
        cx.global_mut::<Popups>().entries.insert(id.clone(), popup);
    }
    let popups = cx.global_mut::<Popups>();
    let frame = popups.frame;
    let Some(popup) = popups.entries.get_mut(&id) else {
        return;
    };
    popup.seen = frame;
    let moved = popup.anchor != anchor || popup.host != host || popup.spec != spec;
    popup.spec = spec;
    popup.anchor = anchor;
    popup.host = host;
    let appearing = !popup.shown;
    if appearing {
        popup.shown = true;
        popup.revealed = false;
        popup.size = None;
    }
    let view = popup.view.clone();
    view.update(cx, |view, cx| {
        view.content = Some(content);
        view.width = spec.width;
        cx.notify();
    });
    if appearing {
        {
            let parent = super::main_window(cx).and_then(|handle| {
                handle
                    .update(cx, |_, window, _| {
                        super::platform::capsule::CapsuleWindow::of(window)
                    })
                    .ok()
                    .flatten()
            });
            if let (Some(parent), Some(popup)) = (parent, cx.global::<Popups>().entries.get(&id)) {
                if spec.window == PopupWindow::UnrecordedOverlay {
                    popup.native.show_over(&parent, cx);
                    follow_main_window_visibility(id.clone(), cx);
                } else {
                    popup.native.show_attached(&parent, 0., false, cx);
                }
            }
        }
        // GPUI skips drawing a window that is ordered out, and the window
        // comes in on the next main-thread turn, so draw again once it is on
        // screen.
        let view = view.downgrade();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    } else if moved {
        place(&id, cx);
    }
}

fn fit(id: &SharedString, measured: Size<Pixels>, cx: &mut App) {
    let Some(popup) = cx.default_global::<Popups>().entries.get_mut(id) else {
        return;
    };
    if !popup.shown || (popup.revealed && popup.size == Some(measured)) {
        return;
    }
    popup.size = Some(measured);
    place(id, cx);
    let Some(popup) = cx.global_mut::<Popups>().entries.get_mut(id) else {
        return;
    };
    if !popup.revealed {
        popup.revealed = true;
        popup.native.clone().set_alpha(1., cx);
    }
}

fn place(id: &SharedString, cx: &App) {
    let Some(popup) = cx.global::<Popups>().entries.get(id) else {
        return;
    };
    let Some(size) = popup.size else {
        return;
    };
    let frame = frame_for(popup.spec.placement, popup.anchor, popup.host, size);
    popup.native.set_frame(
        [points(frame.origin.x), points(frame.origin.y)],
        [points(size.width), points(size.height)],
        cx,
    );
}

fn frame_for(
    placement: Placement,
    anchor: Bounds<Pixels>,
    host: Bounds<Pixels>,
    size: Size<Pixels>,
) -> Bounds<Pixels> {
    let origin = match placement {
        Placement::Below { gap, end } => gpui::point(
            if end {
                anchor.right() - size.width
            } else {
                anchor.left()
            },
            anchor.bottom() + gap,
        ),
        Placement::At => anchor.origin,
        Placement::BottomRight { margin } => gpui::point(
            anchor.right() - margin - size.width,
            anchor.bottom() - margin - size.height,
        ),
    };
    let clamp = |value: Pixels, start: Pixels, end: Pixels, length: Pixels| {
        let margin = px(EDGE_MARGIN);
        let value = if value + length > end - margin {
            end - margin - length
        } else {
            value
        };
        if value < start + margin {
            start + margin
        } else {
            value
        }
    };
    Bounds::new(
        gpui::point(
            clamp(origin.x, host.left(), host.right(), size.width),
            clamp(origin.y, host.top(), host.bottom(), size.height),
        ),
        size,
    )
}

fn points(pixels: Pixels) -> f64 {
    f64::from(f32::from(pixels))
}

fn sweep(cx: &mut App) {
    let popups = cx.default_global::<Popups>();
    let frame = popups.frame;
    let stale: Vec<SharedString> = popups
        .entries
        .iter()
        .filter(|(_, popup)| popup.shown && popup.seen != frame)
        .map(|(id, _)| id.clone())
        .collect();
    for id in stale {
        hide(&id, cx);
    }
}

fn follow_main_window_visibility(id: SharedString, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut visible = true;
        loop {
            cx.background_executor().timer(HOST_VISIBILITY_EVERY).await;
            let shown = cx.update(|cx| {
                let now = super::is_main_window_visible(cx);
                let popup = cx.global::<Popups>().entries.get(&id);
                let popup = popup.filter(|popup| popup.shown)?;
                if std::mem::replace(&mut visible, now) != now {
                    popup.native.set_visible(now, cx);
                }
                Some(())
            });
            if !matches!(shown, Ok(Some(()))) {
                break;
            }
        }
    })
    .detach();
}

#[cfg(debug_assertions)]
pub fn overlay_numbers(cx: &mut App) -> Vec<u32> {
    cx.default_global::<Popups>()
        .entries
        .values()
        .filter(|popup| popup.shown && popup.spec.window == PopupWindow::UnrecordedOverlay)
        .map(|popup| popup.native.number())
        .collect()
}

fn hide(id: &SharedString, cx: &mut App) {
    let Some(popup) = cx.global_mut::<Popups>().entries.get_mut(id) else {
        return;
    };
    popup.shown = false;
    {
        let native = popup.native.clone();
        native.hide_detached(cx);
    }
}

fn open(id: &SharedString, spec: Spec, cx: &mut App) -> Option<Popup> {
    let view = cx.new(|_| PopupView {
        id: id.clone(),
        content: None,
        width: None,
    });
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            gpui::point(px(0.), px(0.)),
            size(px(START_SIZE.0), px(START_SIZE.1)),
        ))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(crate::app_handle::APP_IDENTIFIER.into()),
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    };
    let root = view.clone();
    let window = match cx.open_window(options, move |window, cx| {
        super::platform::prepare_overlay_window(window);
        cx.new(|cx| Root::new(root, window, cx))
    }) {
        Ok(window) => window,
        Err(e) => {
            log::error!("Failed to open popup {id}: {e}");
            return None;
        }
    };
    let native = window
        .update(cx, |_, window, _| {
            super::platform::capsule::CapsuleWindow::of(window)
        })
        .ok()
        .flatten()?;
    {
        native.set_ignores_mouse(!spec.interactive);
        if spec.window == PopupWindow::UnrecordedOverlay {
            native.make_borderless(cx);
        }
        if let Some(radius) = spec.frame_radius {
            native.set_shadow(true);
            native.set_corner_radius(points(radius));
        }
    }
    Some(Popup {
        view,
        native,
        spec,
        anchor: Bounds::default(),
        host: Bounds::default(),
        size: None,
        seen: 0,
        shown: false,
        revealed: false,
    })
}

#[derive(Clone)]
pub struct DialogWindow {
    handle: AnyWindowHandle,
    native: super::platform::capsule::CapsuleWindow,
    parent: super::platform::capsule::CapsuleWindow,
    frame: Rc<Cell<Bounds<Pixels>>>,
}

struct DialogHost {
    view: AnyView,
}

impl Render for DialogHost {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .size_full()
            .relative()
            .text_color(p.text)
            .text_size(px(13.))
            .line_height(px(18.))
            .when(crate::i18n::is_rtl(), |el| el.text_right())
            .capture_key_down(|_, window, cx| {
                crate::ui::components::set_keyboard_modality(true, window, cx)
            })
            .capture_any_mouse_down(|_, window, cx| {
                activate_app_from_nonactivating_panel(cx);
                crate::ui::components::set_keyboard_modality(false, window, cx)
            })
            .child(self.view.clone())
    }
}

fn activate_app_from_nonactivating_panel(cx: &mut App) {
    if !super::platform::app_is_active() {
        cx.activate(true);
    }
}

impl DialogWindow {
    pub fn open(
        host: &Window,
        build: impl FnOnce(&mut Window, &mut App) -> AnyView + 'static,
        cx: &mut App,
    ) -> Option<Self> {
        let frame = host.bounds();
        let parent = super::platform::capsule::CapsuleWindow::of(host)?;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(frame)),
            titlebar: None,
            focus: false,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some(crate::app_handle::APP_IDENTIFIER.into()),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        };
        let handle = match cx.open_window(options, move |window, cx| {
            let view = build(window, cx);
            let host = cx.new(|_| DialogHost { view });
            cx.new(|cx| Root::new(host, window, cx))
        }) {
            Ok(handle) => handle,
            Err(e) => {
                log::error!("Failed to open the dialog window: {e}");
                return None;
            }
        };
        let native = handle
            .update(cx, |_, window, _| {
                super::platform::capsule::CapsuleWindow::of(window)
            })
            .ok()
            .flatten()?;
        {
            native.set_corner_radius(points(super::theme::radius::WINDOW));
            native.show_attached(&parent, 1., true, cx);
        }
        Some(Self {
            handle: handle.into(),
            native,
            parent,
            frame: Rc::new(Cell::new(frame)),
        })
    }

    /// The dialog's own window, which takes its keys.
    pub fn handle(&self) -> AnyWindowHandle {
        self.handle
    }

    /// Makes the dialog the key window again, after something brought the main window forward
    /// over it as key. In an inactive app it only comes forward, and the main window hands it
    /// the keys when Bespoke becomes active (`MainWindow::hand_keys_to_open_dialog`).
    pub fn focus(&self, cx: &App) {
        self.native.show_attached(&self.parent, 1., true, cx);
    }

    /// Takes the keys from the main window, when it holds them.
    pub fn take_keys_from_host(&self, cx: &App) {
        self.native.take_keys_from(&self.parent, cx);
    }

    pub fn sync(&self, host: Bounds<Pixels>, cx: &App) {
        if !self.native.is_visible() {
            self.native.show_attached(&self.parent, 1., true, cx);
        }
        if self.frame.replace(host) == host {
            return;
        }
        self.native.set_frame(
            [points(host.origin.x), points(host.origin.y)],
            [points(host.size.width), points(host.size.height)],
            cx,
        );
    }

    pub fn close(self, cx: &mut App) {
        cx.defer(move |cx| {
            self.native.hide_detached(cx);
            let _ = self
                .handle
                .update(cx, |_, window, _| window.remove_window());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(gpui::point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn places_below_and_inside_the_window() {
        let host = bounds(100., 100., 800., 600.);
        let trigger = bounds(300., 200., 180., 34.);
        let menu = size(px(180.), px(120.));
        let below = Placement::Below {
            gap: px(4.),
            end: false,
        };
        assert_eq!(
            frame_for(below, trigger, host, menu),
            bounds(300., 238., 180., 120.)
        );
        let low = bounds(300., 640., 180., 34.);
        assert_eq!(
            frame_for(below, low, host, menu).origin.y,
            px(100. + 600. - 8. - 120.)
        );
        let end = Placement::Below {
            gap: px(4.),
            end: true,
        };
        assert_eq!(
            frame_for(end, trigger, host, size(px(240.), px(80.)))
                .origin
                .x,
            px(480. - 240.)
        );
    }

    #[test]
    fn places_toasts_in_the_corner() {
        let host = bounds(0., 0., 1000., 800.);
        let placement = Placement::BottomRight { margin: px(24.) };
        assert_eq!(
            frame_for(placement, host, host, size(px(356.), px(60.))),
            bounds(620., 716., 356., 60.)
        );
    }
}
