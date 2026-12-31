use std::ops::Range;
use std::sync::PoisonError;

use super::{PictureBox, Pin};
use crate::annotate::autocrop::cut;
use crate::annotate::capture::{SharedCaptureTelemetry, screen_capture_granted, screenshot};
use crate::annotate::collaborate::marks::{self, Drawn};
use crate::annotate::collaborate::outline::Pointed;
use crate::annotate::model::{RgbaFrame, TargetInfo};
use crate::annotate::screens::{Rect, clamp_to, contains};
use crate::annotate::windows::{RawWindow, raw_windows};
use crate::settings::AgentColor;

const SMALLEST_WINDOW: [f64; 2] = [160.0, 120.0];
const INK_MARGIN: f64 = 24.0;
const LONGEST_SIDE: u32 = 1_600;

pub struct Picture {
    pub frame: RgbaFrame,
    /// Where the page draws the caption's ring. `None` for ink, which is on the picture already.
    pub ring: Option<PictureBox>,
    pub ring_color: AgentColor,
    pub pins: Vec<Pin>,
}

/// The display and its windows at one moment, without Bespoke's bar, captions or ink.
pub struct Photo {
    pub screen: RgbaFrame,
    windows: Vec<RawWindow>,
}

pub fn photograph(telemetry: &SharedCaptureTelemetry, display: &TargetInfo) -> Option<Photo> {
    if !screen_capture_granted() {
        return None;
    }
    let excluded = telemetry
        .excluded_window_ids
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let windows = raw_windows();
    let screen = screenshot(display, &excluded)?;
    Some(Photo { screen, windows })
}

/// The window of `app` that a caption is about, or its front one when it points at nothing.
/// `None` when `never` holds for `app` or for an app with a window over that one.
pub fn picture_caption(
    photo: Photo,
    display: Rect,
    pointed: Option<Pointed>,
    app: Option<i32>,
    never: impl Fn(i32) -> bool,
) -> Option<Picture> {
    let app = app.filter(|&app| !never(app))?;
    let (at, window) = photo.windows.iter().enumerate().find(|(_, window)| {
        window.pid == app
            && shows(window, display)
            && pointed.is_none_or(|at| contains(window.bounds, center(at.element)))
    })?;
    let area = clamp_to(window.bounds, display);
    let hidden = photo.windows[..at].iter().any(|over| {
        over.alpha > 0.01 && meets(over.bounds, area) && over.pid != app && never(over.pid)
    });
    (!hidden).then(|| picture(photo.screen, display, area, pointed, &[]))
}

fn picture(
    mut frame: RgbaFrame,
    display: Rect,
    area: Rect,
    pointed: Option<Pointed>,
    ink: &[(usize, Drawn)],
) -> Picture {
    let boxes: Vec<Rect> = ink.iter().map(|(_, drawn)| drawn.region(display)).collect();
    if let Some(pointed) = pointed {
        pointed.draw(&mut frame, display, area);
    }
    for (_, drawn) in ink {
        marks::draw(&mut frame, drawn);
    }
    let area = boxes
        .iter()
        .map(|&region| with_margin(region))
        .fold(area, union);
    let scale = scale_of(&frame, display);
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
        ring: pointed
            .filter(|pointed| !pointed.highlight.outline.is_ink())
            .and_then(|pointed| fractions_of(pointed.element, shown)),
        ring_color: pointed.map_or_else(AgentColor::default, |pointed| pointed.highlight.color),
        frame: shrunk(cut(&frame, pixels)),
    }
}

fn shrunk(frame: RgbaFrame) -> RgbaFrame {
    let longest = frame.width.max(frame.height);
    if longest <= LONGEST_SIDE {
        return frame;
    }
    let size = |side: u32| {
        let side = u64::from(side) * u64::from(LONGEST_SIDE) / u64::from(longest);
        (side as u32).max(1)
    };
    let (width, height, t_ms) = (size(frame.width), size(frame.height), frame.t_ms);
    let Some(image) = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba) else {
        return RgbaFrame::new(t_ms, 0, 0, Vec::new());
    };
    let small = image::imageops::thumbnail(&image, width, height);
    RgbaFrame::new(t_ms, width, height, small.into_raw())
}

fn shows(window: &RawWindow, display: Rect) -> bool {
    let [_, _, w, h] = window.bounds;
    window.layer == 0
        && window.alpha > 0.01
        && w >= SMALLEST_WINDOW[0]
        && h >= SMALLEST_WINDOW[1]
        && meets(window.bounds, display)
}

fn window_at(windows: &[RawWindow], display: Rect, point: [f64; 2]) -> Option<Rect> {
    windows
        .iter()
        .find(|window| shows(window, display) && contains(window.bounds, point))
        .map(|window| clamp_to(window.bounds, display))
}

fn meets(a: Rect, b: Rect) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

