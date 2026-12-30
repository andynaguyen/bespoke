//! Turns the ink of a walkthrough into marks the agent can read: the shape, the element under
//! it, and a picture of the screen around it.

use std::sync::PoisonError;

use super::ax;
use super::compose::SeenMark;
use crate::annotate::capture::{SharedCaptureTelemetry, is_real_ink, screenshot};
use crate::annotate::model::{Mark, RgbaFrame, Shape, Stroke, TargetInfo};
use crate::annotate::render::{draw_ink, encode_png};
use crate::annotate::screens::Rect;
use crate::annotate::sketch::marks_of;

/// A mark is finished once nothing has been drawn for this long.
const SETTLE_MS: u64 = 600;
/// The picture shows this much around the mark, in points.
const MARGIN: f64 = 140.0;
const MIN_PICTURE: [f64; 2] = [520.0, 340.0];

#[derive(Default)]
pub struct Pen {
    /// How many of the session's strokes are already marks.
    done: usize,
}

pub struct Drawn {
    mark: Mark,
    strokes: Vec<Stroke>,
}

impl Pen {
    /// When the ink that isn't a mark yet began.
    pub fn drawing_since(&self, telemetry: &SharedCaptureTelemetry) -> Option<u64> {
        let live = live_ink(telemetry);
        let strokes = telemetry
            .strokes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        strokes
            .iter()
            .skip(self.done)
            .find(|stroke| !stroke.laser)
            .map(|stroke| stroke.t0)
            .or(live)
    }

    pub fn finished(&mut self, telemetry: &SharedCaptureTelemetry) -> Vec<Drawn> {
        if live_ink(telemetry).is_some() {
            return Vec::new();
        }
        let strokes = telemetry
            .strokes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // ⌘Z takes a stroke back.
        self.done = self.done.min(strokes.len());
        let new = &strokes[self.done..];
        let Some(last) = new.last() else {
            return Vec::new();
        };
        let lifted = last.shift_released_at.unwrap_or(last.t1).max(last.t1);
        if telemetry.elapsed_ms() < lifted + SETTLE_MS {
            return Vec::new();
        }
        self.done = strokes.len();
        marks_of(new)
            .into_iter()
            .map(|mark| Drawn {
                strokes: mark.strokes.iter().map(|&i| new[i].clone()).collect(),
                mark,
            })
            .collect()
    }
}

fn live_ink(telemetry: &SharedCaptureTelemetry) -> Option<u64> {
    telemetry
        .live_ink
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|ink| is_real_ink(ink))
        .map(|ink| ink.t0)
}

pub fn look_at(drawn: &Drawn, telemetry: &SharedCaptureTelemetry, target: &TargetInfo) -> SeenMark {
    let mark = &drawn.mark;
    let frame = [
        target.frame.x,
        target.frame.y,
        target.frame.width,
        target.frame.height,
    ];
    SeenMark {
        t0: mark.t0,
        t1: mark.t1,
        description: describe(mark, frame, ax::describe_in, ax::describe_at),
        png: picture(drawn, telemetry, target),
    }
}

fn describe(
    mark: &Mark,
    screen: Rect,
    inside: impl Fn(Rect) -> Option<String>,
    at: impl Fn([f64; 2]) -> Option<String>,
) -> String {
    let region = on_screen(mark.box_norm, screen);
    let [x, y, w, h] = region;
    let center = [x + w / 2.0, y + h / 2.0];
    let area = || format!("the area at x {x:.0}, y {y:.0}, {w:.0} by {h:.0} points");
    let spot = |point: [f64; 2]| {
        at(point).map_or_else(
            || format!("x {:.0}, y {:.0}", point[0], point[1]),
            |name| format!("{name} at x {:.0}, y {:.0}", point[0], point[1]),
        )
    };
    let ends = || {
        let point = |p: Option<[f32; 2]>, or: [f64; 2]| {
            p.map_or(or, |[px, py]| {
                [
                    screen[0] + f64::from(px) * screen[2],
                    screen[1] + f64::from(py) * screen[3],
                ]
            })
        };
        (
            spot(point(mark.from, [x, y])),
            spot(point(mark.to, [x + w, y + h])),
        )
    };
    match mark.shape {
        Shape::Circle => format!("circled {}", inside(region).unwrap_or_else(area)),
        Shape::Mark => format!("scribbled on {}", inside(region).unwrap_or_else(area)),
        // The words are above the line.
        Shape::Underline => format!("underlined {}", spot([center[0], y - 8.0])),
        Shape::Arrow => {
            let (from, to) = ends();
            format!("drew an arrow from {from} to {to}")
        }
        Shape::Line => {
            let (from, to) = ends();
            format!("drew a line from {from} to {to}")
        }
        Shape::Tap | Shape::Pin => format!("pointed at {}", spot(center)),
    }
}

