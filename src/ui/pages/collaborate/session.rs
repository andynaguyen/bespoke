use std::path::Path;

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, ObjectFit, Pixels, RetainAllImageCache, ScrollHandle,
    div, img, prelude::*, px, relative,
};
use gpui_component::scroll::ScrollableElement;

use super::Item;
use crate::annotate::capture::screen_capture_granted;
use crate::annotate::collaborate::Live;
use crate::annotate::collaborate::sessions::{Reply, Shot, Step};
use crate::i18n::{t, t_with};
use crate::ui::capsule::{self, Colors};
use crate::ui::components::{RowDirection, Typography};
use crate::ui::theme::{Alpha, palette, radius};

const COLUMNS: usize = 2;
const RAIL_WIDTH: f32 = 210.;
/// The width of a picture's frame for a height of 1.
const FRAME: f32 = 1.6;
const ABOVE_AND_BELOW: Pixels = px(240.);
const FRAME_RADIUS: Pixels = px(12.);

type Pictures = Entity<RetainAllImageCache>;

pub fn steps(
    item: &Item,
    scroll: &ScrollHandle,
    pictures: &Pictures,
    cx: &App,
) -> impl IntoElement {
    let steps: Vec<_> = item
        .saved
        .session
        .steps
        .iter()
        .zip(&item.pictures)
        .collect();
    let rows = steps.chunks(COLUMNS).map(|chunk| {
        let cells = (0..COLUMNS).map(|column| {
            div()
                .flex_1()
                .min_w_0()
                .children(chunk.get(column).map(|(step, shots)| {
                    let frames = shots
                        .iter()
                        .map(|(shot, path)| frame(step, shot, path, pictures, cx));
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .children(frames)
                        .child(caption(step, shots.is_empty(), cx))
                        .child(answer(step, cx))
                }))
        });
        div().w_full().flex().row_dir().gap(px(18.)).children(cells)
    });
    let content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(18.))
        .px(px(20.))
        .pt(px(10.))
        .pb(px(24.))
        .children(rows);
    scrolled("session-steps", content, scroll)
}

pub fn live(
    live: &Live,
    item: Option<&Item>,
    levels: &[f32; capsule::METER_BARS],
    scroll: &ScrollHandle,
    pictures: &Pictures,
    window_height: Pixels,
    cx: &App,
) -> impl IntoElement {
    let p = palette(cx);
    let c = Colors::current(cx);
    let steps: Vec<_> = item
        .into_iter()
        .flat_map(|item| item.saved.session.steps.iter().zip(&item.pictures))
        .collect();
    let number = live.caption.as_ref().map(|(number, _)| *number);
    let current = steps.iter().find(|(step, _)| Some(step.number) == number);
    let picture = current
        .and_then(|(step, shots)| {
            let (shot, path) = shots.last()?;
            Some(frame(step, shot, path, pictures, cx))
        })
        .or_else(|| screen_capture_granted().then(|| blank(cx)));
    // Leaves room below the picture for what the agent and the user say.
    let picture_width = ((window_height - ABOVE_AND_BELOW) * FRAME).max(px(240.));
    let text = match &live.caption {
        Some((_, text)) => text.clone().into(),
        None => t_with("collaborate.waiting", &[("agent", &live.agent)]),
    };
    let words = div()
        .mt(px(12.))
        .px(px(14.))
        .py(px(12.))
        .rounded(radius::CARD)
        .border_1()
        .border_color(p.line)
        .bg(p.card)
        .child(
            div()
                .text_px(15.)
                .font_weight(FontWeight::MEDIUM)
                .child(text),
        )
        .child(
            div()
                .mt(px(8.))
                .flex()
                .row_dir()
                .items_center()
                .gap(px(9.))
                .text_px(13.)
                .text_color(p.mid_gray)
                .child(capsule::meter(levels, live.hears, &c))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .one_line()
                        .child(live.status.clone()),
                ),
        );
    let rail = steps.iter().rev().map(|(step, shots)| {
        let is_current = Some(step.number) == number;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(shots.iter().map(|(shot, path)| {
                div()
                    .rounded(px(14.))
                    .border_2()
                    .border_color(if is_current {
                        p.accent
                    } else {
                        gpui::transparent_black()
                    })
                    .child(frame(step, shot, path, pictures, cx))
            }))
            .when(!is_current, |el| {
                el.child(caption(step, shots.is_empty(), cx))
            })
            .when(!is_current || !step.replies.is_empty(), |el| {
                el.child(answer(step, cx))
            })
    });
    let rail = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.))
        .pr(px(18.))
        .pb(px(24.))
        .children(rail);
    div()
        .size_full()
        .flex()
        .row_dir()
        .gap(px(18.))
        .pt(px(10.))
        .pl(px(20.))
        .child(
            div()
                .id("session-now")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .children(
                    picture.map(|picture| {
                        div().w_full().max_w(picture_width).mx_auto().child(picture)
                    }),
                )
                .child(words.mb(px(20.))),
        )
        .child(div().flex_none().w(px(RAIL_WIDTH)).h_full().child(scrolled(
            "session-rail",
            rail,
            scroll,
        )))
}

