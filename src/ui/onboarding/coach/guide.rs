use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, FillOptions, FillRule, PathBuilder, PathStyle, Pixels, Point, Window, canvas, div,
    point, prelude::*, px, relative, rgb,
};

use crate::annotate::sketch::{FreehandOptions, freehand_outline};
use crate::ui::popup::{Placement, PopupWindow, Spec, anchor};
use crate::ui::theme::{Alpha, palette};

const WIDTH: f32 = 220.;
const HEIGHT: f32 = 170.;
const LOOP_RADII: [f32; 2] = [46., 19.];
const LOOP_START_LOWER_RIGHT: f32 = 0.07 * TAU;
const LOOP_TURNS: f32 = 1.06;
const LOOP_WIDENING: f32 = 0.12;
const LOOP_POINTS: usize = 72;
const INK: u32 = 0xff3b30;
const INK_SIZE: f32 = 5.;
const KEY: f32 = 21.;
const KEY_FROM_TIP: [f32; 2] = [17., 5.];

const REST_MS: f32 = 300.;
const ARRIVE_MS: f32 = 450.;
const PRESS_MS: f32 = 200.;
const DRAW_MS: f32 = 1_400.;
const HOLD_MS: f32 = 800.;
const FADE_MS: f32 = 350.;
const CYCLE_MS: f32 = REST_MS + ARRIVE_MS + PRESS_MS + DRAW_MS + HOLD_MS + FADE_MS;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Clock {
    Since(Instant),
    Still(Duration),
}

impl Clock {
    pub const DRAWN: Self = Self::Still(Duration::from_millis(
        (REST_MS + ARRIVE_MS + PRESS_MS + DRAW_MS) as u64,
    ));