fn with_margin([x, y, w, h]: Rect) -> Rect {
    let margin = INK_MARGIN;
    [x - margin, y - margin, w + 2.0 * margin, h + 2.0 * margin]
}

fn scale_of(frame: &RgbaFrame, display: Rect) -> [f64; 2] {
    [
        f64::from(frame.width) / display[2].max(1.0),
        f64::from(frame.height) / display[3].max(1.0),
    ]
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

fn fractions_of(rect: Rect, shown: Rect) -> Option<PictureBox> {
    let span = |axis: usize| {
        let at = |point: f64| fraction(point, shown[axis], shown[axis + 2]);
        let (from, to) = (at(rect[axis]), at(rect[axis] + rect[axis + 2]));
        (to > from).then_some((from, to - from))
    };
    let ((x, w), (y, h)) = (span(0)?, span(1)?);
    Some([x, y, w, h])
}

#[derive(Default)]
pub struct PictureTaker {
    caption: usize,
    ink: Vec<(usize, Drawn)>,
    under: Vec<RgbaFrame>,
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
        pointed: Option<Pointed>,
        ink: impl IntoIterator<Item = (usize, Drawn)>,
        photo: Photo,
        display: Rect,
    ) -> Picture {
        let under = |(_, drawn): &(usize, Drawn)| {
            let screen = &photo.screen;
            let size = [screen.width, screen.height];
            let region = with_margin(drawn.region(display));
            let pixels = pixels_of(region, display, scale_of(screen, display), size);
            cut(screen, pixels)
        };
        let moved = || {
            let now = self.ink.iter().map(under);
            now.zip(&self.under).any(|(now, was)| differs(&now, was))
        };
        if self.caption != caption || moved() {
            self.caption = caption;
            self.ink.clear();
            self.under.clear();
        }
        for mark in ink {
            self.under.push(under(&mark));
            self.ink.push(mark);
        }
        let last = self.ink.last().map(|(_, drawn)| drawn.region(display));
        let area = pointed
            .map(|pointed| pointed.element)
            .or(last)
            .and_then(|about| window_at(&photo.windows, display, center(about)))
            .unwrap_or(display);
        picture(photo.screen, display, area, pointed, &self.ink)
    }
}

const VISIBLE_CHANGE: u8 = 24;
const MOST_CHANGED_PERCENT: usize = 2;