fn scrolled(id: &'static str, content: Div, scroll: &ScrollHandle) -> impl IntoElement {
    div()
        .relative()
        .size_full()
        .child(
            div()
                .id(id)
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(content),
        )
        .vertical_scrollbar(scroll)
}

fn blank(cx: &App) -> Div {
    let p = palette(cx);
    let mut frame = div()
        .relative()
        .w_full()
        .rounded(FRAME_RADIUS)
        .overflow_hidden()
        .border_1()
        .border_color(p.line)
        .bg(p.text.a(0.06));
    frame.style().aspect_ratio = Some(FRAME);
    frame
}

/// One of a step's pictures with its ring and pins.
fn frame(step: &Step, shot: &Shot, path: &Path, pictures: &Pictures, cx: &App) -> Div {
    let p = palette(cx);
    let [x, y, w, h] = placed(shot);
    let ring = shot.ring.map(|[x, y, w, h]| {
        div()
            .absolute()
            .left(relative(x))
            .top(relative(y))
            .w(relative(w))
            .h(relative(h))
            .rounded(px(6.))
            .border_2()
            .border_color(p.accent)
            .bg(p.accent.a(0.08))
    });
    let pins = shot.pins.iter().map(|at| {
        div()
            .absolute()
            .left(relative(at.at[0]))
            .top(relative(at.at[1]))
            .mt(px(-8.))
            .ml(px(-8.))
            .child(pin(at.mark, cx))
    });
    let image = div()
        .absolute()
        .left(relative(x))
        .top(relative(y))
        .w(relative(w))
        .h(relative(h))
        .child(
            img(path.to_owned())
                .image_cache(pictures)
                .absolute()
                .inset_0()
                .size_full()
                .rounded(FRAME_RADIUS)
                .object_fit(ObjectFit::Fill),
        )
        .children(ring)
        .children(pins);
    blank(cx).child(image).when(step.number > 0, |el| {
        el.child(
            number(step.number)
                .absolute()
                .left(px(8.))
                .bottom(px(8.))
                .bg(gpui::white())
                .text_color(gpui::rgb(0x1d1d1f))
                .shadow_sm(),
        )
    })
}

/// Where a picture sits in its frame when all of it shows, as fractions of the frame.
fn placed(shot: &Shot) -> [f32; 4] {
    let aspect = shot.width.max(1) as f32 / shot.height.max(1) as f32;
    let (w, h) = if aspect > FRAME {
        (1., FRAME / aspect)
    } else {
        (aspect / FRAME, 1.)
    };
    [(1. - w) / 2., (1. - h) / 2., w, h]
}

