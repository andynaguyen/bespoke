use std::f32::consts::{PI, TAU};
use std::time::Duration;

use crate::annotate::model::RgbaFrame;
use crate::annotate::render::draw_line;
use crate::annotate::screens::Rect;
use crate::annotate::sketch::bounds;
use crate::settings::AgentColor;

pub const RING_PAD: f32 = 6.;
pub const INK_SIZE: f32 = 5.;
pub const EDGE_SIZE: f32 = INK_SIZE + 3.;

/// `freehand_outline` thins a line whose points are far apart, as a fast pen would, so this keeps
/// the ink as thick around a large element as around a small one.
const POINT_SPACING: f32 = 3.;
const CIRCLE_TURNS: f32 = 1.06;
/// The pen's name hangs below and right of its tip, so it starts and ends clear of the element.
const CIRCLE_STARTS_LOWER_RIGHT: f32 = 0.07 * TAU;
const CIRCLE_WIDENS: f32 = 5.;
const CIRCLE_WOBBLE: f32 = 1.5;
const BOXIEST: i32 = 64;
const LINE_OVERHANG: f32 = 3.;
const LINE_BELOW: f32 = 5.;
const LINE_RISE: f32 = 1.5;
const LINE_BOW: f32 = 2.;

/// A box in points: `[x, y, width, height]`.
type Box = [f32; 4];
type Path = Vec<[f32; 2]>;

/// The shape a caption marks its element with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outline {
    #[default]
    Ring,
    Circle,
    Underline,
}

impl Outline {
    pub const NAMES: [&str; 3] = ["ring", "circle", "underline"];

    pub fn named(name: &str) -> Option<Self> {
        match name {
            "ring" => Some(Self::Ring),
            "circle" => Some(Self::Circle),
            "underline" => Some(Self::Underline),
            _ => None,
        }
    }

    pub fn is_ink(self) -> bool {
        self != Self::Ring
    }

    pub fn draw_time(self) -> Duration {
        Duration::from_millis(match self {
            Self::Ring => 0,
            Self::Circle => 550,
            Self::Underline => 350,
        })
    }

    /// The pen's path around or under the part of `element` in `area`, kept inside `area`. Empty
    /// for a ring, and when no part of `element` is in `area`.
    pub fn path(self, element: Box, area: Box) -> Path {
        let Some(element) = clip(element, area) else {
            return Path::new();
        };
        let mut path = match self {
            Self::Ring => Vec::new(),
            Self::Circle => circle(element),
            Self::Underline => underline(element),
        };
        let edge = EDGE_SIZE / 2.;
        for point in &mut path {
            for (axis, at) in point.iter_mut().enumerate() {
                let (from, to) = (area[axis] + edge, area[axis] + area[axis + 2] - edge);
                *at = at.min(to).max(from);
            }
        }
        path
    }

    /// The box around `element` and what is drawn at it.
    pub fn reach(self, element: Box, area: Box) -> Box {
        let [x, y, w, h] = element;
        let path = self.path(element, area);
        if path.is_empty() {
            return [
                x - RING_PAD,
                y - RING_PAD,
                w + 2. * RING_PAD,
                h + 2. * RING_PAD,
            ];
        }
        let [x0, y0, x1, y1] = bounds(&path);
        let edge = EDGE_SIZE / 2.;
        let (left, top) = (x.min(x0 - edge), y.min(y0 - edge));
        let (right, bottom) = ((x + w).max(x1 + edge), (y + h).max(y1 + edge));
        [left, top, right - left, bottom - top]
    }
}

