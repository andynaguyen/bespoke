use std::ops::Range;
use std::sync::PoisonError;

use super::{PictureBox, Pin};
use crate::annotate::autocrop::cut;
use crate::annotate::capture::{SharedCaptureTelemetry, screen_capture_granted, screenshot};
use crate::annotate::collaborate::marks::{self, Drawn};
use crate::annotate::model::{RgbaFrame, TargetInfo};
use crate::annotate::screens::{Rect, clamp_to, contains};
use crate::annotate::windows::{RawWindow, raw_windows};

const SMALLEST_WINDOW: [f64; 2] = [160.0, 120.0];
const INK_MARGIN: f64 = 24.0;

pub struct Picture {
    pub frame: RgbaFrame,
    pub ring: Option<PictureBox>,
    pub pins: Vec<Pin>,
}

/// The display as it is now, without Bespoke's bar, captions or ink.
pub fn screen(telemetry: &SharedCaptureTelemetry, display: &TargetInfo) -> Option<RgbaFrame> {
    if !screen_capture_granted() {
        return None;
    }
    let excluded = telemetry
        .excluded_window_ids
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    screenshot(display, &excluded)
}

/// Draws `ink` on a screenshot of `display` and cuts it to the window the caption is about.
pub fn picture(
    mut frame: RgbaFrame,
    display: Rect,
    windows: &[RawWindow],
    ring: Option<Rect>,
    ink: &[(usize, Drawn)],
) -> Picture {
    let boxes: Vec<Rect> = ink.iter().map(|(_, drawn)| drawn.region(display)).collect();
    for (_, drawn) in ink {
        marks::draw(&mut frame, drawn);
    }
    let about = ring.or(boxes.last().copied()).map(center);
    let window = window_about(windows, display, about).unwrap_or(display);
    let area = boxes
        .iter()
        .map(|&[x, y, w, h]| {
            let margin = INK_MARGIN;
            [x - margin, y - margin, w + 2.0 * margin, h + 2.0 * margin]
        })
        .fold(window, union);
    let scale = [
        f64::from(frame.width) / display[2].max(1.0),
        f64::from(frame.height) / display[3].max(1.0),
    ];
    let pixels = pixels_of(area, display, scale, [frame.width, frame.height]);
    let [x, y, w, h] = pixels.map(f64::from);
    let shown = [
        display[0] + x / scale[0],
        display[1] + y / scale[1],
        w / scale[0],
        h / scale[1],
    ];
    let pins = ink
        .iter()
        .zip(&boxes)
        .map(|((mark, _), &[x, y, w, _])| Pin {
            mark: *mark,
            at: [
                fraction(x + w, shown[0], shown[2]),
                fraction(y, shown[1], shown[3]),
            ],
        });
    Picture {
        pins: pins.collect(),
        ring: ring.and_then(|ring| fractions_of(ring, shown)),
        frame: cut(&frame, pixels),
    }
}

/// The front window at `about`, or the front window of another app. `windows` is front to back.
fn window_about(windows: &[RawWindow], display: Rect, about: Option<[f64; 2]>) -> Option<Rect> {
    let own = std::process::id() as i32;
    let mut app_windows = windows.iter().filter(|window| {
        let [x, y, w, h] = window.bounds;
        window.layer == 0
            && window.alpha > 0.01
            && w >= SMALLEST_WINDOW[0]
            && h >= SMALLEST_WINDOW[1]
            && x < display[0] + display[2]
            && x + w > display[0]
            && y < display[1] + display[3]
            && y + h > display[1]
    });
    let window = match about {
        Some(point) => app_windows.find(|window| contains(window.bounds, point)),
        None => app_windows.find(|window| window.pid != own),
    };
    window.map(|window| clamp_to(window.bounds, display))
}

fn center([x, y, w, h]: Rect) -> [f64; 2] {
    [x + w / 2.0, y + h / 2.0]
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    let right = (a[0] + a[2]).max(b[0] + b[2]);
    let bottom = (a[1] + a[3]).max(b[1] + b[3]);
    [x, y, right - x, bottom - y]
}

fn pixels_of(area: Rect, display: Rect, scale: [f64; 2], size: [u32; 2]) -> [u32; 4] {
    let span = |axis: usize| {
        let extent = f64::from(size[axis]);
        let at = |points: f64| ((points - display[axis]) * scale[axis]).round();
        let from = at(area[axis]).clamp(0.0, extent - 1.0);
        let to = at(area[axis] + area[axis + 2]).clamp(from + 1.0, extent);
        (from as u32, (to - from) as u32)
    };
    let ((x, w), (y, h)) = (span(0), span(1));
    [x, y, w, h]
}

fn fraction(point: f64, start: f64, length: f64) -> f32 {
    ((point - start) / length).clamp(0.0, 1.0) as f32
}