fn number(number: usize) -> Div {
    div()
        .flex_none()
        .min_w(px(20.))
        .h(px(20.))
        .px(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_px(11.)
        .font_weight(FontWeight::BOLD)
        .child(number.to_string())
}

fn pin(number: usize, cx: &App) -> Div {
    div()
        .flex_none()
        .min_w(px(16.))
        .h(px(16.))
        .px(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(palette(cx).ink)
        .text_px(10.5)
        .line_height(px(16.))
        .font_weight(FontWeight::BOLD)
        .text_color(gpui::white())
        .child(number.to_string())
}

fn caption(step: &Step, numbered: bool, cx: &App) -> impl IntoElement {
    let p = palette(cx);
    let text = if step.number == 0 {
        t("collaborate.beforeFirst")
    } else {
        step.caption.clone().into()
    };
    div()
        .w_full()
        .flex()
        .row_dir()
        .gap(px(8.))
        .text_px(12.)
        .line_height(px(if numbered { 20. } else { 17. }))
        .text_color(p.mid_gray)
        .when(numbered && step.number > 0, |el| {
            el.child(number(step.number).bg(p.text.a(0.08)))
        })
        .child(div().flex_1().min_w_0().child(text))
}

fn answer(step: &Step, cx: &App) -> AnyElement {
    let p = palette(cx);
    if step.replies.is_empty() {
        let mut marks = step.shots.iter().flat_map(|shot| &shot.pins).peekable();
        if marks.peek().is_some() {
            return div()
                .flex()
                .row_dir()
                .flex_wrap()
                .gap(px(4.))
                .children(marks.map(|mark| pin(mark.mark, cx)))
                .into_any_element();
        }
        return div()
            .text_px(13.5)
            .text_color(p.mid_gray)
            .child(t("collaborate.noReply"))
            .into_any_element();
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.))
        .children(step.replies.iter().map(|reply| words(reply, cx)))
        .into_any_element()
}

/// What they said, with a pin where they drew each mark.
fn words(reply: &Reply, cx: &App) -> AnyElement {
    let line = div()
        .w_full()
        .text_px(13.5)
        .line_height(px(19.))
        .font_weight(FontWeight::MEDIUM);
    if reply.untranscribed {
        return line
            .text_color(palette(cx).mid_gray)
            .child(t("collaborate.untranscribed"))
            .into_any_element();
    }
    if reply.marks.is_empty() {
        return line.child(reply.text.clone()).into_any_element();
    }
    let line = line
        .flex()
        .row_dir()
        .flex_wrap()
        .items_center()
        .gap_x(px(4.));
    if reply.text.is_empty() {
        return line
            .children(reply.marks.iter().map(|mark| pin(mark.number, cx)))
            .into_any_element();
    }
    line.children(
        reply
            .text
            .split_whitespace()
            .map(|word| match pinned(word, reply) {
                Some(number) => pin(number, cx),
                None => div().max_w_full().child(word.to_owned()),
            }),
    )
    .into_any_element()
}

fn pinned(word: &str, reply: &Reply) -> Option<usize> {
    let number = word.strip_prefix('[')?.strip_suffix(']')?.parse().ok()?;
    reply
        .marks
        .iter()
        .any(|mark| mark.number == number)
        .then_some(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::collaborate::sessions::Mark;

    #[test]
    fn a_picture_keeps_its_shape_in_the_frame() {
        let shot = |width, height| Shot {
            width,
            height,
            ..Shot::default()
        };
        assert_eq!(placed(&shot(1_600, 1_000)), [0., 0., 1., 1.]);
        assert_eq!(placed(&shot(3_200, 1_000)), [0., 0.25, 1., 0.5]);
        assert_eq!(placed(&shot(800, 1_000)), [0.25, 0., 0.5, 1.]);
    }

    #[test]
    fn only_a_marks_own_number_becomes_a_pin() {
        let reply = Reply {
            marks: vec![Mark {
                number: 4,
                ..Mark::default()
            }],
            ..Reply::default()
        };
        assert_eq!(pinned("[4]", &reply), Some(4));
        assert_eq!(pinned("[5]", &reply), None);
        assert_eq!(pinned("4", &reply), None);
    }
}
