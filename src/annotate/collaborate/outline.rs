use std::f32::consts::{PI, TAU};
use std::time::Duration;

use crate::annotate::model::RgbaFrame;
use crate::annotate::render::draw_pen;
use crate::annotate::screens::Rect;
use crate::annotate::sketch::{
    FIRST_PRESSURE, LIVE_INK_SIZE, MOST_PRESSURE, PenPoint, bounds, next_pressure,
};
use crate::settings::AgentColor;

pub const RING_PAD: f32 = 6.;
pub const WIDEST_INK: f32 = LIVE_INK_SIZE * MOST_PRESSURE;

const POINT_SPACING: f32 = 3.;
const MEDIAN_STROKE_BY_HAND_MS: usize = 1_080;
const MEDIAN_SAMPLE_GAP_MS: usize = 12;
const SAMPLES_BY_HAND: usize = MEDIAN_STROKE_BY_HAND_MS / MEDIAN_SAMPLE_GAP_MS;
pub const LOOP_TURNS: f32 = 1.06;
pub const LOOP_STARTS_LOWER_RIGHT: f32 = 0.07 * TAU;
const LOOP_WIDENS: f32 = 5.;
const LOOP_WOBBLE: f32 = 1.5;
const BOXIEST: i32 = 64;
const LINE_OVERHANG: f32 = 3.;
const LINE_BELOW: f32 = 5.;
const LINE_RISE: f32 = 1.5;
const LINE_BOW: f32 = 2.;

type LocalRect = [f32; 4];
type Path = Vec<[f32; 2]>;
pub type Ink = Vec<PenPoint>;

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

    pub fn ink_path(self, element: LocalRect, area: LocalRect) -> Path {
        let Some(element) = clip(element, area) else {
            return Path::new();
        };
        let mut path = match self {
            Self::Ring => Vec::new(),
            Self::Circle => loop_around(element),
            Self::Underline => underline(element),
        };
        let edge = WIDEST_INK / 2.;
        for point in &mut path {
            for (axis, at) in point.iter_mut().enumerate() {
                let (from, to) = (area[axis] + edge, area[axis] + area[axis + 2] - edge);
                *at = at.min(to).max(from);
            }
        }
        path
    }

    pub fn reach(self, element: LocalRect, area: LocalRect) -> LocalRect {
        let [x, y, w, h] = element;
        let path = self.ink_path(element, area);
        if path.is_empty() {
            return [
                x - RING_PAD,
                y - RING_PAD,
                w + 2. * RING_PAD,
                h + 2. * RING_PAD,
            ];
        }
        let [x0, y0, x1, y1] = bounds(&path);
        let edge = WIDEST_INK / 2.;
        let (left, top) = (x.min(x0 - edge), y.min(y0 - edge));
        let (right, bottom) = ((x + w).max(x1 + edge), (y + h).max(y1 + edge));
        [left, top, right - left, bottom - top]
    }
}

fn clip([x, y, w, h]: LocalRect, area: LocalRect) -> Option<LocalRect> {
    let (left, top) = (x.max(area[0]), y.max(area[1]));
    let right = (x + w).min(area[0] + area[2]);
    let bottom = (y + h).min(area[1] + area[3]);
    (right > left && bottom > top).then_some([left, top, right - left, bottom - top])
}

fn steps(length: f32) -> impl Iterator<Item = f32> {
    let count = (length / POINT_SPACING).ceil().max(8.) as usize;
    (0..=count).map(move |step| step as f32 / count as f32)
}

fn loop_around([x, y, w, h]: LocalRect) -> Path {
    let element = [w / 2., h / 2.];
    let half = element.map(|half| half + (half * 0.12).clamp(10., 24.));
    let power = boxiness(element, half);
    steps(4. * (half[0] + half[1]) * LOOP_TURNS)
        .map(|t| {
            let angle = LOOP_STARTS_LOWER_RIGHT + TAU * LOOP_TURNS * t;
            let (sin, cos) = angle.sin_cos();
            let round = (cos.abs().powf(power) + sin.abs().powf(power)).powf(-1. / power);
            let out = LOOP_WIDENS * t + LOOP_WOBBLE * (1. + (2. * angle).sin());
            [
                x + element[0] + (half[0] + out) * round * cos,
                y + element[1] + (half[1] + out) * round * sin,
            ]
        })
        .collect()
}

fn boxiness(inner: [f32; 2], outer: [f32; 2]) -> f32 {
    let corner_is_inside = |power: &i32| {
        let part = |axis: usize| (inner[axis] / outer[axis]).powi(*power);
        part(0) + part(1) <= 1.
    };
    (2..BOXIEST).find(corner_is_inside).unwrap_or(BOXIEST) as f32
}

