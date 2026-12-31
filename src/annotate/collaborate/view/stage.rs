use std::sync::PoisonError;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, App, Context, Entity, FontWeight, SharedString, Task, Window,
    WindowHandle, div, prelude::*, px,
};

use super::super::hub::Snapshot;
use super::cursor::{AgentCursor, Clock, REDRAW_TO_FADE_AFTER};
use super::{AGENT_CHARS, Display, float_click_through, open_window};
use crate::annotate::capsule::EDGE_GAP;
use crate::annotate::capture::{self, shorten};
use crate::app_handle::AppHandle;
use crate::settings::{CaptionSize, OverlayPosition, get_settings};
use crate::ui::capsule::{self, Colors};
use crate::ui::components::measure_tracker;
use crate::ui::glass::{GlassSpec, GlassStyle, glass_with};
use crate::ui::theme::Alpha;

const CARD_RADIUS: f32 = 16.;
const RING_PAD: f32 = 6.;
const RING_RADIUS: f32 = 10.;
const GAP: f32 = 12.;
const MOVE: Duration = Duration::from_millis(380);

pub fn open_stage(display: Display, cx: &mut App) -> Option<(Entity<Stage>, WindowHandle<Stage>)> {
    let [x, y, w, h] = display.frame;
    let stage = cx.new(|_| Stage::new(display));
    let handle = open_window(stage.clone(), [w as f32, h as f32], cx)?;
    if let Some(window) = float_click_through(&handle, cx) {
        window.set_frame([x, y], [w, h], cx);
        window.set_visible(true, cx);
        if let Some(telemetry) = capture::telemetry() {
            telemetry
                .passthrough_window_ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(window.number());
        }
    }
    Some((stage, handle))
}

struct TextSize {
    font: f32,
    line: f32,
}

struct CaptionStyle {
    width: f32,
    agent: TextSize,
    text: TextSize,
}