fn clip([x, y, w, h]: Box, area: Box) -> Option<Box> {
    let (left, top) = (x.max(area[0]), y.max(area[1]));
    let right = (x + w).min(area[0] + area[2]);
    let bottom = (y + h).min(area[1] + area[3]);
    (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
}

fn steps(length: f32) -> impl Iterator<Item = f32> {
    let count = (length / POINT_SPACING).ceil().max(8.) as usize;
    (0..=count).map(move |step| step as f32 / count as f32)
}

/// A loop that clears the element's corners. A plain ellipse would reach far past the ends of a
/// wide element, so this one gets boxier as the element gets longer.
fn circle([x, y, w, h]: Box) -> Path {
    let element = [w / 2., h / 2.];
    let half = element.map(|half| half + (half * 0.12).clamp(10., 24.));
    let corner_is_inside = |power: &i32| {
        let part = |axis: usize| (element[axis] / half[axis]).powi(*power);
        part(0) + part(1) <= 1.
    };
    let power = (2..BOXIEST).find(corner_is_inside).unwrap_or(BOXIEST) as f32;
    steps(4. * (half[0] + half[1]) * CIRCLE_TURNS)
        .map(|t| {
            let angle = CIRCLE_STARTS_LOWER_RIGHT + TAU * CIRCLE_TURNS * t;
            let (sin, cos) = angle.sin_cos();
            let round = (cos.abs().powf(power) + sin.abs().powf(power)).powf(-1. / power);
            let out = CIRCLE_WIDENS * t + CIRCLE_WOBBLE * (1. + (2. * angle).sin());
            [
                x + element[0] + (half[0] + out) * round * cos,
                y + element[1] + (half[1] + out) * round * sin,
            ]
        })
        .collect()
}

fn underline([x, y, w, h]: Box) -> Path {
    steps(w)
        .map(|t| {
            [
                x - LINE_OVERHANG + (w + 2. * LINE_OVERHANG) * t,
                y + h + LINE_BELOW - LINE_RISE * t + LINE_BOW * (PI * t).sin(),
            ]
        })
        .collect()
}

/// The first `part` of `path`, by length.
pub fn drawn(path: &[[f32; 2]], part: f32) -> Path {
    let length = |pair: &[[f32; 2]]| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
    let mut left = path.windows(2).map(length).sum::<f32>() * part.clamp(0., 1.);
    let mut shown: Path = path.first().copied().into_iter().collect();
    for pair in path.windows(2) {
        let step = length(pair);
        if step > left {
            let t = left / step;
            shown.push(std::array::from_fn(|i| {
                pair[0][i] + (pair[1][i] - pair[0][i]) * t
            }));
            break;
        }
        left -= step;
        shown.push(pair[1]);
    }
    shown
}

/// How a caption marks its element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Highlight {
    pub outline: Outline,
    pub color: AgentColor,
}

/// The element a caption is about, in global points, and how the caption marks it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointed {
    pub element: Rect,
    pub highlight: Highlight,
}