fn underline([x, y, w, h]: LocalRect) -> Path {
    steps(w)
        .map(|t| {
            [
                x - LINE_OVERHANG + (w + 2. * LINE_OVERHANG) * t,
                y + h + LINE_BELOW - LINE_RISE * t + LINE_BOW * (PI * t).sin(),
            ]
        })
        .collect()
}

pub fn pen_progress(t: f32) -> f32 {
    t * t * (3. - 2. * t)
}

fn length([x0, y0]: [f32; 2], [x1, y1]: [f32; 2]) -> f32 {
    (x1 - x0).hypot(y1 - y0)
}

pub fn with_pressure(path: &[[f32; 2]]) -> Ink {
    let total: f32 = path.windows(2).map(|pair| length(pair[0], pair[1])).sum();
    let drawn_by = |sample: usize| total * pen_progress(sample as f32 / SAMPLES_BY_HAND as f32);
    let (mut sample, mut before, mut pressure) = (0, FIRST_PRESSURE, FIRST_PRESSURE);
    let mut along = 0.;
    let mut last = path.first().copied();
    path.iter()
        .map(|&point| {
            along += last.replace(point).map_or(0., |last| length(last, point));
            while sample < SAMPLES_BY_HAND && drawn_by(sample) < along {
                sample += 1;
                before = pressure;
                pressure = next_pressure(pressure, drawn_by(sample) - drawn_by(sample - 1));
            }
            let (from, to) = (drawn_by(sample.saturating_sub(1)), drawn_by(sample));
            let t = ((along - from) / (to - from).max(f32::EPSILON)).clamp(0., 1.);
            PenPoint {
                at: point,
                pressure: before + (pressure - before) * t,
            }
        })
        .collect()
}