fn on_screen([x0, y0, x1, y1]: [f32; 4], [x, y, w, h]: Rect) -> Rect {
    [
        x + f64::from(x0) * w,
        y + f64::from(y0) * h,
        f64::from(x1 - x0) * w,
        f64::from(y1 - y0) * h,
    ]
}

fn picture(
    drawn: &Drawn,
    telemetry: &SharedCaptureTelemetry,
    target: &TargetInfo,
) -> Option<Vec<u8>> {
    if !crate::annotate::capture::screen_capture_granted() {
        return None;
    }
    let excluded = telemetry
        .excluded_window_ids
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut frame = screenshot(target, &excluded)?;
    draw(&mut frame, &drawn.strokes);
    let per_point = f64::from(frame.width) / target.frame.width.max(1.0);
    let crop = crop_box(
        drawn.mark.box_norm,
        [f64::from(frame.width), f64::from(frame.height)],
        per_point,
    );
    encode_png(&cut(&frame, crop))
        .inspect_err(|error| log::warn!("Walkthrough couldn't write a picture: {error:#}"))
        .ok()
}

fn draw(frame: &mut RgbaFrame, strokes: &[Stroke]) {
    let (w, h) = (frame.width as f32, frame.height as f32);
    for stroke in strokes {
        let points: Vec<[f32; 2]> = stroke
            .normalized_points()
            .into_iter()
            .map(|[x, y]| [x * w, y * h])
            .collect();
        draw_ink(frame, &points, stroke.pin, 1.0);
    }
}

/// The pixels to show for a mark: its box with a margin, at least `MIN_PICTURE` points, moved
/// back inside the screen where it sticks out.
fn crop_box([x0, y0, x1, y1]: [f32; 4], size: [f64; 2], per_point: f64) -> [u32; 4] {
    let span = |a: f32, b: f32, extent: f64, least: f64| {
        let (a, b) = (f64::from(a) * extent, f64::from(b) * extent);
        let length = (b - a + 2.0 * MARGIN * per_point)
            .max(least * per_point)
            .min(extent);
        let start = ((a + b - length) / 2.0).clamp(0.0, extent - length);
        (start.floor() as u32, length.floor().max(1.0) as u32)
    };
    let (x, w) = span(x0, x1, size[0], MIN_PICTURE[0]);
    let (y, h) = span(y0, y1, size[1], MIN_PICTURE[1]);
    [x, y, w, h]
}