    fn elapsed(self) -> Duration {
        match self {
            Self::Since(started) => started.elapsed(),
            Self::Still(at) => at,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pose {
    opacity: f32,
    distance_to_start: f32,
    shift: bool,
    drawn: f32,
}

fn pose(at: Duration) -> Pose {
    let mut ms = (at.as_secs_f32() * 1_000.) % CYCLE_MS;
    let mut phase = |length: f32| {
        let done = (ms / length).clamp(0., 1.);
        ms -= length;
        done
    };
    phase(REST_MS);
    let arrived = phase(ARRIVE_MS);
    let pressed = phase(PRESS_MS);
    let drawn = phase(DRAW_MS);
    phase(HOLD_MS);
    let faded = phase(FADE_MS);
    Pose {
        opacity: arrived.min(1. - faded),
        distance_to_start: (1. - arrived).powi(3),
        shift: pressed > 0.5 && faded == 0.,
        drawn: drawn * drawn * (3. - 2. * drawn),
    }
}

fn loop_path(drawn: f32) -> Vec<[f32; 2]> {
    let last = LOOP_POINTS as f32 * drawn.clamp(0., 1.);
    let at = |step: f32| {
        let t = step / LOOP_POINTS as f32;
        let angle = LOOP_START_LOWER_RIGHT + TAU * LOOP_TURNS * t;
        let reach = 1. + LOOP_WIDENING * t;
        [
            WIDTH / 2. + LOOP_RADII[0] * reach * angle.cos(),
            HEIGHT / 2. + LOOP_RADII[1] * reach * angle.sin(),
        ]
    };
    (0..=last as usize)
        .map(|step| step as f32)
        .chain((last.fract() > 0.).then_some(last))
        .map(at)
        .collect()
}

fn polygon(points: &[[f32; 2]], origin: Point<Pixels>, mut path: PathBuilder) -> PathBuilder {
    let points: Vec<_> = points
        .iter()
        .map(|[x, y]| origin + point(px(*x), px(*y)))
        .collect();
    path.add_polygon(&points, true);
    path
}

fn paint(path: PathBuilder, color: gpui::Hsla, window: &mut Window) {
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_ink(points: &[[f32; 2]], origin: Point<Pixels>, opacity: f32, window: &mut Window) {
    let outline = freehand_outline(
        points,
        &FreehandOptions {
            size: INK_SIZE,
            ..Default::default()
        },
    );
    if outline.len() < 3 {
        return;
    }
    // The outline overlaps itself where the circle closes, and the default rule cuts that out.
    let solid = FillOptions::default().with_fill_rule(FillRule::NonZero);
    let path = PathBuilder::fill().with_style(PathStyle::Fill(solid));
    let ink: gpui::Hsla = rgb(INK).into();
    paint(polygon(&outline, origin, path), ink.a(opacity), window);
}

fn paint_pointer(tip: Point<Pixels>, opacity: f32, window: &mut Window) {
    const ARROW: [[f32; 2]; 7] = [
        [0., 0.],
        [0., 18.5],
        [4.3, 14.6],
        [7.1, 21.],
        [10.1, 19.7],
        [7.3, 13.4],
        [13., 13.4],
    ];
    let edge = polygon(&ARROW, tip, PathBuilder::stroke(px(2.5)));
    paint(edge, gpui::white().a(opacity), window);
    let body = polygon(&ARROW, tip, PathBuilder::fill());
    paint(body, gpui::black().a(opacity), window);
}

fn demo(clock: Clock, window: &mut Window, cx: &gpui::App) -> AnyElement {
    if matches!(clock, Clock::Since(_)) {
        window.request_animation_frame();
    }
    let p = palette(cx);
    let pose = pose(clock.elapsed());
    let path = loop_path(pose.drawn);
    let [x, y] = path.last().copied().unwrap_or_default();
    let tip = [
        x + 34. * pose.distance_to_start,
        y + 40. * pose.distance_to_start,
    ];
    let (cap, label) = if pose.shift {
        (p.accent, p.accent_contrast)
    } else {
        (p.clay, p.text)
    };
    div()
        .relative()
        .w(px(WIDTH))
        .h(px(HEIGHT))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    if pose.drawn > 0. {
                        paint_ink(&path, bounds.origin, pose.opacity, window);
                    }
                    let tip = bounds.origin + point(px(tip[0]), px(tip[1]));
                    paint_pointer(tip, pose.opacity, window);
                },
            )
            .absolute()
            .size_full(),
        )
        .child(
            div()
                .absolute()
                .left(px(tip[0] + KEY_FROM_TIP[0]))
                .top(px(tip[1]
                    + KEY_FROM_TIP[1]
                    + if pose.shift { 1.5 } else { 0. }))
                .opacity(pose.opacity)
                .child(crate::ui::clay::keycap("⇧", KEY, cap, label, p.is_dark)),
        )
        .into_any_element()
}

pub fn demo_window(playing: Option<Clock>) -> impl IntoElement {
    let spec = Spec {
        placement: Placement::At,
        width: Some(px(WIDTH)),
        frame_radius: None,
        interactive: false,
        window: PopupWindow::UnrecordedOverlay,
    };
    div()
        .absolute()
        .left(relative(0.5))
        .top(relative(0.5))
        .ml(px(-WIDTH / 2.))
        .mt(px(-HEIGHT / 2.))
        .w(px(WIDTH))
        .h(px(HEIGHT))
        .child(anchor(
            "coach-guide",
            spec,
            move |window, cx| match playing {
                Some(clock) => demo(clock, window, cx),
                None => div().w(px(WIDTH)).h(px(HEIGHT)).into_any_element(),
            },
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::model::{SCALE, Shape, Stroke};
    use crate::annotate::sketch::shape_of;

    #[test]
    fn annotate_reads_the_demo_as_a_circle() {
        let normalized = |v: f32, size: f32| (v / size * SCALE as f32) as i32;
        let stroke = Stroke {
            t0: 0,
            t1: 0,
            fw: WIDTH as u32,
            fh: HEIGHT as u32,
            on: None,
            pin: None,
            laser: false,
            shift_released_at: None,
            pts: loop_path(1.)
                .iter()
                .flat_map(|[x, y]| [normalized(*x, WIDTH), normalized(*y, HEIGHT), 0])
                .collect(),
        };
        assert_eq!(shape_of(&stroke), Shape::Circle);
    }

    #[test]
    fn the_demo_stays_inside_its_window() {
        for [x, y] in loop_path(1.) {
            assert!(x > INK_SIZE && x + KEY_FROM_TIP[0] + KEY < WIDTH, "x {x}");
            assert!(
                y > INK_SIZE && y + KEY_FROM_TIP[1] + 1.5 + KEY < HEIGHT,
                "y {y}"
            );
        }
    }

    #[test]
    fn shift_is_down_whenever_the_demo_draws() {
        let mut inked = false;
        for ms in 0..CYCLE_MS as u64 {
            let pose = pose(Duration::from_millis(ms));
            if pose.drawn > 0. && pose.drawn < 1. {
                assert!(pose.shift && pose.opacity == 1., "at {ms} ms");
                inked = true;
            }
        }
        assert!(inked);
    }

    #[test]
    fn the_loop_starts_and_ends_unseen() {
        assert_eq!(pose(Duration::ZERO).opacity, 0.);
        assert!(pose(Duration::from_millis(CYCLE_MS as u64 - 1)).opacity < 0.01);
        assert_eq!(pose(Clock::DRAWN.elapsed()).drawn, 1.);
    }
}