/// `rect` as fractions of `shown`, cut to it. `None` when they don't meet.
fn fractions_of(rect: Rect, shown: Rect) -> Option<PictureBox> {
    let span = |axis: usize| {
        let at = |point: f64| fraction(point, shown[axis], shown[axis + 2]);
        let (from, to) = (at(rect[axis]), at(rect[axis] + rect[axis + 2]));
        (to > from).then_some((from, to - from))
    };
    let ((x, w), (y, h)) = (span(0)?, span(1)?);
    Some([x, y, w, h])
}

/// Numbers a session's marks and pictures each caption again when the user draws on it, with
/// everything they drew on it so far.
#[derive(Default)]
pub struct PictureTaker {
    caption: usize,
    ink: Vec<(usize, Drawn)>,
    marks: usize,
}

impl PictureTaker {
    pub fn number(&mut self, count: usize) -> Range<usize> {
        let first = self.marks + 1;
        self.marks += count;
        first..first + count
    }

    pub fn drew(
        &mut self,
        caption: usize,
        ring: Option<Rect>,
        ink: impl IntoIterator<Item = (usize, Drawn)>,
        screen: RgbaFrame,
        display: Rect,
    ) -> Picture {
        if self.caption != caption {
            self.caption = caption;
            self.ink.clear();
        }
        self.ink.extend(ink);
        picture(screen, display, &raw_windows(), ring, &self.ink)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: Rect = [100.0, 0.0, 1_000.0, 500.0];

    fn window(pid: i32, layer: i32, bounds: Rect) -> RawWindow {
        RawWindow {
            id: 1,
            pid,
            owner: String::new(),
            title: String::new(),
            bounds,
            layer,
            alpha: 1.0,
        }
    }

    fn blank() -> RgbaFrame {
        RgbaFrame::new(0, 2_000, 1_000, vec![255; 2_000 * 1_000 * 4])
    }

    #[test]
    fn a_picture_shows_the_window_the_ring_is_in() {
        let windows = [
            window(1, 25, [100.0, 0.0, 1_000.0, 500.0]),
            window(1, 0, [150.0, 50.0, 200.0, 150.0]),
            window(2, 0, [300.0, 100.0, 400.0, 300.0]),
        ];
        let ring = Some([400.0, 250.0, 100.0, 60.0]);
        let shown = picture(blank(), DISPLAY, &windows, ring, &[]);
        assert_eq!((shown.frame.width, shown.frame.height), (800, 600));
        let ring = shown.ring.expect("a ring");
        for (at, expected) in ring.into_iter().zip([0.25, 0.5, 0.25, 0.2]) {
            assert!((at - expected).abs() < 1e-5, "{ring:?}");
        }
        assert!(shown.pins.is_empty());
    }

    #[test]
    fn a_picture_grows_to_hold_ink_outside_the_window() {
        let windows = [window(2, 0, [300.0, 100.0, 400.0, 300.0])];
        let ink = [(4, Drawn::circle([0.65, 0.4, 0.75, 0.6]))];
        let ring = Some([400.0, 250.0, 100.0, 60.0]);
        let shown = picture(blank(), DISPLAY, &windows, ring, &ink);
        assert_eq!((shown.frame.width, shown.frame.height), (1_148, 600));
        assert_eq!(shown.pins[0].mark, 4);
        assert!(shown.pins[0].at[0] > 0.9, "{:?}", shown.pins);
    }

    #[test]
    fn a_caption_without_a_ring_shows_another_apps_front_window() {
        let own = std::process::id() as i32;
        let windows = [
            window(own, 0, [150.0, 50.0, 300.0, 300.0]),
            window(2, 0, [300.0, 100.0, 400.0, 300.0]),
        ];
        assert_eq!(
            window_about(&windows, DISPLAY, None),
            Some([300.0, 100.0, 400.0, 300.0])
        );
        assert_eq!(
            window_about(&windows, DISPLAY, Some([200.0, 80.0])),
            Some([150.0, 50.0, 300.0, 300.0]),
            "an agent can show Bespoke itself"
        );
    }

    #[test]
    fn a_picture_stays_on_the_display() {
        let whole = picture(blank(), DISPLAY, &[], None, &[]);
        assert_eq!((whole.frame.width, whole.frame.height), (2_000, 1_000));
        let windows = [window(2, 0, [900.0, 300.0, 600.0, 600.0])];
        let part = picture(blank(), DISPLAY, &windows, None, &[]);
        assert_eq!((part.frame.width, part.frame.height), (400, 400));
    }

    #[test]
    fn marks_are_numbered_across_the_session() {
        let mut taker = PictureTaker::default();
        assert_eq!(taker.number(2), 1..3);
        assert_eq!(taker.number(1), 3..4);
    }
}
