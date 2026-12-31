use gpui::{AnyElement, App, FontWeight, MouseButton, SharedString, div, prelude::*, px};

use crate::ui::components::{RowDirection, Typography};
use crate::ui::theme::palette;

pub const TOOLBAR_HEIGHT: f32 = 56.;

pub fn drag_region(id: impl Into<gpui::ElementId>) -> impl IntoElement {
    div()
        .id(id)
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 {
                window.titlebar_double_click();
            } else {
                window.start_window_move();
            }
        })
}
const TRAFFIC_LIGHTS_WIDTH: f32 = 84.;

#[derive(Default)]
pub struct Toolbar {
    leading: Option<AnyElement>,
    title: Option<SharedString>,
    tabs: Option<AnyElement>,
    logo: Option<AnyElement>,
    meta: Option<SharedString>,
    actions: Vec<AnyElement>,
}

impl Toolbar {
    pub fn new() -> Self {
        Self::default()
    }

    /// What goes before the title, like a back button.
    pub fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    /// The title of what's open, in place of the page's name.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn tabs(mut self, tabs: impl IntoElement) -> Self {
        self.tabs = Some(tabs.into_any_element());
        self
    }

    /// A logo right before `meta`.
    pub fn logo(mut self, logo: impl IntoElement) -> Self {
        self.logo = Some(logo.into_any_element());
        self
    }

    pub fn meta(mut self, meta: impl Into<SharedString>) -> Self {
        self.meta = Some(meta.into());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
}

pub fn render(page: SharedString, toolbar: Toolbar, cx: &App) -> AnyElement {
    let p = palette(cx);
    let name = div().text_px(15.).font_weight(FontWeight::BOLD);
    let control = |element: AnyElement| div().flex_none().occlude().child(element);
    div()
        .relative()
        .flex_none()
        .h(px(TOOLBAR_HEIGHT))
        .px_4()
        .flex()
        .row_dir()
        .items_center()
        .justify_between()
        .gap_4()
        // In RTL the sidebar moves right, but macOS keeps the traffic lights
        // at the top left, over the toolbar's end.
        .when(crate::i18n::is_rtl(), |bar| {
            bar.pl(px(TRAFFIC_LIGHTS_WIDTH))
        })
        .child(drag_region("toolbar-drag"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .row_dir()
                .items_center()
                .gap_3()
                .children(toolbar.leading.map(control))
                .child(match toolbar.title {
                    Some(title) => name.min_w_0().one_line().child(title),
                    None => name.flex_none().child(page),
                })
                .children(toolbar.tabs.map(control))
                .children(toolbar.meta.map(|meta| {
                    div()
                        .min_w_0()
                        .flex()
                        .row_dir()
                        .items_center()
                        .gap(px(6.))
                        .text_px(12.)
                        .text_color(p.mid_gray)
                        .children(toolbar.logo.map(|logo| div().flex_none().child(logo)))
                        .child(div().min_w_0().one_line().child(meta))
                })),
        )
        .when(!toolbar.actions.is_empty(), |bar| {
            bar.child(
                div()
                    .flex_none()
                    .flex()
                    .row_dir()
                    .items_center()
                    .gap_2()
                    .children(toolbar.actions.into_iter().map(control)),
            )
        })
        .into_any_element()
}