pub fn first_part(ink: &[PenPoint], part: f32) -> Ink {
    let length = |pair: &[PenPoint]| length(pair[0].at, pair[1].at);
    let mut left = ink.windows(2).map(length).sum::<f32>() * part.clamp(0., 1.);
    let mut shown: Ink = ink.first().copied().into_iter().collect();
    for pair in ink.windows(2) {
        let step = length(pair);
        if step > left {
            let t = left / step;
            let between = |from: f32, to: f32| from + (to - from) * t;
            let (from, to) = (pair[0], pair[1]);
            shown.push(PenPoint {
                at: [between(from.at[0], to.at[0]), between(from.at[1], to.at[1])],
                pressure: between(from.pressure, to.pressure),
            });
            break;
        }
        left -= step;
        shown.push(pair[1]);
    }
    shown
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Highlight {
    pub outline: Outline,
    pub color: AgentColor,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointed {
    pub element: Rect,
    pub highlight: Highlight,
}

impl Pointed {
    pub fn draw_ink(&self, frame: &mut RgbaFrame, display: Rect, area: Rect) {
        let Highlight { outline, color } = self.highlight;
        let AgentColor([red, green, blue]) = color;
        let on_display =
            |[x, y, w, h]: Rect| [x - display[0], y - display[1], w, h].map(|side| side as f32);
        let scale = [
            frame.width as f32 / (display[2] as f32).max(1.),
            frame.height as f32 / (display[3] as f32).max(1.),
        ];
        let path = outline.ink_path(on_display(self.element), on_display(area));
        let ink: Ink = with_pressure(&path)
            .iter()
            .map(|point| PenPoint {
                at: [point.at[0] * scale[0], point.at[1] * scale[1]],
                ..*point
            })
            .collect();
        draw_pen(
            frame,
            &ink,
            LIVE_INK_SIZE * scale[0],
            [red, green, blue, 255],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::sketch::smooth_ink_points;

    const AREA: LocalRect = [0., 0., 1_600., 1_000.];
    const ELEMENTS: [LocalRect; 5] = [
        [600., 400., 24., 24.],
        [400., 260., 360., 44.],
        [400., 260., 44., 360.],
        [300., 200., 800., 400.],
        [40., 40., 1_500., 900.],
    ];

    fn distance_to([x, y, w, h]: LocalRect, [px, py]: [f32; 2]) -> f32 {
        let past = |at: f32, from: f32, length: f32| (from - at).max(at - from - length);
        past(px, x, w).max(past(py, y, h))
    }

    #[test]
    fn a_circle_goes_around_its_element_and_stays_close() {
        for element in ELEMENTS {
            for point in Outline::Circle.ink_path(element, AREA) {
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
            let path = Outline::Underline.ink_path(element, AREA);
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
            for [x, y] in outline.ink_path([-20., 960., 200., 40.], AREA) {
                assert!(x > 0. && y < 1_000., "{outline:?}: {x}, {y}");
            }
        }
    }

    #[test]
    fn a_path_is_only_as_long_as_the_screen_needs() {
        for outline in [Outline::Circle, Outline::Underline] {
            for side in [1e9, f32::INFINITY] {
                let path = outline.ink_path([10., 10., side, 40.], AREA);
                assert!(path.len() < 3_000, "{outline:?}: {} points", path.len());
            }
            let elsewhere = outline.ink_path([1_700., 100., 200., 40.], AREA);
            assert!(elsewhere.is_empty(), "{outline:?} on another display");
        }
    }

    #[test]
    fn a_path_is_drawn_by_length() {
        let point = |x: f32, y: f32, pressure: f32| PenPoint {
            at: [x, y],
            pressure,
        };
        let ink = [point(0., 0., 1.), point(10., 0., 1.), point(10., 30., 0.7)];
        assert_eq!(first_part(&ink, 0.), [point(0., 0., 1.); 2]);
        assert_eq!(
            first_part(&ink, 0.5),
            [point(0., 0., 1.), point(10., 0., 1.), point(10., 10., 0.9)]
        );
        assert_eq!(first_part(&ink, 1.), ink);
        assert!(first_part(&[], 0.5).is_empty());
    }

    #[test]
    fn ink_is_as_thick_as_a_hand_draws_it() {
        let mean = |element: LocalRect| {
            let ink = with_pressure(&Outline::Circle.ink_path(element, AREA));
            for PenPoint { pressure, .. } in &ink {
                assert!((0.7..=MOST_PRESSURE).contains(pressure), "{pressure}");
            }
            ink.iter().map(|point| point.pressure).sum::<f32>() / ink.len() as f32
        };
        let by_hand = |element: LocalRect| {
            let ink: Ink = Outline::Circle
                .ink_path(element, AREA)
                .into_iter()
                .map(|at| PenPoint { at, pressure: 1. })
                .collect();
            let samples: Path = (0..=SAMPLES_BY_HAND)
                .map(|sample| pen_progress(sample as f32 / SAMPLES_BY_HAND as f32))
                .filter_map(|part| Some(first_part(&ink, part).last()?.at))
                .collect();
            let drawn = smooth_ink_points(&samples);
            let long = |pair: &[([f32; 2], f32)]| length(pair[0].0, pair[1].0);
            let weighed: f32 = drawn.windows(2).map(|pair| long(pair) * pair[1].1).sum();
            weighed / drawn.windows(2).map(long).sum::<f32>()
        };
        for element in ELEMENTS {
            let (agent, user) = (mean(element), by_hand(element));
            assert!(
                (agent - user).abs() < 0.05,
                "{element:?}: {agent} and {user}"
            );
        }
        assert!(with_pressure(&[]).is_empty());
    }

    #[test]
    fn every_name_is_an_outline() {
        for name in Outline::NAMES {
            assert!(Outline::named(name).is_some(), "{name}");
        }
        assert_eq!(Outline::named("arrow"), None);
    }

    #[test]
    fn a_picture_has_the_live_inks_width_and_keeps_it_inside_the_area() {
        for (size, scale) in [([1_920., 1_080.], 1.), ([1_512., 982.], 2.)] {
            let display = [0., 0., size[0], size[1]];
            let (width, height) = ((size[0] * scale) as usize, (size[1] * scale) as usize);
            let pixels = vec![0; width * height * 4];
            let mut frame = RgbaFrame::new(0, width as u32, height as u32, pixels);
            let pointed = Pointed {
                element: [200., 560., 300., 40.],
                highlight: Highlight {
                    outline: Outline::Underline,
                    color: AgentColor([59, 92, 246]),
                },
            };
            let bottom = 600.;
            pointed.draw_ink(&mut frame, display, [200., 100., 300., bottom - 100.]);
            let inked = |x: usize, y: usize| frame.rgba[(y * width + x) * 4 + 3] > 0;
            let below = (bottom * scale) as usize;
            assert!(
                (0..width).all(|x| !inked(x, below)),
                "past the area at {scale}x"
            );
            let middle = (350. * scale) as usize;
            let thick = (0..height).filter(|&y| inked(middle, y)).count() as f64 / scale;
            assert!((3.0..=5.5).contains(&thick), "{thick} pt at {scale}x");
        }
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
        pointed.draw_ink(&mut frame, display, display);
        assert!(frame.rgba.iter().all(|&byte| byte == 0), "a ring");
        pointed.highlight.outline = Outline::Underline;
        pointed.draw_ink(&mut frame, display, display);
        let under_the_middle = (112 * 400 + 180) * 4;
        assert_eq!(
            frame.rgba[under_the_middle..under_the_middle + 4],
            [255, 149, 0, 255]
        );
    }
}