fn cut(frame: &RgbaFrame, [x, y, w, h]: [u32; 4]) -> RgbaFrame {
    let row = frame.width as usize * 4;
    let rgba = frame
        .rgba
        .chunks_exact(row.max(4))
        .skip(y as usize)
        .take(h as usize)
        .flat_map(|line| &line[x as usize * 4..(x + w) as usize * 4])
        .copied()
        .collect();
    RgbaFrame::new(frame.t_ms, w, h, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::model::{SCALE, TargetFrame};

    const SCREEN: Rect = [100.0, 0.0, 1_000.0, 500.0];

    fn stroke(t0: u64, points: &[[f32; 2]]) -> Stroke {
        let mut pts = Vec::new();
        for (i, [x, y]) in points.iter().enumerate() {
            pts.extend([
                (x * SCALE as f32) as i32,
                (y * SCALE as f32) as i32,
                i as i32 * 10,
            ]);
        }
        let t1 = t0 + points.len() as u64 * 10;
        Stroke {
            t0,
            t1,
            fw: 1_000,
            fh: 500,
            on: None,
            pin: None,
            laser: false,
            shift_released_at: Some(t1),
            pts,
        }
    }

    fn circle(t0: u64) -> Stroke {
        let points: Vec<[f32; 2]> = (0..=40)
            .map(|i| {
                let angle = i as f32 / 40.0 * std::f32::consts::TAU;
                [0.5 + 0.1 * angle.cos(), 0.5 + 0.2 * angle.sin()]
            })
            .collect();
        stroke(t0, &points)
    }

    fn mark(stroke: Stroke) -> Mark {
        marks_of(&[stroke]).remove(0)
    }

    #[test]
    fn a_circle_names_what_it_goes_around() {
        let named = describe(
            &mark(circle(0)),
            SCREEN,
            |region| Some(format!("button in {:.0}", region[0])),
            |_| None,
        );
        assert_eq!(named, "circled button in 500");
        let unnamed = describe(&mark(circle(0)), SCREEN, |_| None, |_| None);
        assert_eq!(
            unnamed,
            "circled the area at x 500, y 150, 200 by 200 points"
        );
    }

    #[test]
    fn a_line_names_both_ends() {
        let line = stroke(0, &[[0.1, 0.1], [0.3, 0.5], [0.5, 0.9]]);
        let named = describe(
            &mark(line),
            SCREEN,
            |_| None,
            |[x, _]| (x < 300.0).then(|| "text field (#code)".into()),
        );
        assert_eq!(
            named,
            "drew a line from text field (#code) at x 200, y 50 to x 600, y 450"
        );
    }

    #[test]
    fn a_picture_stays_on_the_screen() {
        assert_eq!(
            crop_box([0.0, 0.0, 0.1, 0.1], [2_000.0, 1_000.0], 2.0),
            [0, 0, 1_040, 680]
        );
        let [x, y, w, h] = crop_box([0.9, 0.9, 1.0, 1.0], [2_000.0, 1_000.0], 2.0);
        assert_eq!((x + w, y + h), (2_000, 1_000));
        assert_eq!(
            crop_box([0.0, 0.0, 1.0, 1.0], [800.0, 600.0], 2.0),
            [0, 0, 800, 600]
        );
    }

    #[test]
    fn a_cut_keeps_its_pixels() {
        let rgba = (0..4 * 4).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        let part = cut(&RgbaFrame::new(0, 4, 4, rgba), [1, 2, 2, 2]);
        let reds: Vec<u8> = part.rgba.iter().step_by(4).copied().collect();
        assert_eq!(reds, [9, 10, 13, 14]);
    }

    #[test]
    fn a_mark_finishes_once_the_pen_rests() {
        let (sender, _receiver) = flume::unbounded();
        let telemetry = SharedCaptureTelemetry::new(sender);
        telemetry.reset_for_session(TargetFrame {
            x: 0.0,
            y: 0.0,
            width: 1_000.0,
            height: 500.0,
            scale: 2.0,
        });
        let mut pen = Pen::default();
        assert_eq!(pen.drawing_since(&telemetry), None);
        *telemetry.live_ink.lock().unwrap() = Some(circle(5));
        assert_eq!(pen.drawing_since(&telemetry), Some(5));
        assert!(pen.finished(&telemetry).is_empty());

        *telemetry.live_ink.lock().unwrap() = None;
        telemetry.strokes.lock().unwrap().push(circle(5));
        assert!(pen.finished(&telemetry).is_empty(), "the pen just lifted");
        assert_eq!(pen.drawing_since(&telemetry), Some(5));
        *telemetry.started_at.lock().unwrap() -= std::time::Duration::from_secs(5);
        let finished = pen.finished(&telemetry);
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].mark.shape, Shape::Circle);
        assert!(pen.finished(&telemetry).is_empty());
        assert_eq!(pen.drawing_since(&telemetry), None);
    }
}