impl CaptionStyle {
    fn of(size: CaptionSize) -> Self {
        let (width, agent, text) = match size {
            CaptionSize::Small => (270., (11., 14.), (12.5, 17.)),
            CaptionSize::Medium => (300., (11.5, 15.), (14., 20.)),
            CaptionSize::Large => (380., (13., 17.), (18., 25.)),
        };
        let size = |(font, line)| TextSize { font, line };
        Self {
            width,
            agent: size(agent),
            text: size(text),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Layout {
    ring: Option<[f32; 4]>,
    card: [f32; 2],
}

pub struct Stage {
    visible_area: [f32; 4],
    origin: [f64; 2],
    size: [f32; 2],
    at_top: bool,
    caption_size: CaptionSize,
    snapshot: Snapshot,
    card_size: Option<[f32; 2]>,
    from: Option<Layout>,
    to: Layout,
    moved: Option<Instant>,
    cursor: Option<AgentCursor>,
    fade_cursor: Task<()>,
}

impl Stage {
    fn new(display: Display) -> Self {
        let [x, y, w, h] = display.frame;
        let [vx, vy, vw, vh] = display.visible;
        Self {
            visible_area: [(vx - x) as f32, (vy - y) as f32, vw as f32, vh as f32],
            origin: [x, y],
            size: [w as f32, h as f32],
            at_top: AppHandle::try_global()
                .is_some_and(|app| get_settings(app).overlay_position == OverlayPosition::Top),
            caption_size: CaptionSize::default(),
            snapshot: Snapshot::default(),
            card_size: None,
            from: None,
            to: Layout::default(),
            moved: None,
            cursor: None,
            fade_cursor: Task::ready(()),
        }
    }

    fn follow_cursor(&mut self, snapshot: &Snapshot, cx: &mut Context<Self>) {
        let Some(new) = &snapshot.cursor else {
            return;
        };
        if self.snapshot.cursor.as_ref() == Some(new) {
            return;
        }
        let cursor = AgentCursor::follow(self.cursor.as_ref(), new, self.origin, Clock::now());
        self.cursor = Some(cursor);
        self.fade_cursor = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REDRAW_TO_FADE_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        cx.notify();
    }

    pub fn apply(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        self.follow_cursor(&snapshot, cx);
        let number = |s: &Snapshot| s.caption.as_ref().map(|caption| caption.number);
        if number(&snapshot) != number(&self.snapshot) {
            self.from = number(&self.snapshot).map(|_| self.layout());
            self.moved = Some(Instant::now());
            self.card_size = None;
            self.caption_size = AppHandle::try_global()
                .map(|app| get_settings(app).collaborate_caption_size)
                .unwrap_or_default();
        }
        if snapshot.caption != self.snapshot.caption {
            cx.notify();
        }
        self.snapshot = snapshot;
    }

    fn settle(&mut self) {
        let Some(caption) = &self.snapshot.caption else {
            return;
        };
        let ring = caption.target.map(|[x, y, w, h]| {
            [
                (x - self.origin[0]) as f32,
                (y - self.origin[1]) as f32,
                w as f32,
                h as f32,
            ]
        });
        let ring = ring.filter(|ring| touches(*ring, self.visible_area));
        let size = self
            .card_size
            .unwrap_or([CaptionStyle::of(self.caption_size).width, 74.]);
        self.to = Layout {
            ring,
            card: place(size, ring, self.visible_area, self.at_top),
        };
    }

    fn progress(&self) -> f32 {
        if crate::ui::platform::reduce_motion() {
            return 1.;
        }
        self.moved.map_or(1., |at| {
            (at.elapsed().as_secs_f32() / MOVE.as_secs_f32()).min(1.)
        })
    }

    fn layout(&self) -> Layout {
        let Some(from) = self.from else {
            return self.to;
        };
        let t = capsule::ease_morph(self.progress());
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Layout {
            ring: self.to.ring.map(|to| {
                let from = from.ring.unwrap_or(to);
                std::array::from_fn(|i| mix(from[i], to[i]))
            }),
            card: std::array::from_fn(|i| mix(from.card[i], self.to.card[i])),
        }
    }
}

fn touches(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn place(size: [f32; 2], ring: Option<[f32; 4]>, area: [f32; 4], bar_at_top: bool) -> [f32; 2] {
    let [ax, ay, aw, ah] = area;
    let [w, h] = size;
    let bar_h = capsule::HEIGHT + EDGE_GAP as f32;
    let bar_w = 560.;
    let bar = [
        ax + (aw - bar_w) / 2.,
        if bar_at_top { ay } else { ay + ah - bar_h },
        bar_w,
        bar_h,
    ];
    let docked = [
        ax + (aw - w) / 2.,
        if bar_at_top {
            ay + bar_h + GAP
        } else {
            ay + ah - bar_h - GAP - h
        },
    ];
    let Some([rx, ry, rw, rh]) = ring else {
        return docked;
    };
    let along_x = rx.clamp(ax + GAP, (ax + aw - w - GAP).max(ax + GAP));
    let along_y = ry.clamp(ay + GAP, (ay + ah - h - GAP).max(ay + GAP));
    let away = RING_PAD + GAP;
    [
        [along_x, ry + rh + away],
        [along_x, ry - away - h],
        [rx + rw + away, along_y],
        [rx - away - w, along_y],
    ]
    .into_iter()
    .find(|&[x, y]| {
        x >= ax + GAP
            && y >= ay + GAP
            && x + w <= ax + aw - GAP
            && y + h <= ay + ah - GAP
            && !touches([x, y, w, h], bar)
    })
    .unwrap_or(docked)
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.settle();
        let c = Colors::current(cx);
        let clock = Clock::now();
        let cursor = self.cursor.as_ref();
        if self.progress() < 1. || cursor.is_some_and(|cursor| cursor.is_moving(clock)) {
            window.request_animation_frame();
        }
        let name = shorten(&self.snapshot.agent, AGENT_CHARS);
        let cursor = cursor.and_then(|cursor| cursor.draw(name, self.size, clock, &c));
        let Some(caption) = self.snapshot.caption.clone() else {
            return div().relative().size_full().children(cursor);
        };
        let layout = self.layout();
        let style = CaptionStyle::of(self.caption_size);
        let header = match &caption.step {
            Some(step) => format!("{} · {step}", self.snapshot.agent),
            None => self.snapshot.agent.clone(),
        };
        let fade = |el: gpui::Div, id: &str| {
            el.with_animation(
                SharedString::from(format!("collaborate-{id}-{}", caption.number)),
                Animation::new(Duration::from_millis(200)),
                |el, t| el.opacity(t),
            )
        };
        let card = div()
            .absolute()
            .left(px(layout.card[0]))
            .top(px(layout.card[1]))
            .max_w(px(style.width))
            .rounded(px(CARD_RADIUS))
            .overflow_hidden()
            .border_1()
            .border_color(c.rim)
            .child(glass_with(
                "collaborate-caption",
                GlassSpec {
                    style: GlassStyle::Regular,
                    radius: px(CARD_RADIUS),
                    tint: Some(c.tint.a(0.86)),
                },
            ))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .px(px(14.))
                    .pt(px(10.))
                    .pb(px(12.))
                    .child(
                        div()
                            .text_size(px(style.agent.font))
                            .line_height(px(style.agent.line))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.secondary)
                            .child(header),
                    )
                    .child(
                        div()
                            .text_size(px(style.text.font))
                            .line_height(px(style.text.line))
                            .text_color(c.text)
                            .child(caption.text.clone()),
                    ),
            )
            .child(measure_tracker(
                cx.entity().downgrade(),
                |this| &mut this.card_size,
                |bounds| Some([f32::from(bounds.size.width), f32::from(bounds.size.height)]),
            ));
        // A light line around the colored one, so the ring shows on any page. No shadow: GPUI
        // fills it in under the element, which would tint what the ring points at.
        let ring = layout.ring.map(|[x, y, w, h]| {
            div()
                .absolute()
                .left(px(x - RING_PAD))
                .top(px(y - RING_PAD))
                .w(px(w + 2. * RING_PAD))
                .h(px(h + 2. * RING_PAD))
                .rounded(px(RING_RADIUS))
                .border_1()
                .border_color(gpui::white().a(0.7))
                .child(
                    div()
                        .size_full()
                        .rounded(px(RING_RADIUS - 1.))
                        .border_2()
                        .border_color(c.accent),
                )
        });
        div()
            .relative()
            .size_full()
            .children(ring.map(|ring| fade(ring, "ring")))
            .child(fade(card, "card"))
            .children(cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: [f32; 4] = [0., 30., 1_200., 730.];
    const CARD: [f32; 2] = [300., 80.];

    #[test]
    fn a_caption_moves_to_a_side_that_fits() {
        let low = place(CARD, Some([400., 640., 100., 40.]), AREA, false);
        assert_eq!(low, [400., 542.], "above, clear of the bar");
        let tall = place(CARD, Some([100., 40., 300., 700.]), AREA, false);
        assert_eq!(tall, [418., 42.], "to the right");
        let right = place(CARD, Some([1_100., 200., 90., 40.]), AREA, false);
        assert_eq!(right, [888., 258.], "pushed in from the edge");
    }

    #[test]
    fn a_caption_without_an_element_sits_by_the_bar() {
        assert_eq!(place(CARD, None, AREA, false), [450., 614.]);
        assert_eq!(place(CARD, None, AREA, true), [450., 96.]);
        assert_eq!(
            place(CARD, Some([0., 30., 1_200., 730.]), AREA, false),
            [450., 614.],
            "an element as big as the screen"
        );
    }
}
