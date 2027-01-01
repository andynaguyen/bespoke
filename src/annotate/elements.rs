use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use crate::annotate::capture::{SharedCaptureTelemetry, annotate_log, frontmost_external_pid};
use crate::annotate::collaborate::ax::{self, Holder};
use crate::annotate::collaborate::control;
use crate::annotate::collaborate::permissions::Wanted;
use crate::annotate::model::{InteractionEvent, Mark, Shape, Stroke, TargetFrame, TargetInfo};
use crate::annotate::screens::Rect;
use crate::annotate::sketch::{describe_mark, marks_of};
use crate::annotate::windows::{RawWindow, raw_windows};

const CHECK_FRONT: Duration = Duration::from_millis(500);
const STALE: Duration = Duration::from_secs(1);
const STOP_LIMIT: Duration = Duration::from_millis(600);
const TEXT_ABOVE_UNDERLINE: f64 = 8.0;
const NORMAL_LEVEL: i32 = 0;

type Point = [f64; 2];

pub enum Spot {
    Click {
        t: u64,
        point: Point,
    },
    Ink {
        mark_strokes: Vec<Stroke>,
        frame: TargetFrame,
    },
}

pub struct Look {
    pub spot: Spot,
    pub asked_at: Instant,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkedElements {
    pub element: Option<String>,
    pub from: Option<String>,
}

impl MarkedElements {
    pub fn of(
        mark: &Mark,
        screen: Rect,
        name_inside: impl Fn(Rect) -> Option<String>,
        name_at: impl Fn(Point) -> Option<String>,
    ) -> Self {
        let region = on_screen(mark.box_norm, screen);
        let [x, y, w, h] = region;
        let end =
            |point: Option<[f32; 2]>| name_at(point_on_screen(point.unwrap_or_default(), screen));
        let element = match mark.shape {
            Shape::Circle | Shape::Mark => name_inside(region),
            Shape::Underline => name_at(above_underline(region)),
            Shape::Arrow | Shape::Line => end(mark.to),
            Shape::Tap | Shape::Pin => name_at([x + w / 2.0, y + h / 2.0]),
        };
        let from = match mark.shape {
            Shape::Arrow | Shape::Line => end(mark.from),
            _ => None,
        };
        Self { element, from }
    }
}

pub fn above_underline([x, y, w, _]: Rect) -> Point {
    [x + w / 2.0, y - TEXT_ABOVE_UNDERLINE]
}

pub fn point_on_screen([px, py]: [f32; 2], [x, y, w, h]: Rect) -> Point {
    [x + f64::from(px) * w, y + f64::from(py) * h]
}

pub fn on_screen([x0, y0, x1, y1]: [f32; 4], screen: Rect) -> Rect {
    let [x, y] = point_on_screen([x0, y0], screen);
    [
        x,
        y,
        f64::from(x1 - x0) * screen[2],
        f64::from(y1 - y0) * screen[3],
    ]
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementNames {
    clicks: HashMap<u64, String>,
    marks: HashMap<MarkSpan, MarkedElements>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MarkSpan {
    first_stroke_start: u64,
    last_stroke_end: u64,
}

impl MarkSpan {
    fn of(mark: &Mark) -> Self {
        Self {
            first_stroke_start: mark.t0,
            last_stroke_end: mark.t1,
        }
    }
}

impl ElementNames {
    pub fn put_on(&self, marks: &mut [Mark], events: &mut [InteractionEvent]) {
        for mark in marks {
            if let Some(on) = self.marks.get(&MarkSpan::of(mark)) {
                mark.element.clone_from(&on.element);
                mark.from_element.clone_from(&on.from);
                mark.description = describe_mark(mark);
            }
        }
        for event in events {
            if let InteractionEvent::Click { t, element, .. } = event {
                *element = self.clicks.get(t).cloned();
            }
        }
    }
}

pub struct ElementNamer {
    names: Arc<Mutex<ElementNames>>,
    done: mpsc::Receiver<()>,
}

impl ElementNamer {
    pub fn start(telemetry: &SharedCaptureTelemetry, target: &TargetInfo) -> Option<Self> {
        static CAPTURES: AtomicU64 = AtomicU64::new(0);
        if !crate::ui::platform::accessibility_granted() {
            return None;
        }
        let (looks, asked) = flume::unbounded();
        let (working, done) = mpsc::channel();
        let names = Arc::new(Mutex::new(ElementNames::default()));
        let found = Arc::clone(&names);
        let reader = Reader {
            target: target.clone(),
            holder: Holder::Capture(CAPTURES.fetch_add(1, Ordering::Relaxed)),
            prepared: RefCell::default(),
        };
        std::thread::Builder::new()
            .name("annotate-elements".into())
            .spawn(move || {
                run(&asked, &reader, &found);
                drop(working);
                ax::hide_apps_only_held_by(reader.holder);
            })
            .inspect_err(|error| annotate_log(format!("No element names: {error}")))
            .ok()?;
        telemetry.name_elements_with(looks);
        Some(Self { names, done })
    }

    pub fn stop(self) -> ElementNames {
        if self.done.recv_timeout(STOP_LIMIT) == Err(mpsc::RecvTimeoutError::Timeout) {
            annotate_log("Saved without the last element names: an app was slow to answer");
        }
        std::mem::take(&mut *locked(&self.names))
    }
}

fn run(asked: &flume::Receiver<Look>, reader: &Reader, names: &Mutex<ElementNames>) {
    objc2::rc::autoreleasepool(|_| reader.prepare_front());
    loop {
        match asked.recv_timeout(CHECK_FRONT) {
            Ok(look) => objc2::rc::autoreleasepool(|_| {
                let asked_at = look.asked_at;
                answer(
                    look,
                    names,
                    |region| {
                        let [x, y, w, h] = region;
                        let center = [x + w / 2.0, y + h / 2.0];
                        ax::describe_in(region, |pid| {
                            reader.prepare_if_readable(pid, center, asked_at)
                        })
                    },
                    |point| {
                        ax::describe_at(point, |pid| {
                            reader.prepare_if_readable(pid, point, asked_at)
                        })
                    },
                    |point| {
                        ax::describe_control_or_element_at(point, |pid| {
                            reader.prepare_if_readable(pid, point, asked_at)
                        })
                    },
                );
            }),
            Err(flume::RecvTimeoutError::Timeout) => {
                objc2::rc::autoreleasepool(|_| reader.prepare_front());
            }
            Err(flume::RecvTimeoutError::Disconnected) => return,
        }
    }
}

struct Reader {
    target: TargetInfo,
    holder: Holder,
    prepared: RefCell<HashSet<i32>>,
}

impl Reader {
    fn prepare_front(&self) {
        if let Some(pid) = frontmost_external_pid()
            && one_is_known_and_none_blocked([ax::app_with(pid)], control::is_blocked)
        {
            self.prepare(pid);
        }
    }

    fn prepare(&self, pid: i32) {
        if self.prepared.borrow_mut().insert(pid) {
            ax::prepare(pid, self.holder);
        }
    }

    fn prepare_if_readable(&self, pid: i32, point: Point, asked_at: Instant) -> bool {
        let readable = asked_at.elapsed() <= STALE && self.is_readable(pid, point);
        if readable {
            self.prepare(pid);
        }
        readable
    }

    fn is_readable(&self, pid: i32, point: Point) -> bool {
        recorded_window_owner(&raw_windows(), pid, point, &self.target).is_some_and(|owner| {
            one_is_known_and_none_blocked([pid, owner].map(ax::app_with), control::is_blocked)
        })
    }
}

/// A page can belong to a helper process without windows.
fn recorded_window_owner(
    windows: &[RawWindow],
    pid: i32,
    point: Point,
    target: &TargetInfo,
) -> Option<i32> {
    let holds =
        |[x, y, w, h]: Rect| (x..=x + w).contains(&point[0]) && (y..=y + h).contains(&point[1]);
    if !holds(target.frame.rect()) {
        return None;
    }
    let ours = std::process::id() as i32;
    let mut here = windows
        .iter()
        .filter(|window| window.pid != ours && window.alpha > 0.01 && holds(window.bounds));
    let window = here
        .clone()
        .find(|window| window.pid == pid)
        .or_else(|| here.find(|window| window.layer == NORMAL_LEVEL))?;
    let recorded = target.window_id.is_none_or(|id| id == window.id);
    recorded.then_some(window.pid)
}

fn one_is_known_and_none_blocked<const N: usize>(
    apps: [Option<Wanted>; N],
    is_blocked: impl Fn(&Wanted) -> bool,
) -> bool {
    let mut known = apps.iter().flatten().peekable();
    known.peek().is_some() && !known.any(is_blocked)
}

fn locked(names: &Mutex<ElementNames>) -> MutexGuard<'_, ElementNames> {
    names.lock().unwrap_or_else(PoisonError::into_inner)
}

fn answer(
    look: Look,
    names: &Mutex<ElementNames>,
    inside: impl Fn(Rect) -> Option<String>,
    at: impl Fn(Point) -> Option<String>,
    control_at: impl Fn(Point) -> Option<String>,
) {
    if look.asked_at.elapsed() > STALE {
        return;
    }
    match look.spot {
        Spot::Click { t, point } => {
            if let Some(name) = control_at(point) {
                locked(names).clicks.insert(t, name);
            }
        }
        Spot::Ink {
            mark_strokes,
            frame,
        } => {
            if let Some(mark) = marks_of(&mark_strokes).pop() {
                let on = MarkedElements::of(&mark, frame.rect(), inside, at);
                locked(names).marks.insert(MarkSpan::of(&mark), on);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::model::{SCALE, fixtures};
    use crate::annotate::sketch::newest_mark_strokes;

    const FRAME: TargetFrame = TargetFrame {
        x: 100.0,
        y: 0.0,
        width: 1_000.0,
        height: 500.0,
        scale: 2.0,
    };

    fn stroke(t0: u64, points: &[[f32; 2]]) -> Stroke {
        let pts: Vec<i32> = points
            .iter()
            .enumerate()
            .flat_map(|(i, [x, y])| {
                [
                    (x * SCALE as f32) as i32,
                    (y * SCALE as f32) as i32,
                    i as i32 * 10,
                ]
            })
            .collect();
        Stroke {
            t0,
            t1: t0 + 10 * (points.len() as u64 - 1),
            fw: 1_000,
            fh: 500,
            pin: None,
            laser: false,
            shift_released_at: None,
            pts,
        }
    }

    fn line(t0: u64, [x0, y0]: [f32; 2], [x1, y1]: [f32; 2]) -> Stroke {
        let points: Vec<_> = (0..=20)
            .map(|i| i as f32 / 20.0)
            .map(|part| [x0 + (x1 - x0) * part, y0 + (y1 - y0) * part])
            .collect();
        stroke(t0, &points)
    }

    fn circle(t0: u64) -> Stroke {
        let points: Vec<_> = (0..=40)
            .map(|i| i as f32 / 40.0 * std::f32::consts::TAU)
            .map(|angle| [0.5 + 0.1 * angle.cos(), 0.5 + 0.1 * angle.sin()])
            .collect();
        stroke(t0, &points)
    }

    fn see(names: &Mutex<ElementNames>, spot: Spot, asked_at: Instant) {
        answer(
            Look { spot, asked_at },
            names,
            |[x, ..]| Some(format!("box from {x:.0}")),
            |[x, _]| Some(format!("element at {x:.0}")),
            |[x, _]| Some(format!("button at {x:.0}")),
        );
    }

    fn named(strokes: &[Stroke], names: &Mutex<ElementNames>) -> Vec<Mark> {
        let mut marks = marks_of(strokes);
        names.lock().unwrap().put_on(&mut marks, &mut []);
        marks
    }

    #[test]
    fn a_click_gets_the_name_found_when_it_went_down() {
        let names = Mutex::new(ElementNames::default());
        let click = |t| Spot::Click {
            t,
            point: [600.0, 250.0],
        };
        see(&names, click(1_000), Instant::now());
        see(&names, click(2_000), Instant::now() - STALE * 2);
        let mut events = [
            fixtures::click(1_000, 0.5, 0.5),
            fixtures::click(2_000, 0.5, 0.5),
        ];
        names.lock().unwrap().put_on(&mut [], &mut events);
        let told = events.map(|event| crate::annotate::sketch::describe_event(&event));
        assert_eq!(
            told,
            [
                "clicked button at 600 (x 0.50, y 0.50)",
                "clicked (x 0.50, y 0.50)"
            ]
        );
    }

    #[test]
    fn a_circle_is_named_by_what_it_goes_around() {
        let names = Mutex::new(ElementNames::default());
        let strokes = vec![circle(1_000)];
        let spot = Spot::Ink {
            mark_strokes: strokes.clone(),
            frame: FRAME,
        };
        see(&names, spot, Instant::now());
        let marks = named(&strokes, &names);
        assert_eq!(marks[0].element.as_deref(), Some("box from 500"));
        assert_eq!(
            marks[0].description,
            "circled box from 500 (x 0.40–0.60, y 0.40–0.60)"
        );
    }

    #[test]
    fn a_line_names_both_of_its_ends() {
        let names = Mutex::new(ElementNames::default());
        let strokes = vec![line(1_000, [0.2, 0.8], [0.6, 0.2])];
        let spot = Spot::Ink {
            mark_strokes: strokes.clone(),
            frame: FRAME,
        };
        see(&names, spot, Instant::now());
        assert_eq!(
            named(&strokes, &names)[0].description,
            "drew a line from element at 300 (x 0.20, y 0.80) to element at 700 (x 0.60, y 0.20)"
        );
    }

    #[test]
    fn a_mark_keeps_the_name_of_the_strokes_it_has() {
        let names = Mutex::new(ElementNames::default());
        let mut strokes = vec![circle(1_000)];
        for _ in 0..2 {
            let newest = newest_mark_strokes(&strokes);
            let spot = Spot::Ink {
                mark_strokes: newest,
                frame: FRAME,
            };
            see(&names, spot, Instant::now());
            strokes.push(line(1_800, [0.7, 0.2], [0.9, 0.2]));
        }
        strokes.pop();
        let both = named(&strokes, &names);
        assert_eq!((both.len(), both[0].strokes.len()), (1, 2));
        assert!(both[0].element.is_some());

        strokes.pop();
        let undone = named(&strokes, &names);
        assert_eq!(undone[0].element.as_deref(), Some("box from 500"));

        strokes.push(line(1_500, [0.7, 0.2], [0.9, 0.2]));
        let unseen = named(&strokes, &names);
        assert_eq!(unseen[0].element, None, "nobody looked at these strokes");
    }

    #[test]
    fn the_newest_strokes_end_with_the_same_mark() {
        let close = |from: u64, count: u64| {
            (0..count).map(move |i| line(from + i * 600, [0.2, 0.2], [0.4, 0.2]))
        };
        let pin = Stroke {
            pin: Some(1),
            ..line(20_000, [0.5, 0.5], [0.5, 0.5])
        };
        let laser = Stroke {
            laser: true,
            ..line(9_900, [0.5, 0.5], [0.6, 0.5])
        };
        let all: Vec<Stroke> = close(0, 2)
            .chain(close(8_000, 3))
            .chain([laser])
            .chain(close(9_800, 5))
            .chain([pin])
            .chain(close(20_500, 1))
            .collect();
        let key = |mark: Mark| (mark.t0, mark.t1, mark.shape, mark.box_norm);
        for count in 1..=all.len() {
            let strokes = &all[..count];
            assert_eq!(
                marks_of(&newest_mark_strokes(strokes)).pop().map(key),
                marks_of(strokes).pop().map(key),
                "after {count} strokes"
            );
        }
        assert_eq!(newest_mark_strokes(&all).len(), 1);
        assert!(newest_mark_strokes(&[]).is_empty());
    }

    fn window(id: u32, pid: i32, bounds: Rect) -> RawWindow {
        RawWindow {
            id,
            pid,
            owner: String::new(),
            title: String::new(),
            bounds,
            layer: 0,
            alpha: 1.0,
        }
    }

    #[test]
    fn only_windows_in_the_recording_are_read() {
        let (app, other, helper, overlay) = (-10, -20, -30, -40);
        let windows = [
            RawWindow {
                layer: 25,
                ..window(3, overlay, [0.0, 0.0, 2_000.0, 1_000.0])
            },
            window(1, other, [500.0, 0.0, 200.0, 500.0]),
            window(2, app, [100.0, 0.0, 1_000.0, 500.0]),
        ];
        let screen = TargetInfo {
            frame: FRAME,
            ..fixtures::bundle().target
        };
        let only_app = TargetInfo {
            window_id: Some(2),
            ..screen.clone()
        };
        let owner = |pid, point, target| recorded_window_owner(&windows, pid, point, target);
        let (covered, open) = ([600.0, 100.0], [200.0, 100.0]);
        assert_eq!(owner(other, covered, &screen), Some(other));
        assert_eq!(owner(other, covered, &only_app), None, "it's not recorded");
        assert_eq!(
            owner(app, covered, &only_app),
            Some(app),
            "through an overlay"
        );
        assert_eq!(owner(helper, open, &only_app), Some(app));
        assert_eq!(
            owner(app, [200.0, -4.0], &screen),
            None,
            "off the recording"
        );
    }

    #[test]
    fn a_never_app_is_not_read_through_its_helper() {
        let app = |name: &str| {
            Some(Wanted {
                pid: 1,
                name: name.into(),
                id: None,
            })
        };
        let reads = |apps: [Option<Wanted>; 2]| {
            one_is_known_and_none_blocked(apps, |app| app.name == "Never")
        };
        assert!(reads([app("Notes"), app("Notes")]));
        assert!(reads([None, app("Notes")]));
        assert!(!reads([None, app("Never")]));
        assert!(!reads([app("Never"), app("Notes")]));
        assert!(!reads([None, None]), "nobody knows whose it is");
    }
}
