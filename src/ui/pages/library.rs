//! The cards that Annotate's captures and Collaborate's sessions share.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Div, ElementId, Entity, FontWeight, ObjectFit, Pixels, RetainAllImageCache,
    SharedString, Stateful, div, img, prelude::*, px,
};

use crate::ui::components::{KeyboardFocus, RowDirection, Typography};
use crate::ui::theme::{Alpha, palette, radius};

const COLUMNS: usize = 3;
const PICTURE_RADIUS: Pixels = px(10.);

#[derive(Default)]
pub struct Card {
    pub picture: Option<PathBuf>,
    /// Frees `picture` when it's replaced. GPUI's own cache keeps every image it reads.
    pub pictures: Option<Entity<RetainAllImageCache>>,
    pub pill: Option<SharedString>,
    pub live: bool,
    pub logo: Option<AnyElement>,
    pub title: SharedString,
    pub details: Vec<SharedString>,
}

pub fn card(id: impl Into<ElementId>, card: Card, cx: &App) -> Stateful<Div> {
    let p = palette(cx);
    let pill_color = if card.live {
        p.ink
    } else {
        gpui::rgba(0x16161ab8).into()
    };
    let picture = div()
        .relative()
        .w_full()
        .h(px(132.))
        .rounded(PICTURE_RADIUS)
        .overflow_hidden()
        .bg(p.text.a(0.06))
        .children(card.picture.map(|path| {
            img(path)
                .when_some(card.pictures, |el, pictures| el.image_cache(&pictures))
                .absolute()
                .inset_0()
                .size_full()
                // GPUI clips children to a parent's box, not to its corners.
                .rounded(PICTURE_RADIUS)
                .object_fit(ObjectFit::Cover)
        }))
        .children(card.pill.map(|text| {
            div()
                .absolute()
                .bottom(px(8.))
                .right(px(8.))
                .h(px(22.))
                .px(px(8.))
                .rounded_full()
                .flex()
                .items_center()
                .bg(pill_color)
                .border_1()
                .border_color(gpui::white().a(0.2))
                .text_px(11.)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(gpui::white())
                .child(text)
        }));
    let title = div()
        .w_full()
        .flex()
        .row_dir()
        .items_center()
        .gap(px(6.))
        .children(card.logo)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_px(13.)
                .font_weight(FontWeight::SEMIBOLD)
                .one_line()
                .child(card.title),
        );
    let details = div()
        .flex()
        .row_dir()
        .gap_2()
        .text_px(11.5)
        .text_color(p.mid_gray)
        .children(
            card.details
                .into_iter()
                .map(|text| div().min_w_0().one_line().child(text)),
        );
    div()
        .id(id)
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .p(px(8.))
        .rounded(radius::CARD)
        .bg(p.card)
        .border_1()
        .border_color(p.line)
        .cursor_pointer()
        .hover(|s| s.bg(p.text.a(if p.is_dark { 0.1 } else { 0.06 })))
        .keyboard_focus(cx)
        .child(picture)
        .child(
            div()
                .w_full()
                .px(px(4.))
                .pt(px(9.))
                .pb(px(2.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(title)
                .child(details),
        )
}

pub fn grid(cards: Vec<AnyElement>) -> impl IntoElement {
    let mut rows = Vec::new();
    let mut cards = cards.into_iter().peekable();
    while cards.peek().is_some() {
        let mut row: Vec<AnyElement> = cards.by_ref().take(COLUMNS).collect();
        row.resize_with(COLUMNS, || div().flex_1().into_any_element());
        rows.push(div().w_full().flex().row_dir().gap(px(14.)).children(row));
    }
    div().w_full().flex().flex_col().gap(px(14.)).children(rows)
}