fn differs(a: &RgbaFrame, b: &RgbaFrame) -> bool {
    if (a.width, a.height) != (b.width, b.height) {
        return true;
    }
    let pixels = a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0);
    let changed = pixels
        .filter(|(a, b)| {
            a.iter()
                .zip(*b)
                .any(|(a, b)| a.abs_diff(*b) > VISIBLE_CHANGE)
        })
        .count();
    let pixels = a.rgba.len() / 4;
    changed * 100 > pixels * MOST_CHANGED_PERCENT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::collaborate::outline::{Highlight, Outline};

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

    fn photo(windows: &[RawWindow]) -> Photo {
        Photo {
            screen: RgbaFrame::new(0, 1_000, 500, vec![255; 1_000 * 500 * 4]),
            windows: windows.to_vec(),
        }
    }

    fn size(picture: &Picture) -> (u32, u32) {
        (picture.frame.width, picture.frame.height)
    }

    const APP: i32 = 2;
    const SECRET: i32 = 3;

    fn ringed(element: Rect) -> Option<Pointed> {
        Some(Pointed {
            element,
            highlight: Highlight::default(),
        })
    }

    fn captioned(windows: &[RawWindow], pointed: Option<Pointed>) -> Option<Picture> {
        picture_caption(photo(windows), DISPLAY, pointed, Some(APP), |pid| {
            pid == SECRET
        })
    }

    #[test]
    fn a_caption_shows_the_window_its_ring_is_in() {
        let windows = [
            window(1, 25, [100.0, 0.0, 1_000.0, 500.0]),
            window(APP, 0, [100.0, 0.0, 200.0, 150.0]),
            window(APP, 0, [300.0, 100.0, 400.0, 300.0]),
        ];
        let ring = ringed([400.0, 250.0, 100.0, 60.0]);
        let shown = captioned(&windows, ring).expect("a picture");
        assert_eq!(size(&shown), (400, 300));
        let ring = shown.ring.expect("a ring");
        for (at, expected) in ring.into_iter().zip([0.25, 0.5, 0.25, 0.2]) {
            assert!((at - expected).abs() < 1e-5, "{ring:?}");
        }
        assert!(shown.pins.is_empty());
    }

    #[test]
    fn a_circle_is_on_the_picture_instead_of_a_ring() {
        let windows = [window(APP, 0, [300.0, 100.0, 400.0, 300.0])];
        let circled = Pointed {
            element: [400.0, 250.0, 100.0, 60.0],
            highlight: Highlight {
                outline: Outline::Circle,
                ..Highlight::default()
            },
        };
        let shown = captioned(&windows, Some(circled)).expect("a picture");
        assert_eq!(size(&shown), (400, 300));
        assert_eq!(shown.ring, None);
        let is_ink = |pixel: &&[u8; 4]| pixel[..3] == [0x3b, 0x5c, 0xf6];
        let ink = shown.frame.rgba.as_chunks::<4>().0.iter().filter(is_ink);
        assert!(ink.count() > 500);
    }

    #[test]
    fn an_underline_at_the_windows_edge_stays_on_the_picture() {
        let windows = [window(APP, 0, [300.0, 100.0, 400.0, 300.0])];
        let underlined = Pointed {
            element: [400.0, 360.0, 200.0, 40.0],
            highlight: Highlight {
                outline: Outline::Underline,
                ..Highlight::default()
            },
        };
        let shown = captioned(&windows, Some(underlined)).expect("a picture");
        let is_ink = |pixel: &&[u8; 4]| pixel[..3] == [0x3b, 0x5c, 0xf6];
        let ink = shown.frame.rgba.as_chunks::<4>().0.iter().filter(is_ink);
        assert!(ink.count() > 500);
    }

    #[test]
    fn a_caption_without_a_ring_shows_only_the_sessions_app() {
        let app = window(APP, 0, [300.0, 100.0, 400.0, 300.0]);
        let other = window(1, 0, [150.0, 50.0, 300.0, 200.0]);
        let shown = captioned(&[other.clone(), app], None).expect("a picture");
        assert_eq!(size(&shown), (400, 300));
        assert!(captioned(&[other], None).is_none(), "no window of the app");
        let edge = window(APP, 0, [900.0, 300.0, 600.0, 600.0]);
        let shown = captioned(&[edge], None).expect("a picture");
        assert_eq!(size(&shown), (200, 200), "it stays on the display");
    }

    #[test]
    fn a_caption_never_shows_an_app_agents_may_not_see() {
        let app = window(APP, 0, [300.0, 100.0, 400.0, 300.0]);
        let over = window(SECRET, 3, [600.0, 300.0, 300.0, 200.0]);
        let beside = window(SECRET, 0, [800.0, 300.0, 200.0, 200.0]);
        assert!(captioned(&[over.clone(), app.clone()], None).is_none());
        assert!(captioned(&[app.clone(), over], None).is_some(), "behind it");
        assert!(captioned(&[beside, app.clone()], None).is_some());
        let blocked = picture_caption(photo(&[app]), DISPLAY, None, Some(APP), |pid| pid == APP);
        assert!(blocked.is_none());
    }

    #[test]
    fn a_picture_grows_to_hold_ink_outside_the_window() {
        let windows = [window(APP, 0, [300.0, 100.0, 400.0, 300.0])];
        let ink = [(4, Drawn::circle([0.65, 0.4, 0.75, 0.6]))];
        let ring = ringed([400.0, 250.0, 100.0, 60.0]);
        let shown = PictureTaker::default().drew(1, ring, ink, photo(&windows), DISPLAY);
        assert_eq!(size(&shown), (574, 300));
        assert_eq!(shown.pins[0].mark, 4);
        assert!(shown.pins[0].at[0] > 0.9, "{:?}", shown.pins);
    }

    #[test]
    fn marks_share_a_picture_until_the_screen_under_them_changes() {
        let circle = |x: f32| Drawn::circle([x, 0.2, x + 0.1, 0.4]);
        let mut taker = PictureTaker::default();
        let mut drew = |caption, mark, x, photo| {
            let shown = taker.drew(caption, None, [(mark, circle(x))], photo, DISPLAY);
            shown.pins.iter().map(|pin| pin.mark).collect::<Vec<_>>()
        };
        let painted = |columns: Range<usize>| {
            let mut photo = photo(&[]);
            for (at, pixel) in photo
                .screen
                .rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                if columns.contains(&(at % 1_000)) {
                    pixel.fill(0);
                }
            }
            photo
        };
        assert_eq!(drew(1, 1, 0.1, photo(&[])), [1]);
        assert_eq!(drew(1, 2, 0.4, photo(&[])), [1, 2]);
        assert_eq!(drew(1, 3, 0.4, painted(700..900)), [1, 2, 3], "beside them");
        assert_eq!(drew(1, 4, 0.4, painted(100..200)), [4], "under the first");
        assert_eq!(drew(2, 5, 0.4, painted(100..200)), [5], "a new caption");
    }

    #[test]
    fn a_large_picture_shrinks() {
        let large = RgbaFrame::new(0, 3_200, 100, vec![9; 3_200 * 100 * 4]);
        let small = shrunk(large);
        assert_eq!((small.width, small.height), (1_600, 50));
        assert_eq!(small.rgba.len(), 1_600 * 50 * 4);
    }

    #[test]
    fn marks_are_numbered_across_the_session() {
        let mut taker = PictureTaker::default();
        assert_eq!(taker.number(2), 1..3);
        assert_eq!(taker.number(1), 3..4);
    }
}
