//! Names the interface element under each click and mark of a capture while it records, so the
//! agent reads `clicked button "Save"` and not only where the click was. The screen has changed by
//! the time a recording stops, so nothing can look them up then.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use crate::annotate::capture::{SharedCaptureTelemetry, annotate_log, frontmost_external_pid};
use crate::annotate::collaborate::{ax, control};
use crate::annotate::model::{InteractionEvent, Mark, Shape, Stroke, TargetFrame};
use crate::annotate::screens::Rect;
use crate::annotate::sketch::{describe_mark, marks_of};

/// How often to check whether another app came to the front.
const CHECK_FRONT: Duration = Duration::from_millis(500);
/// A lookup that waited longer than this behind a slow app would name what is there now, which
/// may not be what they meant.
const STALE: Duration = Duration::from_secs(1);
/// How long a stopped recording waits for the last lookups.
const STOP_LIMIT: Duration = Duration::from_millis(600);

type Point = [f64; 2];

pub enum Spot {
    Click {
        t: u64,
        point: Point,
    },
    /// The newest strokes, which may still get more strokes of the same mark.
    Ink {
        strokes: Vec<Stroke>,
        frame: TargetFrame,
    },
}

pub struct Look {
    pub spot: Spot,
    pub asked_at: Instant,
}

/// What a mark is on. `from` is where an arrow or line starts, and `element` is where it ends.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkedElements {
    pub element: Option<String>,
    pub from: Option<String>,
}

impl MarkedElements {
    /// `inside` names what a region goes around, and `at` what a point is on.
    pub fn of(
        mark: &Mark,
        screen: Rect,
        inside: impl Fn(Rect) -> Option<String>,
        at: impl Fn(Point) -> Option<String>,
    ) -> Self {
        let region = on_screen(mark.box_norm, screen);
        let [x, y, w, h] = region;
        let end = |point: Option<[f32; 2]>| at(point_on_screen(point.unwrap_or_default(), screen));
        let element = match mark.shape {
            Shape::Circle | Shape::Mark => inside(region),
            Shape::Underline => at(above_underline(region)),
            Shape::Arrow | Shape::Line => end(mark.to),
            Shape::Tap | Shape::Pin => at([x + w / 2.0, y + h / 2.0]),
        };
        let from = match mark.shape {
            Shape::Arrow | Shape::Line => end(mark.from),
            _ => None,
        };
        Self { element, from }
    }
}

/// Where the words over an underline are.
pub fn above_underline([x, y, w, _]: Rect) -> Point {
    [x + w / 2.0, y - 8.0]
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

/// The names found so far. A mark goes by its start and end: it gets another end, and another
/// lookup, when more strokes join it, and its old ones back when those are undone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementNames {
    clicks: HashMap<u64, String>,
    marks: HashMap<(u64, u64), MarkedElements>,
}

impl ElementNames {
    pub fn put_on(&self, marks: &mut [Mark], events: &mut [InteractionEvent]) {
        for mark in marks {
            if let Some(on) = self.marks.get(&(mark.t0, mark.t1)) {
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
    /// Closes when the last lookup is done.
    done: mpsc::Receiver<()>,
}

impl ElementNamer {
    /// Names what `telemetry`'s session clicks and marks, until that session finishes.
    pub fn start(telemetry: &SharedCaptureTelemetry) -> Option<Self> {
        if !crate::ui::platform::accessibility_granted() {
            return None;
        }
        let (looks, asked) = flume::unbounded();
        let (working, done) = mpsc::channel();
        let names = Arc::new(Mutex::new(ElementNames::default()));
        let found = Arc::clone(&names);
        std::thread::Builder::new()
            .name("annotate-elements".into())
            .spawn(move || {
                run(&asked, &found);
                drop(working);
                ax::restore_manual_accessibility();
            })
            .inspect_err(|error| annotate_log(format!("No element names: {error}")))
            .ok()?;
        telemetry.name_elements_with(looks);
        Some(Self { names, done })
    }

    /// The names, once the session finished. Leaves out what a slow app hasn't answered yet.
    pub fn stop(self) -> ElementNames {
        if self.done.recv_timeout(STOP_LIMIT) == Err(mpsc::RecvTimeoutError::Timeout) {
            annotate_log("Saved without the last element names: an app was slow to answer");
        }
        std::mem::take(&mut *self.names.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn run(asked: &flume::Receiver<Look>, names: &Mutex<ElementNames>) {
    let mut front = None;
    loop {
        objc2::rc::autoreleasepool(|_| {
            let now = frontmost_external_pid();
            if now != front {
                front = now;
                if let Some(pid) = now.filter(|&pid| may_read(pid)) {
                    ax::prepare(pid);
                }
            }
        });
        match asked.recv_timeout(CHECK_FRONT) {
            Ok(look) => objc2::rc::autoreleasepool(|_| {
                answer(
                    look,
                    names,
                    |region| {
                        let center = [region[0] + region[2] / 2.0, region[1] + region[3] / 2.0];
                        may_read_at(center).then(|| ax::describe_in(region))?
                    },
                    |point| may_read_at(point).then(|| ax::describe_at(point))?,
                    |point| may_read_at(point).then(|| ax::describe_control_at(point))?,
                );
            }),
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Whether the app isn't one they set to Never allow.
fn may_read(pid: i32) -> bool {
    !ax::app_with(pid).is_some_and(|app| control::is_blocked(&app))
}

fn may_read_at(point: Point) -> bool {
    let Some(pid) = ax::pid_at(point).filter(|&pid| may_read(pid)) else {
        return false;
    };
    // The app under the pointer isn't always the one in front.
    ax::prepare(pid);
    true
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
    // The lookups run without the lock, because `stop` takes it while a slow one is still going.
    let names = || names.lock().unwrap_or_else(PoisonError::into_inner);
    match look.spot {
        Spot::Click { t, point } => {
            if let Some(name) = control_at(point) {
                names().clicks.insert(t, name);
            }
        }
        Spot::Ink { strokes, frame } => {
            if let Some(mark) = marks_of(&strokes).pop() {
                let on = MarkedElements::of(&mark, frame.rect(), inside, at);
                names().marks.insert((mark.t0, mark.t1), on);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::model::{SCALE, fixtures};
    use crate::annotate::sketch::newest_strokes;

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
            strokes: strokes.clone(),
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
            strokes: strokes.clone(),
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
            let newest = newest_strokes(&strokes).to_vec();
            let spot = Spot::Ink {
                strokes: newest,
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
        let all: Vec<Stroke> = close(0, 2)
            .chain(close(8_000, 8))
            .chain([pin])
            .chain(close(20_500, 1))
            .collect();
        let key = |mark: Mark| (mark.t0, mark.t1, mark.shape, mark.box_norm);
        for count in 1..=all.len() {
            let strokes = &all[..count];
            assert_eq!(
                marks_of(newest_strokes(strokes)).pop().map(key),
                marks_of(strokes).pop().map(key),
                "after {count} strokes"
            );
        }
        assert_eq!(newest_strokes(&all).len(), 1);
        assert!(newest_strokes(&[]).is_empty());
    }
}