impl Pointed {
    /// Draws the agent's ink on a picture of `display`, inside `area` of it. A ring isn't ink, so
    /// it draws nothing.
    pub fn draw(&self, frame: &mut RgbaFrame, display: Rect, area: Rect) {
        let Highlight { outline, color } = self.highlight;
        let (edge, edge_opacity) = color.edge();
        let with_opacity = |AgentColor([red, green, blue]): AgentColor, opacity: f32| {
            [red, green, blue, (opacity * 255.) as u8]
        };
        let on_display =
            |[x, y, w, h]: Rect| [x - display[0], y - display[1], w, h].map(|side| side as f32);
        let scale = [
            frame.width as f32 / (display[2] as f32).max(1.),
            frame.height as f32 / (display[3] as f32).max(1.),
        ];
        let path = outline.path(on_display(self.element), on_display(area));
        let path: Path = path
            .iter()
            .map(|[x, y]| [x * scale[0], y * scale[1]])
            .collect();
        draw_line(
            frame,
            &path,
            EDGE_SIZE * scale[0],
            with_opacity(edge, edge_opacity),
        );
        draw_line(frame, &path, INK_SIZE * scale[0], with_opacity(color, 1.));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Box = [0., 0., 1_600., 1_000.];
    const ELEMENTS: [Box; 5] = [
        [600., 400., 24., 24.],
        [400., 260., 360., 44.],
        [400., 260., 44., 360.],
        [300., 200., 800., 400.],
        [40., 40., 1_500., 900.],
    ];

    fn distance_to([x, y, w, h]: Box, [px, py]: [f32; 2]) -> f32 {
        let past = |at: f32, from: f32, length: f32| (from - at).max(at - from - length);
        past(px, x, w).max(past(py, y, h))
    }

    #[test]
    fn a_circle_goes_around_its_element_and_stays_close() {
        for element in ELEMENTS {
            for point in Outline::Circle.path(element, AREA) {
                let distance = distance_to(element, point);
                assert!(
                    (-0.5..=36.).contains(&distance),
                    "{element:?}: {point:?} is {distance} away"
                );
            }
        }
    }

    #[test]
    fn an_underline_runs_just_below_its_element() {
        for element in ELEMENTS {
            let [x, y, w, h] = element;
            let path = Outline::Underline.path(element, AREA);
            assert!(path[0][0] < x && path[path.len() - 1][0] > x + w);
            for [_, at] in path {
                let below = at - y - h;
                assert!((1. ..=8.).contains(&below), "{element:?}: {below} below");
            }
        }
    }

    #[test]
    fn ink_stays_on_the_screen() {
        for outline in [Outline::Circle, Outline::Underline] {
            let [x, y, w, h] = outline.reach([-20., 960., 200., 40.], AREA);
            assert!(
                x >= -20. && y >= 0. && x + w <= 1_600. && y + h <= 1_000.,
                "{outline:?}"
            );
            for [x, y] in outline.path([-20., 960., 200., 40.], AREA) {
                assert!(x > 0. && y < 1_000., "{outline:?}: {x}, {y}");
            }
        }
    }

    #[test]
    fn a_path_is_only_as_long_as_the_screen_needs() {
        for outline in [Outline::Circle, Outline::Underline] {
            for side in [1e9, f32::INFINITY] {
                let path = outline.path([10., 10., side, 40.], AREA);
                assert!(path.len() < 3_000, "{outline:?}: {} points", path.len());
            }
            let elsewhere = outline.path([1_700., 100., 200., 40.], AREA);
            assert!(elsewhere.is_empty(), "{outline:?} on another display");
        }
    }

    #[test]
    fn a_path_is_drawn_by_length() {
        let path = [[0., 0.], [10., 0.], [10., 30.]];
        assert_eq!(drawn(&path, 0.), [[0., 0.], [0., 0.]]);
        assert_eq!(drawn(&path, 0.5), [[0., 0.], [10., 0.], [10., 10.]]);
        assert_eq!(drawn(&path, 1.), path);
        assert!(drawn(&[], 0.5).is_empty());
    }

    #[test]
    fn every_name_is_an_outline() {
        for name in Outline::NAMES {
            assert!(Outline::named(name).is_some(), "{name}");
        }
        assert_eq!(Outline::named("arrow"), None);
    }

    #[test]
    fn a_picture_shows_the_ink_in_the_agents_color() {
        let display = [100., 0., 200., 100.];
        let mut frame = RgbaFrame::new(0, 400, 200, vec![0; 400 * 200 * 4]);
        let mut pointed = Pointed {
            element: [160., 30., 60., 20.],
            highlight: Highlight {
                outline: Outline::Ring,
                color: AgentColor([255, 149, 0]),
            },
        };
        pointed.draw(&mut frame, display, display);
        assert!(frame.rgba.iter().all(|&byte| byte == 0), "a ring");
        pointed.highlight.outline = Outline::Underline;
        pointed.draw(&mut frame, display, display);
        let under_the_middle = (112 * 400 + 180) * 4;
        assert_eq!(
            frame.rgba[under_the_middle..under_the_middle + 4],
            [255, 149, 0, 255]
        );
    }
}
