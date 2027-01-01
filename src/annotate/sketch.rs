use crate::annotate::model::*;
use std::f32::consts::PI;

pub fn bounds(points: &[[f32; 2]]) -> [f32; 4] {
    let Some(&[x, y]) = points.first() else {
        return [0.0; 4];
    };
    points.iter().fold([x, y, x, y], |b, p| {
        [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ]
    })
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

#[cfg(test)]
pub fn shape_of(stroke: &Stroke) -> Shape {
    ink_of(stroke).shape
}

/// One stroke's shape and what a mark needs from it, in normalized coordinates.
struct Ink {
    shape: Shape,
    /// What the stroke covers: a circle's loop without its lead-in or tail, else the whole stroke.
    region: [f32; 4],
    /// A one-stroke arrow's shaft start and tip.
    ends: Option<([f32; 2], [f32; 2])>,
}

fn ink_of(stroke: &Stroke) -> Ink {
    let norm = stroke.normalized_points();
    let region = bounds(&norm);
    let plain = |shape| Ink {
        shape,
        region,
        ends: None,
    };
    if stroke.pin.is_some() {
        return plain(Shape::Pin);
    }
    let points: Vec<_> = norm
        .iter()
        .map(|p| [p[0] * stroke.fw as f32, p[1] * stroke.fh as f32])
        .collect();
    let Some(&first) = points.first() else {
        return plain(Shape::Tap);
    };
    let b = bounds(&points);
    let (w, h) = (b[2] - b[0], b[3] - b[1]);
    let len: f32 = points.windows(2).map(|p| distance(p[0], p[1])).sum();
    let last = *points.last().unwrap();
    let chord = distance(first, last);
    let shoelace = points
        .windows(2)
        .map(|p| p[0][0] * p[1][1] - p[1][0] * p[0][1])
        .sum::<f32>()
        + last[0] * first[1]
        - first[0] * last[1];
    let loop_box = || loop_in(&points).map(|(i, j)| bounds(&norm[i..=j]));
    if w.hypot(h) < 14.0 {
        plain(Shape::Tap)
    } else if encloses(chord, 0.35, len, b, 0.5 * shoelace.abs()) {
        // A short tail or lead-in can still end close enough to count; what was circled is the
        // loop inside it. A stroke that goes round more than once keeps its whole box.
        Ink {
            shape: Shape::Circle,
            region: (len <= 1.5 * round(b))
                .then(loop_box)
                .flatten()
                .unwrap_or(region),
            ends: None,
        }
    } else if chord > 0.88 * len {
        plain(if w > 2.5 * h {
            Shape::Underline
        } else {
            Shape::Line
        })
    } else if let Some(region) = loop_box() {
        Ink {
            shape: Shape::Circle,
            region,
            ends: None,
        }
    } else if let Some(tip) = arrow_tip(&points, w.max(h)) {
        Ink {
            shape: Shape::Arrow,
            region,
            ends: Some((norm[0], norm[tip])),
        }
    } else {
        plain(Shape::Mark)
    }
}

/// The most points [`loop_in`] tries as a loop's ends.
const MAX_LOOP_POINTS: usize = 512;

/// Ramanujan's approximation of the perimeter of the ellipse filling box `b`.
fn round(b: [f32; 4]) -> f32 {
    let (w, h) = (b[2] - b[0], b[3] - b[1]);
    PI / 2.0 * (3.0 * (w + h) - ((3.0 * w + h) * (w + 3.0 * h)).sqrt())
}

/// Whether a path (pixels) with these measures goes round something: it ends within `max_gap` of
/// its long side of where it began, is longer than twice its long side, fills a third of its box,
/// and the box's short side is over 0.42 of its long side. Flatter loops, to 5:1, count too (a
/// wide cell or a line of text is circled with a flat loop) when they also close well within
/// their short side, so a flat C doesn't, and go round at most three times (with slack for
/// jitter), so a scribble over a line of text, which closes on itself and fills its box too,
/// doesn't either.
fn encloses(gap: f32, max_gap: f32, len: f32, b: [f32; 4], area: f32) -> bool {
    let (w, h) = (b[2] - b[0], b[3] - b[1]);
    let (big, small) = (w.max(h), w.min(h));
    gap < max_gap * big
        && len > 2.0 * big
        && small >= 18.0
        && area > 0.32 * w * h
        && (small > 0.42 * big || (small > 0.2 * big && gap < 0.6 * small && len <= 3.5 * round(b)))
}

/// The loop inside a stroke (pixels) that circles something once before or after a lead-in,
/// tail or overshoot: the stretch `i..=j`, at least 0.6 of the stroke's length, whose ends meet
/// (within 0.15 of its size), that [`encloses`] its box and goes round it at most one and a half
/// times. Of several, the one whose ends meet closest.
///
/// Trying every pair of ends is quadratic and imported strokes have no point cap, so the ends
/// are tried at every `step`th point only, but each stretch is judged by the recorded path's own
/// length and area (prefix sums over every point), so sampling can't hide backtracking or turns.
fn loop_in(points: &[[f32; 2]]) -> Option<(usize, usize)> {
    let n = points.len();
    if n < 3 {
        return None;
    }
    // Length along the path, and twice the shoelace area, up to each point (f64: pixel products
    // are too big to subtract precisely in f32, and long strokes add up many segments).
    let mut run = Vec::with_capacity(n);
    let mut twice_area = Vec::with_capacity(n);
    run.push(0.0f64);
    twice_area.push(0.0f64);
    for p in points.windows(2) {
        run.push(run.last().unwrap() + distance(p[0], p[1]) as f64);
        twice_area.push(
            twice_area.last().unwrap() + p[0][0] as f64 * p[1][1] as f64
                - p[1][0] as f64 * p[0][1] as f64,
        );
    }
    let total = run[n - 1];
    let step = n.div_ceil(MAX_LOOP_POINTS);
    let mut ends: Vec<usize> = (0..n).step_by(step).collect();
    if ends.last() != Some(&(n - 1)) {
        ends.push(n - 1);
    }
    let mut best: Option<(f32, usize, usize)> = None;
    for (k, &i) in ends.iter().enumerate() {
        let a = points[i];
        let mut b = [a[0], a[1], a[0], a[1]];
        for &j in &ends[k + 1..] {
            let z = points[j];
            b = [
                b[0].min(z[0]),
                b[1].min(z[1]),
                b[2].max(z[0]),
                b[3].max(z[1]),
            ];
            let len = run[j] - run[i];
            if len < 0.6 * total {
                continue;
            }
            let gap = distance(a, z);
            let closeness = gap / (b[2] - b[0]).max(b[3] - b[1]);
            if best.is_some_and(|(c, ..)| closeness >= c) {
                continue;
            }
            let len = len as f32;
            let twice = twice_area[j] - twice_area[i] + z[0] as f64 * a[1] as f64
                - a[0] as f64 * z[1] as f64;
            if len <= 1.5 * round(b) && encloses(gap, 0.15, len, b, 0.5 * twice.abs() as f32) {
                best = Some((closeness, i, j));
            }
        }
    }
    best.map(|(_, i, j)| (i, j))
}

/// How far `p` is from the line through `a` and `b`.
fn off_line(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    ((b[0] - a[0]) * (a[1] - p[1]) - (a[0] - p[0]) * (b[1] - a[1])).abs() / distance(a, b)
}

/// The tip of an arrow drawn in one stroke (pixels, `big` its box's long side): a straight shaft
/// from the first point to the tip, where the stroke turns back into one or two straight barbs
/// that end behind the tip, and the head reaches both sides of the shaft. Two barbs (out, back
/// and out again) are each at most 0.9 of the shaft; a lone barb, which must then run on across
/// the shaft, is at most 0.6 of it and clearly off it. An underline whose end hooks back to one
/// side, check marks, V's and zigzags fail.
fn arrow_tip(points: &[[f32; 2]], big: f32) -> Option<usize> {
    let start = points[0];
    // The tip is where the stroke first heads back toward its start, once half its size away.
    let mut tip = 0;
    let mut turned = false;
    for (i, &p) in points.iter().enumerate() {
        let (d, far) = (distance(start, p), distance(start, points[tip]));
        if d >= far {
            tip = i;
        } else if far >= 0.5 * big && d < 0.85 * far {
            turned = true;
            break;
        }
    }
    let t = points[tip];
    let shaft = distance(start, t);
    if !turned
        || points[..tip]
            .iter()
            .any(|&p| off_line(p, start, t) > 0.1 * shaft)
    {
        return None;
    }
    // The direction the shaft arrives in, over its last 30%.
    let arc: f32 = points[..=tip]
        .windows(2)
        .map(|p| distance(p[0], p[1]))
        .sum();
    let mut run = 0.0;
    let back = (0..tip)
        .find(|&i| {
            run += distance(points[i], points[i + 1]);
            run >= 0.7 * arc
        })
        .unwrap_or(0);
    let along = distance(points[back], t);
    if along < 1.0 {
        return None;
    }
    let dir = [
        (t[0] - points[back][0]) / along,
        (t[1] - points[back][1]) / along,
    ];
    // Barbs: runs away from the tip by at least `slack`, each from the nearest point before it.
    let slack = 0.15 * shaft;
    let mut barbs: Vec<(usize, usize)> = Vec::new();
    let (mut out, mut near, mut rising) = (tip, tip, true);
    for (i, &p) in points.iter().enumerate().skip(tip + 1) {
        if (p[0] - t[0]) * dir[0] + (p[1] - t[1]) * dir[1] > slack {
            return None;
        }
        let d = distance(t, p);
        if rising {
            if d >= distance(t, points[out]) {
                out = i;
            } else if d < distance(t, points[out]) - slack {
                barbs.push((near, out));
                (near, rising) = (i, false);
            }
        } else if d <= distance(t, points[near]) {
            near = i;
        } else if d > distance(t, points[near]) + slack {
            (out, rising) = (i, true);
        }
    }
    if rising && distance(t, points[out]) >= slack {
        barbs.push((near, out));
    }
    let cos = |deg: f32| deg.to_radians().cos();
    // Each barb's length and the cosine of its angle to the shaft pointing back.
    let mut measured = Vec::with_capacity(barbs.len());
    for (from, end) in barbs {
        let (a, z) = (points[from], points[end]);
        let span = distance(a, z);
        if points[from..=end]
            .iter()
            .any(|&p| off_line(p, a, z) > 0.15 * span)
        {
            return None;
        }
        let e = [z[0] - t[0], z[1] - t[1]];
        let d = e[0].hypot(e[1]);
        let c = -(e[0] * dir[0] + e[1] * dir[1]) / d;
        if d > 0.9 * shaft || c < cos(75.0) {
            return None;
        }
        measured.push((d, c));
    }
    let head = match measured[..] {
        [(d, c)] => d <= 0.6 * shaft && c <= cos(15.0),
        [(_, c0), (_, c1)] => c0.max(c1) <= cos(5.0),
        _ => false,
    };
    // The head spreads to both sides of the shaft; an underline that hooks back doesn't.
    let side = |p: [f32; 2]| dir[0] * (p[1] - t[1]) - dir[1] * (p[0] - t[0]);
    let reach = |sign: f32| {
        points[tip..]
            .iter()
            .map(|&p| sign * side(p))
            .fold(0.0, f32::max)
    };
    let (left, right) = (reach(1.0), reach(-1.0));
    (head && left.min(right) > 0.3 * left.max(right)).then_some(tip)
}

/// The strokes of each mark.
fn mark_groups(strokes: &[Stroke]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, stroke) in strokes.iter().enumerate().filter(|(_, s)| !s.laser) {
        if let Some(group) = groups.last_mut() {
            let prev = &strokes[*group.last().unwrap()];
            if prev.pin.is_none()
                && stroke.pin.is_none()
                && stroke.t0.saturating_sub(prev.t1) <= MARK_GAP_MS
                && group.len() < MAX_MARK_STROKES
            {
                group.push(i);
                continue;
            }
        }
        groups.push(vec![i]);
    }
    groups
}

/// The strokes of the newest mark.
pub fn newest_strokes(strokes: &[Stroke]) -> Vec<Stroke> {
    let newest = mark_groups(strokes).pop().unwrap_or_default();
    newest.into_iter().map(|i| strokes[i].clone()).collect()
}

pub fn marks_of(strokes: &[Stroke]) -> Vec<Mark> {
    let groups = mark_groups(strokes);
    groups
        .into_iter()
        .enumerate()
        .map(|(i, group)| {
            let first = &strokes[group[0]];
            let all: Vec<_> = group
                .iter()
                .flat_map(|&j| strokes[j].normalized_points())
                .collect();
            let mut mark = Mark {
                id: format!("m{}", i + 1),
                t0: first.t0,
                t1: group
                    .iter()
                    .map(|&j| strokes[j].t1)
                    .max()
                    .unwrap_or(first.t1),
                box_norm: bounds(&all),
                shape: Shape::Mark,
                from: None,
                to: None,
                pin: first.pin,
                strokes: group.clone(),
                element: None,
                from_element: None,
                description: String::new(),
                frame: None,
            };
            if first.pin.is_some() {
                let [x, y] = first
                    .normalized_points()
                    .first()
                    .copied()
                    .unwrap_or([0.0; 2]);
                mark.box_norm = [x, y, x, y];
                mark.shape = Shape::Pin;
            } else {
                let mut sized: Vec<_> = group
                    .iter()
                    .map(|&j| {
                        let s = &strokes[j];
                        let pts = s.normalized_points();
                        let b = bounds(&pts);
                        let size = (b[2] - b[0]) * s.fw as f32 + (b[3] - b[1]) * s.fh as f32;
                        (s, ink_of(s), b, pts, size)
                    })
                    .collect();
                sized.sort_by(|a, b| b.4.total_cmp(&a.4));
                let (main, ink, _, pts, _) = &sized[0];
                let shape = &ink.shape;
                let rest = &sized[1..];
                let a = pts.first().copied().unwrap_or([0.0; 2]);
                let z = pts.last().copied().unwrap_or(a);
                if matches!(shape, Shape::Line | Shape::Underline) && (1..=2).contains(&rest.len())
                {
                    let px = |p: [f32; 2]| [p[0] * main.fw as f32, p[1] * main.fh as f32];
                    let len = distance(px(a), px(z));
                    let near = |p| {
                        rest.iter().all(|r| {
                            distance(
                                px([(r.2[0] + r.2[2]) / 2.0, (r.2[1] + r.2[3]) / 2.0]),
                                px(p),
                            ) < 0.35 * len
                        })
                    };
                    if near(z) || near(a) {
                        mark.shape = Shape::Arrow;
                        mark.from = Some(if near(z) { a } else { z });
                        mark.to = Some(if near(z) { z } else { a });
                    }
                }
                if mark.shape != Shape::Arrow
                    && (rest.iter().all(|r| r.1.shape == *shape) || *shape == Shape::Circle)
                {
                    match shape {
                        Shape::Circle => {
                            mark.shape = Shape::Circle;
                            // What was circled: the loops, without any lead-in or tail.
                            mark.box_norm = if rest.iter().all(|r| r.1.shape == Shape::Circle) {
                                bounds(
                                    &sized
                                        .iter()
                                        .flat_map(|r| {
                                            let [x0, y0, x1, y1] = r.1.region;
                                            [[x0, y0], [x1, y1]]
                                        })
                                        .collect::<Vec<_>>(),
                                )
                            } else {
                                ink.region
                            };
                        }
                        Shape::Line if rest.is_empty() => {
                            mark.shape = Shape::Line;
                            mark.from = Some(a);
                            mark.to = Some(z);
                        }
                        Shape::Arrow if rest.is_empty() => {
                            mark.shape = Shape::Arrow;
                            mark.from = ink.ends.map(|e| e.0);
                            mark.to = ink.ends.map(|e| e.1);
                        }
                        Shape::Tap | Shape::Underline => mark.shape = *shape,
                        _ => {}
                    }
                }
            }
            mark.description = describe_mark(&mark);
            mark
        })
        .collect()
}

fn at([x, y]: [f32; 2]) -> String {
    format!("x {x:.2}, y {y:.2}")
}

pub fn describe_mark(mark: &Mark) -> String {
    mark_text(mark, true)
}

/// `describe_mark` without the coordinates of what it names. `None` when it names nothing.
pub fn name_mark(mark: &Mark) -> Option<String> {
    (mark.element.is_some() || mark.from_element.is_some()).then(|| mark_text(mark, false))
}

fn mark_text(mark: &Mark, with_places: bool) -> String {
    let [x0, y0, x1, y1] = mark.box_norm;
    let many = if mark.strokes.len() > 1 {
        format!(" ({} strokes)", mark.strokes.len())
    } else {
        String::new()
    };
    let named = |element: &Option<String>, place: &str| {
        let element = element.as_ref()?;
        Some(if with_places {
            format!("{element} ({place})")
        } else {
            element.clone()
        })
    };
    let on = |place: String| named(&mark.element, &place).unwrap_or(place);
    let region = || {
        let place = format!("x {x0:.2}–{x1:.2}, y {y0:.2}–{y1:.2}");
        named(&mark.element, &place).unwrap_or_else(|| format!("region {place}"))
    };
    let from = || {
        let place = at(mark.from.unwrap_or([x0, y0]));
        named(&mark.from_element, &place).unwrap_or(place)
    };
    let to = || on(at(mark.to.unwrap_or([x1, y1])));
    match mark.shape {
        Shape::Circle => format!("circled {}{many}", region()),
        Shape::Underline => {
            let place = format!("x {x0:.2}–{x1:.2} at y {:.2}", (y0 + y1) / 2.0);
            format!("underlined {}{many}", on(place))
        }
        Shape::Line => format!("drew a line from {} to {}", from(), to()),
        Shape::Arrow => format!("drew an arrow from {} pointing to {}", from(), to()),
        Shape::Pin => format!("pin {} at {}", mark.pin.unwrap_or(1), on(at([x0, y0]))),
        Shape::Tap => {
            let center = at([(x0 + x1) / 2.0, (y0 + y1) / 2.0]);
            format!("tapped {}{many}", on(center))
        }
        Shape::Mark => format!("marked {}{many}", region()),
    }
}

pub fn marks_on<'a>(keyframe: &Keyframe, marks: &'a [Mark]) -> Vec<&'a Mark> {
    let mut shown: Vec<&Mark> = marks
        .iter()
        .filter(|m| {
            !m.strokes.is_empty()
                && (keyframe.mark_id.as_ref() == Some(&m.id)
                    || (!keyframe.file.is_empty() && m.frame.as_ref() == Some(&keyframe.file)))
        })
        .collect();
    shown.sort_by_key(|m| m.t0);
    shown
}

pub fn settled_events(events: &[InteractionEvent]) -> Vec<InteractionEvent> {
    let mut sorted = events.to_vec();
    sorted.sort_by_key(InteractionEvent::timestamp_ms);
    let mut out: Vec<InteractionEvent> = Vec::new();
    for mut event in sorted {
        let prior = out.iter().rposition(|prev| match (prev, &event) {
            (
                InteractionEvent::Click {
                    t: a,
                    x: x0,
                    y: y0,
                    button: b0,
                    ..
                },
                InteractionEvent::Click {
                    t: b,
                    x: x1,
                    y: y1,
                    button: b1,
                    ..
                },
            ) => b0 == b1 && b.saturating_sub(*a) <= 650 && (x1 - x0).hypot(y1 - y0) <= 0.03,
            (InteractionEvent::Scroll { t: a, .. }, InteractionEvent::Scroll { t: b, .. }) => {
                b.saturating_sub(*a) < 1500
            }
            (InteractionEvent::Point { t: a, .. }, InteractionEvent::Point { t: b, .. }) => {
                b.saturating_sub(*a) < 1000
            }
            _ => false,
        });
        if let Some(i) = prior {
            if let (
                InteractionEvent::Scroll { dx, dy, .. },
                InteractionEvent::Scroll { dx: px, dy: py, .. },
            ) = (&mut event, &out[i])
            {
                *dx += px;
                *dy += py;
            }
            // The first press is the one they aimed, and it can take the element away.
            if let (
                InteractionEvent::Click { element, .. },
                InteractionEvent::Click { element: first, .. },
            ) = (&mut event, &out[i])
                && first.is_some()
            {
                element.clone_from(first);
            }
            out.remove(i);
        }
        out.push(event);
    }
    out
}

pub(crate) fn direction(dx: f32, dy: f32, threshold: f32) -> String {
    let h = if dx.abs() > threshold {
        if dx > 0.0 { "right" } else { "left" }
    } else {
        ""
    };
    let v = if dy.abs() > threshold {
        if dy > 0.0 { "down" } else { "up" }
    } else {
        ""
    };
    let parts = if dx.abs() > 2.0 * dy.abs() {
        vec![h]
    } else if dy.abs() > 2.0 * dx.abs() {
        vec![v]
    } else {
        vec![v, h]
    };
    let text = parts
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" and ");
    if text.is_empty() {
        "a little".into()
    } else {
        text
    }
}

pub fn describe_event(event: &InteractionEvent) -> String {
    match event {
        InteractionEvent::Click { x, y, element, .. } => {
            let on = element
                .as_ref()
                .map_or_else(String::new, |element| format!("{element} "));
            format!("clicked {on}({})", at([*x, *y]))
        }
        InteractionEvent::Drag { x0, y0, x1, y1, .. } => format!(
            "dragged {} ({} → {})",
            direction(x1 - x0, y1 - y0, 0.04),
            at([*x0, *y0]),
            at([*x1, *y1])
        ),
        InteractionEvent::Scroll { dx, dy, .. } => {
            format!("scrolled {}", direction(*dx, *dy, 0.0))
        }
        InteractionEvent::Point { x, y, .. } => format!("pointed at ({})", at([*x, *y])),
        InteractionEvent::Key { shortcut, .. } => format!("pressed {shortcut}"),
    }
}

/// `describe_event` without the coordinates of what it names. `None` when it names nothing.
pub fn name_event(event: &InteractionEvent) -> Option<String> {
    match event {
        InteractionEvent::Click { element, .. } => Some(format!("clicked {}", element.as_ref()?)),
        _ => None,
    }
}

pub fn target_label(target: &TargetInfo) -> String {
    let mut label = target.app.clone().unwrap_or_else(|| "Display".into());
    if let Some(title) = &target.window_title
        && !title.is_empty()
        && Some(title.as_str()) != target.app.as_deref()
    {
        label.push_str(&format!(" “{title}”"));
    }
    label
}

pub fn summary_markdown(bundle: &CaptureBundle, bundle_dir: &std::path::Path) -> String {
    let mut out = format!(
        "[Bespoke annotation {} · {} · {}]\n",
        format_clock(bundle.duration_ms),
        target_label(&bundle.target),
        bundle_dir.display()
    );
    if let Some(crop) = &bundle.autocrop {
        out.push_str(&format!(
            "Cropped to: {} (full frames in {}/)\n",
            crop.label, crop.full_frames
        ));
    }
    if let Some(missing) = &bundle.transcript.missing
        && bundle.transcript.text.trim().is_empty()
    {
        out.push_str(&format!("No transcript: {}\n", missing.reason));
    }
    if !bundle.keyframes.is_empty() {
        for frame in &bundle.keyframes {
            let clock = format_clock(frame.t);
            match frame
                .said
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(said) => {
                    // A mark without a name adds nothing to the picture of it.
                    let action = if frame.action.is_some() || frame.reason == KeyframeReason::Click
                    {
                        frame.short_action()
                    } else {
                        ""
                    };
                    let action_marker = if action.is_empty() {
                        String::new()
                    } else {
                        format!(" [{action}]")
                    };
                    out.push_str(&format!(
                        "- #{} ({clock}){action_marker} “{said}”\n",
                        frame.index
                    ));
                }
                None => out.push_str(&format!("- #{} ({clock}) {}\n", frame.index, frame.event)),
            }
        }
    } else if !bundle.transcript.text.trim().is_empty() {
        out.push_str(&format!("“{}”\n", bundle.transcript.text.trim()));
    }
    out
}

/// A ⇧-click pin shows live only as a brief ring at the click, gone in this long; the pin itself
/// stays data (keyframes, summary). Ordinary clicks draw nothing live.
pub const PIN_PULSE_MS: u64 = 350;

/// The live pulse for a pin dropped `age_ms` ago: a thin ring's radius (points) and opacity. It
/// grows out fast and slows (ease-out cubic) while it fades to nothing.
pub fn pin_pulse(age_ms: u64) -> Option<(f32, f32)> {
    if age_ms >= PIN_PULSE_MS {
        return None;
    }
    let p = age_ms as f32 / PIN_PULSE_MS as f32;
    let grow = 1.0 - (1.0 - p).powi(3);
    Some((4.0 + 10.0 * grow, 0.55 * (1.0 - p) * (1.0 - p)))
}

const INK_HOLD_MS: u64 = 650;
const INK_FADE_MS: u64 = 650;

pub fn ink_opacity(age_ms: u64) -> Option<f32> {
    if age_ms >= INK_HOLD_MS + INK_FADE_MS {
        return None;
    }
    let faded = age_ms.saturating_sub(INK_HOLD_MS) as f32 / INK_FADE_MS as f32;
    Some((1.0 - faded) * (1.0 - faded))
}

/// Extracts the active `[now_ms - tail_ms, now_ms]` window of a timed laser stroke,
/// linearly interpolating the exact tail cutoff point at `t_cutoff` so the tail
/// glides continuously along the path at 120Hz instead of snapping vertex-by-vertex.
pub fn slice_laser_window(
    timed_points: &[(f32, f32, u64)],
    now_ms: u64,
    tail_ms: u64,
    to_screen: impl Fn(f32, f32) -> [f32; 2],
) -> Vec<([f32; 2], f32)> {
    if timed_points.is_empty() || tail_ms == 0 {
        return Vec::new();
    }
    let cutoff = now_ms.saturating_sub(tail_ms);
    let mut out = Vec::with_capacity(timed_points.len() + 1);

    for (idx, &(nx, ny, t)) in timed_points.iter().enumerate() {
        if t > now_ms.saturating_add(50) {
            break;
        }
        if t < cutoff {
            if let Some(&(nx1, ny1, t1)) = timed_points.get(idx + 1)
                && t1 >= cutoff
                && t1 > t
            {
                let frac = ((cutoff - t) as f32 / (t1 - t) as f32).clamp(0.0, 1.0);
                let p0 = to_screen(nx, ny);
                let p1 = to_screen(nx1, ny1);
                out.push((lerp(p0, p1, frac), 0.0));
            }
            continue;
        }
        let age_ms = now_ms.saturating_sub(t);
        let life = (1.0 - age_ms as f32 / tail_ms as f32).clamp(0.0, 1.0);
        out.push((to_screen(nx, ny), life));
    }
    out
}

pub fn smooth_laser_points(points: &[([f32; 2], f32)]) -> Vec<([f32; 2], f32)> {
    if points.is_empty() {
        return Vec::new();
    }
    if points.len() == 1 {
        return vec![points[0]];
    }

    let streamline_alpha = 0.47_f32;
    let mut filtered = Vec::with_capacity(points.len() + 1);
    filtered.push(points[0]);
    for &(pt, life) in &points[1..] {
        let prev = filtered.last().unwrap().0;
        let next_pt = lerp(prev, pt, streamline_alpha);
        if distance(prev, next_pt) >= 0.4 {
            filtered.push((next_pt, life));
        }
    }
    if let Some(&last) = points.last() {
        let prev = filtered.last().unwrap().0;
        if distance(prev, last.0) >= 0.4 {
            filtered.push((lerp(prev, last.0, 0.65), last.1));
            filtered.push(last);
        } else if let Some(slot) = filtered.last_mut() {
            *slot = last;
        }
    }

    if filtered.len() < 2 {
        return filtered;
    }

    let mut curve = Vec::with_capacity(filtered.len() * 6);
    if filtered.len() == 2 {
        let (a, la) = filtered[0];
        let (b, lb) = filtered[1];
        let steps = (distance(a, b) / 2.5).ceil().clamp(2.0, 16.0) as usize;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            curve.push((lerp(a, b, t), la + (lb - la) * t));
        }
    } else {
        let first = filtered[0];
        let second = filtered[1];
        let m0 = (lerp(first.0, second.0, 0.5), (first.1 + second.1) * 0.5);
        let start_steps = (distance(first.0, m0.0) / 2.5).ceil().clamp(2.0, 8.0) as usize;
        for s in 0..start_steps {
            let t = s as f32 / start_steps as f32;
            curve.push((lerp(first.0, m0.0, t), first.1 + (m0.1 - first.1) * t));
        }
        for i in 1..filtered.len() - 1 {
            let prev = filtered[i - 1];
            let ctrl = filtered[i];
            let next = filtered[i + 1];
            let a = (lerp(prev.0, ctrl.0, 0.5), (prev.1 + ctrl.1) * 0.5);
            let b = if i + 1 == filtered.len() - 1 {
                next
            } else {
                (lerp(ctrl.0, next.0, 0.5), (ctrl.1 + next.1) * 0.5)
            };
            let span_len = distance(a.0, ctrl.0) + distance(ctrl.0, b.0);
            let steps = (span_len / 2.2).ceil().clamp(3.0, 14.0) as usize;
            for s in 0..steps {
                let u = s as f32 / steps as f32;
                let inv = 1.0 - u;
                let x = inv * inv * a.0[0] + 2.0 * inv * u * ctrl.0[0] + u * u * b.0[0];
                let y = inv * inv * a.0[1] + 2.0 * inv * u * ctrl.0[1] + u * u * b.0[1];
                let life = inv * inv * a.1 + 2.0 * inv * u * ctrl.1 + u * u * b.1;
                curve.push(([x, y], life));
            }
        }
        if let Some(&last) = filtered.last() {
            curve.push(last);
        }
    }

    let mut lengths = Vec::with_capacity(curve.len());
    let mut total_len = 0.0_f32;
    lengths.push(0.0_f32);
    for pair in curve.windows(2) {
        total_len += distance(pair[0].0, pair[1].0);
        lengths.push(total_len);
    }
    let taper_dist = total_len.clamp(16.0, 140.0);
    for (idx, item) in curve.iter_mut().enumerate() {
        let s = lengths[idx];
        let u = (s / taper_dist).clamp(0.0, 1.0);
        let arc_taper = u * (2.0 - u);
        let life = item.1.clamp(0.0, 1.0);
        let time_taper = life * life * (3.0 - 2.0 * life);
        item.1 = (arc_taper * time_taper).clamp(0.0, 1.0);
    }
    curve
}

pub const LIVE_INK_SIZE: f32 = 4.5;
pub const FIRST_PRESSURE: f32 = 0.85;
pub const MOST_PRESSURE: f32 = 1.08;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PenPoint {
    pub at: [f32; 2],
    pub pressure: f32,
}

pub fn next_pressure(pressure: f32, moved_since_last_sample: f32) -> f32 {
    let speed = (moved_since_last_sample / 14.0).clamp(0.0, 1.0);
    let target = MOST_PRESSURE - 0.36 * speed;
    pressure + (target - pressure) * 0.32
}

pub fn pen_outline(points: &[PenPoint], size: f32) -> Vec<[f32; 2]> {
    const CAP_STEPS: usize = 8;
    let mut line = points.to_vec();
    line.dedup_by_key(|point| point.at);
    let (Some(&first), Some(&last)) = (line.first(), line.last()) else {
        return Vec::new();
    };
    let side = |i: usize| {
        let (from, to) = (
            line[i.saturating_sub(1)].at,
            line[(i + 1).min(line.len() - 1)].at,
        );
        let length = distance(from, to);
        let across = if length > f32::EPSILON {
            mul(normal(sub(to, from)), length.recip())
        } else {
            [0.0, 1.0]
        };
        mul(across, size * line[i].pressure / 2.0)
    };
    let cap = |center: [f32; 2], from: [f32; 2]| {
        (1..CAP_STEPS).map(move |step| {
            let angle = PI * step as f32 / CAP_STEPS as f32;
            rotate(add(center, from), center, angle)
        })
    };
    let end = line.len() - 1;
    let mut outline: Vec<_> = (0..=end).map(|i| add(line[i].at, side(i))).collect();
    outline.extend(cap(last.at, side(end)));
    outline.extend((0..=end).rev().map(|i| sub(line[i].at, side(i))));
    outline.extend(cap(first.at, mul(side(0), -1.0)));
    outline.push(outline[0]);
    outline
}

pub fn smooth_ink_points(points: &[[f32; 2]]) -> Vec<([f32; 2], f32)> {
    if points.is_empty() {
        return Vec::new();
    }
    if points.len() == 1 {
        return vec![(points[0], FIRST_PRESSURE)];
    }
    let streamline_alpha = 0.45_f32;
    let mut filtered = Vec::with_capacity(points.len() + 1);
    filtered.push((points[0], FIRST_PRESSURE));
    let mut pressure = FIRST_PRESSURE;
    for &pt in &points[1..] {
        let prev = filtered.last().unwrap().0;
        let next_pt = lerp(prev, pt, streamline_alpha);
        let d = distance(prev, next_pt);
        if d >= 0.5 {
            pressure = next_pressure(pressure, d);
            filtered.push((next_pt, pressure));
        }
    }
    if let Some(&last) = points.last() {
        let prev = filtered.last().unwrap().0;
        if distance(prev, last) >= 0.5 {
            filtered.push((last, pressure));
        } else if let Some(slot) = filtered.last_mut() {
            slot.0 = last;
        }
    }
    if filtered.len() <= 2 {
        return filtered;
    }
    let mut curve = Vec::with_capacity(filtered.len() * 4);
    curve.push(filtered[0]);
    for i in 1..filtered.len() - 1 {
        let prev = filtered[i - 1];
        let ctrl = filtered[i];
        let next = filtered[i + 1];
        let a = (lerp(prev.0, ctrl.0, 0.5), (prev.1 + ctrl.1) * 0.5);
        let b = if i + 1 == filtered.len() - 1 {
            next
        } else {
            (lerp(ctrl.0, next.0, 0.5), (ctrl.1 + next.1) * 0.5)
        };
        let steps = ((distance(a.0, ctrl.0) + distance(ctrl.0, b.0)) / 3.0)
            .ceil()
            .clamp(2.0, 8.0) as usize;
        for s in 0..steps {
            let u = s as f32 / steps as f32;
            let inv = 1.0 - u;
            let x = inv * inv * a.0[0] + 2.0 * inv * u * ctrl.0[0] + u * u * b.0[0];
            let y = inv * inv * a.0[1] + 2.0 * inv * u * ctrl.0[1] + u * u * b.0[1];
            let w = inv * inv * a.1 + 2.0 * inv * u * ctrl.1 + u * u * b.1;
            curve.push(([x, y], w));
        }
    }
    if let Some(&last) = filtered.last() {
        curve.push(last);
    }
    curve
}

fn add(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] + b[0], a[1] + b[1]]
}
fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}
fn mul(a: [f32; 2], n: f32) -> [f32; 2] {
    [a[0] * n, a[1] * n]
}
fn lerp(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    add(a, mul(sub(b, a), t))
}
fn dot(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}
fn normal(a: [f32; 2]) -> [f32; 2] {
    [a[1], -a[0]]
}
fn rotate(point: [f32; 2], center: [f32; 2], angle: f32) -> [f32; 2] {
    let p = sub(point, center);
    let (sin, cos) = angle.sin_cos();
    add(center, [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos])
}

struct StrokePoint {
    point: [f32; 2],
    vector: [f32; 2],
    distance: f32,
    length: f32,
}

/// Completed-stroke variant of perfect-freehand's streamline/pressure/outline pipeline.
/// Adapted from perfect-freehand 1.2.2, Copyright (c) 2021 Stephen Ruiz Ltd.
///
/// MIT License: Permission is hereby granted, free of charge, to any person obtaining
/// a copy of this software and associated documentation files (the "Software"), to
/// deal in the Software without restriction, including without limitation the rights
/// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
/// the Software, and to permit persons to whom the Software is furnished to do so,
/// subject to the following conditions: The above copyright notice and this
/// permission notice shall be included in all copies or substantial portions of the
/// Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
/// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
/// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
/// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
/// WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
/// CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
pub fn freehand_outline(points: &[[f32; 2]], size: f32) -> Vec<[f32; 2]> {
    if !size.is_finite() || size <= 0.0 {
        return Vec::new();
    }
    let mut input: Vec<_> = points
        .iter()
        .copied()
        .filter(|p| p.iter().all(|v| v.is_finite()))
        .collect();
    input.dedup();
    if input.is_empty() {
        return Vec::new();
    }
    let radius = |pressure: f32| size * (0.5 - 0.5 * (0.5 - pressure));
    if input.len() == 1 {
        let r = radius(0.25).max(0.01);
        let center = input[0];
        let mut circle: Vec<_> = (0..32)
            .map(|i| {
                let angle = 2.0 * PI * i as f32 / 32.0;
                add(center, [r * angle.cos(), r * angle.sin()])
            })
            .collect();
        circle.push(circle[0]);
        return circle;
    }
    if input.len() == 2 {
        let (a, b) = (input[0], input[1]);
        input = (0..=4).map(|i| lerp(a, b, i as f32 / 4.0)).collect();
    }
    let mut samples = vec![StrokePoint {
        point: input[0],
        vector: [0.0; 2],
        distance: 0.0,
        length: 0.0,
    }];
    let mut length = 0.0;
    let mut has_minimum_length = false;
    for (i, &p) in input.iter().enumerate().skip(1) {
        let prev = samples.last().unwrap().point;
        let point = if i == input.len() - 1 {
            p
        } else {
            lerp(prev, p, 0.15 + 0.5 * 0.85)
        };
        let d = distance(prev, point);
        if d <= f32::EPSILON {
            continue;
        }
        length += d;
        if i < input.len() - 1 && !has_minimum_length {
            if length < size {
                continue;
            }
            has_minimum_length = true;
        }
        samples.push(StrokePoint {
            point,
            vector: mul(sub(prev, point), d.recip()),
            distance: d,
            length,
        });
    }
    if samples.len() == 1 {
        return freehand_outline(&[samples[0].point], size);
    }
    samples[0].vector = samples[1].vector;
    let simulate = |pressure: f32, d: f32| {
        let speed = (d / size).min(1.0);
        (pressure + (1.0 - speed - pressure) * (speed * 0.275)).min(1.0)
    };
    let mut pressure = 0.25;
    for sample in samples.iter().take(10) {
        pressure = (pressure + simulate(pressure, sample.distance)) / 2.0;
    }
    let min_distance = (size * 0.5).powi(2);
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut prev_vector = samples[0].vector;
    let mut prev_left = samples[0].point;
    let mut prev_right = prev_left;
    let mut sharp = false;
    let mut end_radius = radius(pressure);
    for (i, sample) in samples.iter().enumerate() {
        let last = i == samples.len() - 1;
        if !last && length - sample.length < 3.0 {
            continue;
        }
        let p = simulate(pressure, sample.distance);
        let r = radius(p).max(0.01);
        end_radius = r;
        let next = samples.get(i + 1).unwrap_or(sample).vector;
        let turn = dot(sample.vector, next);
        let sharp_next = turn < 0.0;
        if (dot(sample.vector, prev_vector) < 0.0 && !sharp) || sharp_next {
            let offset = mul(normal(prev_vector), r);
            for step in 0..=13 {
                let angle = PI * step as f32 / 13.0;
                prev_left = rotate(sub(sample.point, offset), sample.point, angle);
                prev_right = rotate(add(sample.point, offset), sample.point, -angle);
                left.push(prev_left);
                right.push(prev_right);
            }
            sharp = sharp_next;
            continue;
        }
        sharp = false;
        let offset = mul(
            normal(if last {
                sample.vector
            } else {
                lerp(next, sample.vector, turn)
            }),
            r,
        );
        let l = sub(sample.point, offset);
        let r = add(sample.point, offset);
        if last || i <= 1 || dot(sub(prev_left, l), sub(prev_left, l)) > min_distance {
            left.push(l);
            prev_left = l;
        }
        if last || i <= 1 || dot(sub(prev_right, r), sub(prev_right, r)) > min_distance {
            right.push(r);
            prev_right = r;
        }
        pressure = p;
        prev_vector = sample.vector;
    }
    let end = samples.last().unwrap().point;
    let cap = add(
        end,
        mul(
            normal(mul(samples.last().unwrap().vector, -1.0)),
            end_radius,
        ),
    );
    for step in 1..14 {
        left.push(rotate(cap, end, PI * step as f32 / 14.0));
    }
    let start_right = right.first().copied();
    left.extend(right.into_iter().rev());
    if let Some(p) = start_right {
        for step in 1..=13 {
            left.push(rotate(p, samples[0].point, PI * step as f32 / 13.0));
        }
    }
    smooth_closed_polygon(&left)
}

fn smooth_closed_polygon(poly: &[[f32; 2]]) -> Vec<[f32; 2]> {
    if poly.len() < 4 {
        return poly.to_vec();
    }
    let n = poly.len();
    let mut out = Vec::with_capacity(n * 4);
    for i in 0..n {
        let prev = poly[(i + n - 1) % n];
        let ctrl = poly[i];
        let next = poly[(i + 1) % n];
        let a = lerp(prev, ctrl, 0.5);
        let b = lerp(ctrl, next, 0.5);
        for s in 0..4 {
            let u = s as f32 / 4.0;
            let inv = 1.0 - u;
            out.push([
                inv * inv * a[0] + 2.0 * inv * u * ctrl[0] + u * u * b[0],
                inv * inv * a[1] + 2.0 * inv * u * ctrl[1] + u * u * b[1],
            ]);
        }
    }
    if let Some(&first) = out.first() {
        out.push(first);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pin pulses once and is gone: nothing click-related stays on screen while recording.
    #[test]
    fn a_pin_pulse_grows_fades_and_ends() {
        let (r0, a0) = pin_pulse(0).unwrap();
        let (r1, a1) = pin_pulse(PIN_PULSE_MS / 2).unwrap();
        let (r2, a2) = pin_pulse(PIN_PULSE_MS - 1).unwrap();
        assert!(r0 < r1 && r1 < r2 && r2 <= 14.0);
        assert!(a0 > a1 && a1 > a2 && a2 < 0.01 && a0 <= 0.55);
        assert_eq!(pin_pulse(PIN_PULSE_MS), None);
        assert_eq!(pin_pulse(60_000), None);
    }

    fn stroke(points: &[[f32; 2]], t: u64) -> Stroke {
        Stroke {
            t0: t,
            t1: t + 100,
            fw: 1000,
            fh: 1000,
            pin: None,
            laser: false,
            shift_released_at: None,
            pts: points
                .iter()
                .flat_map(|p| {
                    [
                        (p[0] * SCALE as f32).round() as i32,
                        (p[1] * SCALE as f32).round() as i32,
                        0,
                    ]
                })
                .collect(),
        }
    }

    #[test]
    fn arrow_points_toward_its_head_in_either_drawing_direction() {
        for shaft in [[[0.2, 0.8], [0.5, 0.5]], [[0.5, 0.5], [0.2, 0.8]]] {
            let marks = marks_of(&[
                stroke(&shaft, 0),
                stroke(&[[0.42, 0.5], [0.5, 0.5], [0.5, 0.58]], 200),
            ]);
            assert_eq!(marks.len(), 1);
            assert_eq!(marks[0].shape, Shape::Arrow);
            assert_eq!(marks[0].from, Some([0.2, 0.8]));
            assert_eq!(marks[0].to, Some([0.5, 0.5]));
            assert_eq!(
                describe_mark(&marks[0]),
                "drew an arrow from x 0.20, y 0.80 pointing to x 0.50, y 0.50"
            );
        }
    }

    /// Corners joined by points every 4 px (on the 1000 px test frame), as a mouse samples them.
    fn polyline(corners: &[[f32; 2]]) -> Vec<[f32; 2]> {
        let mut points: Vec<[f32; 2]> = corners
            .windows(2)
            .flat_map(|c| {
                let n = (distance(c[0], c[1]) / 0.004).max(1.0) as usize;
                (0..n).map(move |k| {
                    let f = k as f32 / n as f32;
                    [
                        c[0][0] + (c[1][0] - c[0][0]) * f,
                        c[0][1] + (c[1][1] - c[0][1]) * f,
                    ]
                })
            })
            .collect();
        points.extend(corners.last());
        points
    }

    const POINTS_PER_TURN: f32 = 120.0;

    fn ellipse(c: [f32; 2], r: [f32; 2], from: f32, to: f32) -> Vec<[f32; 2]> {
        let n = ((to - from) / (2.0 * PI) * POINTS_PER_TURN).round() as usize;
        (0..=n)
            .map(|k| {
                let a = from + (to - from) * k as f32 / n as f32;
                [c[0] + r[0] * a.cos(), c[1] + r[1] * a.sin()]
            })
            .collect()
    }

    /// The two ⇧ strokes of a real capture (`scrawl-1792536608591-641c-2`), drawn with a mouse on
    /// a 1728×1117 screen: a flat loop round a table cell that ends just past where it began,
    /// and an arrow drawn in one go, shaft left to right, then a barb back above it, back to the
    /// tip and a barb below.
    fn real_stroke(pts: &[i32], t: u64) -> Stroke {
        Stroke {
            fw: 1728,
            fh: 1117,
            pts: pts.to_vec(),
            ..stroke(&[], t)
        }
    }

    const REAL_LOOP: [i32; 207] = [
        3617, 3170, 0, 3611, 3184, 48, 3595, 3194, 76, 3582, 3200, 96, 3560, 3210, 106, 3529, 3217,
        126, 3495, 3225, 146, 3449, 3229, 156, 3399, 3229, 175, 3363, 3229, 195, 3321, 3229, 215,
        3276, 3229, 225, 3249, 3229, 245, 3214, 3225, 263, 3192, 3218, 281, 3153, 3207, 290, 3136,
        3199, 310, 3093, 3172, 330, 3069, 3152, 350, 3051, 3132, 370, 3040, 3117, 388, 3033, 3103,
        397, 3026, 3084, 417, 3024, 3051, 437, 3024, 3030, 447, 3024, 3009, 457, 3024, 2971, 467,
        3024, 2928, 487, 3026, 2890, 505, 3041, 2841, 515, 3073, 2779, 544, 3139, 2696, 562, 3197,
        2640, 581, 3228, 2616, 591, 3330, 2563, 611, 3398, 2544, 631, 3477, 2533, 641, 3550, 2529,
        661, 3623, 2529, 681, 3702, 2539, 691, 3780, 2579, 710, 3852, 2634, 730, 3913, 2676, 747,
        3945, 2698, 757, 3983, 2729, 776, 4011, 2746, 785, 4035, 2767, 804, 4055, 2790, 823, 4078,
        2823, 834, 4088, 2848, 853, 4099, 2885, 873, 4103, 2918, 883, 4103, 2990, 920, 4081, 3027,
        938, 4045, 3067, 948, 4002, 3105, 968, 3921, 3159, 987, 3900, 3171, 997, 3849, 3192, 1017,
        3803, 3205, 1027, 3762, 3217, 1052, 3720, 3225, 1062, 3678, 3225, 1080, 3636, 3225, 1090,
        3594, 3225, 1110, 3566, 3225, 1128, 3535, 3225, 1148, 3516, 3222, 1158, 3502, 3218, 1178,
    ];

    const REAL_ARROW: [i32; 120] = [
        4057, 2996, 0, 4047, 2996, 68, 4075, 2996, 199, 4130, 3004, 209, 4236, 3044, 229, 4312,
        3073, 248, 4406, 3106, 256, 4490, 3121, 276, 4567, 3131, 296, 4606, 3131, 316, 4633, 3131,
        326, 4653, 3131, 365, 4621, 3111, 431, 4570, 3090, 451, 4507, 3062, 469, 4404, 3018, 488,
        4373, 3007, 506, 4345, 3000, 516, 4331, 3000, 534, 4322, 2997, 573, 4337, 2995, 624, 4376,
        2995, 644, 4436, 2999, 664, 4509, 3023, 674, 4549, 3039, 684, 4607, 3061, 694, 4638, 3076,
        713, 4652, 3083, 723, 4663, 3086, 733, 4674, 3092, 743, 4662, 3107, 830, 4648, 3115, 840,
        4609, 3147, 850, 4530, 3217, 880, 4512, 3233, 889, 4494, 3249, 899, 4483, 3259, 907, 4467,
        3275, 917, 4458, 3283, 934, 4481, 3284, 1308,
    ];

    /// Underlines from real captures (2560×1440) whose end hooks back like a lone barb.
    const REAL_HOOKED_UNDERLINES: [&[i32]; 2] = [
        &[
            3589, 6331, 0, 3612, 6331, 30, 3665, 6347, 49, 3718, 6356, 68, 3787, 6365, 78, 3817,
            6365, 86, 3856, 6365, 95, 3871, 6365, 105, 3963, 6365, 115, 4001, 6365, 134, 4062,
            6365, 143, 4139, 6365, 153, 4169, 6365, 172, 4214, 6365, 182, 4244, 6377, 199, 4258,
            6377, 218, 4272, 6381, 227, 4302, 6381, 247, 4355, 6390, 266, 4392, 6405, 276, 4407,
            6405, 286, 4422, 6411, 295, 4429, 6415, 305, 4439, 6422, 314, 4445, 6431, 334, 4450,
            6442, 353, 4453, 6451, 371, 4455, 6465, 401, 4450, 6476, 411, 4442, 6491, 430, 4436,
            6500, 449, 4426, 6510, 458, 4415, 6519, 477, 4408, 6528, 487, 4394, 6544, 497, 4372,
            6560, 506, 4357, 6567, 516, 4342, 6573, 524, 4305, 6573, 538, 4274, 6573, 548, 4267,
            6573, 558, 4244, 6565, 567, 4223, 6559, 576,
        ],
        &[
            7252, 494, 0, 7273, 484, 18, 7288, 477, 28, 7319, 468, 37, 7341, 468, 46, 7356, 461,
            56, 7371, 461, 64, 7409, 461, 81, 7477, 461, 91, 7508, 461, 99, 7530, 469, 109, 7545,
            476, 119, 7555, 476, 129, 7559, 485, 165, 7547, 504, 185, 7536, 524, 195, 7528, 532,
            224, 7514, 541, 234, 7460, 567, 254, 7407, 601, 264,
        ],
    ];

    fn norm(x: i32, y: i32) -> [f32; 2] {
        [x as f32 / SCALE as f32, y as f32 / SCALE as f32]
    }

    #[test]
    fn real_hooked_underlines_are_not_arrows() {
        for pts in REAL_HOOKED_UNDERLINES {
            let stroke = Stroke {
                fw: 2560,
                fh: 1440,
                pts: pts.to_vec(),
                ..stroke(&[], 0)
            };
            assert_ne!(marks_of(&[stroke])[0].shape, Shape::Arrow);
        }
    }

    #[test]
    fn real_flat_loop_is_a_circle_and_one_stroke_arrow_points_to_its_tip() {
        let marks = marks_of(&[
            real_stroke(&REAL_LOOP, 6208),
            real_stroke(&REAL_ARROW, 10283),
        ]);
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].shape, Shape::Circle);
        assert_eq!(
            marks[0].description,
            "circled region x 0.30–0.41, y 0.25–0.32"
        );
        assert_eq!(marks[1].shape, Shape::Arrow);
        // From the shaft's start to where the head begins (its right-hand end), not to where the
        // pen lifted at the end of the lower barb.
        assert_eq!(marks[1].from, Some(norm(4057, 2996)));
        assert_eq!(marks[1].to, Some(norm(4653, 3131)));
        assert_eq!(
            marks[1].description,
            "drew an arrow from x 0.41, y 0.30 pointing to x 0.47, y 0.31"
        );
    }

    /// A circle that runs on into a tail, or past where it began, or starts with a lead-in, is
    /// still a circle, and what it circled is the loop alone.
    #[test]
    fn a_loop_with_a_tail_is_a_circle_round_the_loop() {
        let mut tailed = real_stroke(&REAL_LOOP, 0);
        tailed
            .pts
            .extend([3450, 3260, 0, 3380, 3330, 0, 3300, 3420, 0, 3220, 3500, 0]);
        let marks = marks_of(&[tailed]);
        assert_eq!(marks[0].shape, Shape::Circle);
        let ([x0, y0], [x1, y1]) = (norm(3024, 2529), norm(4103, 3229));
        assert_eq!(marks[0].box_norm, [x0, y0, x1, y1]);

        let flat = [0.2, 0.25, 0.4, 0.35];
        let mut tail = ellipse([0.3, 0.3], [0.1, 0.05], 0.0, 2.0 * PI);
        tail.extend(polyline(&[[0.4, 0.3], [0.52, 0.38]]));
        let overshoot = ellipse([0.3, 0.3], [0.1, 0.05], 0.0, 2.6 * PI);
        let mut lead_in = polyline(&[[0.18, 0.2], [0.3, 0.25]]);
        lead_in.extend(ellipse([0.3, 0.3], [0.1, 0.05], -PI / 2.0, 1.6 * PI));
        // A tail or lead-in short enough that the whole stroke still ends near where it began.
        let round = ellipse([0.3, 0.3], [0.1, 0.1], 0.0, 2.0 * PI);
        let mut short_tail = round.clone();
        short_tail.push([0.44, 0.32]);
        let short_lead_in = [vec![[0.44, 0.32]], round].concat();
        let disc = [0.2, 0.2, 0.4, 0.4];
        for (points, want) in [
            (tail, flat),
            (overshoot, flat),
            (lead_in, flat),
            (short_tail, disc),
            (short_lead_in, disc),
        ] {
            let mark = &marks_of(&[stroke(&points, 0)])[0];
            assert_eq!(mark.shape, Shape::Circle);
            for (got, want) in mark.box_norm.iter().zip(want) {
                assert!((got - want).abs() < 0.002, "{:?}", mark.box_norm);
            }
        }
    }

    /// Imported strokes have no point cap: a loop in a long one is still found, and a 120,000
    /// point scribble is measured quickly.
    #[test]
    fn a_long_imported_stroke_is_still_measured() {
        // 3,000 points about 2 px apart on a 10,000 px frame, then a tail.
        let mut points: Vec<_> = (0..3_000)
            .map(|k| {
                let a = 2.0 * PI * k as f32 / 2_500.0;
                [0.3 + 0.1 * a.cos(), 0.3 + 0.05 * a.sin()]
            })
            .collect();
        points.extend(polyline(&[[0.4, 0.3], [0.52, 0.38]]));
        let mut long = stroke(&points, 0);
        (long.fw, long.fh) = (10_000, 10_000);
        let mark = &marks_of(&[long])[0];
        assert_eq!(mark.shape, Shape::Circle);
        for (got, want) in mark.box_norm.iter().zip([0.2, 0.25, 0.4, 0.35]) {
            assert!((got - want).abs() < 0.002, "{:?}", mark.box_norm);
        }

        let scribble: Vec<_> = (0..120_000)
            .map(|i| {
                let i = i as f32;
                [0.3 + 0.1 * (0.9 * i).sin(), 0.3 + 0.022 * (0.37 * i).sin()]
            })
            .collect();
        let started = std::time::Instant::now();
        let mark = &marks_of(&[stroke(&scribble, 0)])[0];
        // About 40 ms on an idle Mac. This only catches comparing every pair of points.
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert_eq!(mark.shape, Shape::Mark);
    }

    /// Recognising flatter loops never costs a circle the old rule found: round or near-closed
    /// loops, ones gone round several times, gaps along either axis.
    #[test]
    fn every_loop_the_old_rule_called_a_circle_still_is() {
        let cases = [
            ellipse([0.3, 0.3], [0.1, 0.1], 0.0, 2.0 * PI),
            ellipse([0.3, 0.3], [0.1, 0.05], 0.0, 2.0 * PI),
            // Open by about 30° at one end of its long axis.
            ellipse(
                [0.3, 0.3],
                [0.115, 0.05],
                PI / 2.0,
                PI / 2.0 + 2.0 * PI - 0.55,
            ),
            ellipse([0.3, 0.3], [0.1, 0.1], 0.3, 2.0 * PI - 0.3),
            ellipse([0.3, 0.3], [0.05, 0.1], 0.2, 2.0 * PI - 0.2),
            ellipse([0.3, 0.3], [0.1, 0.08], 0.0, 4.0 * PI),
            ellipse([0.3, 0.3], [0.1, 0.1], 0.0, 6.0 * PI),
            ellipse([0.3, 0.3], [0.1, 0.1], 0.0, 10.0 * PI),
        ];
        for (i, points) in cases.iter().enumerate() {
            assert_eq!(shape_of(&stroke(points, 0)), Shape::Circle, "case {i}");
        }
    }

    /// A flat loop counts as a circle up to three times round (with drawing jitter), not four.
    #[test]
    fn flat_loops_count_up_to_three_turns() {
        for turns in [1.0, 3.0] {
            let points = ellipse([0.3, 0.3], [0.12, 0.03], 0.0, 2.0 * PI * turns);
            assert_eq!(shape_of(&stroke(&points, 0)), Shape::Circle, "{turns}");
        }
        let points = ellipse([0.3, 0.3], [0.12, 0.03], 0.0, 8.0 * PI);
        assert_eq!(shape_of(&stroke(&points, 0)), Shape::Mark);
    }

    #[test]
    fn one_stroke_arrows_with_one_or_two_barbs() {
        for head in [
            vec![[0.262, 0.236], [0.272, 0.275]],
            vec![[0.26, 0.23], [0.3, 0.25], [0.27, 0.27]],
        ] {
            let mut corners = vec![[0.1, 0.3], [0.3, 0.25]];
            corners.extend(head);
            let mark = &marks_of(&[stroke(&polyline(&corners), 0)])[0];
            assert_eq!(mark.shape, Shape::Arrow, "{corners:?}");
            assert_eq!(mark.from, Some([0.1, 0.3]));
            let to = mark.to.unwrap();
            assert!((to[0] - 0.3).abs() < 0.001 && (to[1] - 0.25).abs() < 0.001);
        }
    }

    #[test]
    fn ticks_zigzags_scribbles_hooks_and_arcs_are_not_arrows_or_circles() {
        // Back and forth over a line of text, drifting up and down: briefly, and for ten seconds
        // (which closes on itself and fills its box, so only its length tells it from a circle).
        let scribble = |n: usize| -> Vec<_> {
            (0..n)
                .map(|i| {
                    let i = i as f32;
                    [0.2 + 0.1 * (0.9 * i).sin(), 0.2 + 0.022 * (0.37 * i).sin()]
                })
                .collect()
        };
        let cases = [
            (
                "check mark",
                polyline(&[[0.1, 0.2], [0.13, 0.24], [0.22, 0.12]]),
            ),
            ("V", polyline(&[[0.1, 0.1], [0.15, 0.25], [0.2, 0.1]])),
            (
                "narrow V",
                polyline(&[[0.1, 0.1], [0.13, 0.25], [0.16, 0.1]]),
            ),
            (
                "zigzag",
                polyline(&[
                    [0.1, 0.2],
                    [0.13, 0.16],
                    [0.16, 0.2],
                    [0.19, 0.16],
                    [0.22, 0.2],
                ]),
            ),
            (
                "back and forth",
                polyline(&[
                    [0.1, 0.2],
                    [0.3, 0.21],
                    [0.11, 0.225],
                    [0.3, 0.24],
                    [0.11, 0.255],
                ]),
            ),
            ("scribble", scribble(60)),
            ("long scribble", scribble(600)),
            (
                "hooked underline",
                polyline(&[[0.1, 0.3], [0.4, 0.3], [0.405, 0.27]]),
            ),
            (
                "curled underline",
                polyline(&[
                    [0.1, 0.3],
                    [0.4, 0.3],
                    [0.415, 0.29],
                    [0.415, 0.275],
                    [0.4, 0.265],
                ]),
            ),
            (
                "one-sided barb",
                polyline(&[[0.1, 0.3], [0.3, 0.25], [0.26, 0.24]]),
            ),
            ("line", polyline(&[[0.1, 0.3], [0.4, 0.3]])),
            ("C", ellipse([0.3, 0.3], [0.1, 0.1], PI / 4.0, 1.75 * PI)),
            (
                "flat C",
                ellipse([0.3, 0.3], [0.1, 0.025], 0.8, 2.0 * PI - 0.8),
            ),
        ];
        for (name, points) in cases {
            let shape = shape_of(&stroke(&points, 0));
            assert!(
                !matches!(shape, Shape::Arrow | Shape::Circle),
                "{name} became {shape:?}"
            );
        }
    }

    #[test]
    fn pins_lasers_and_group_limits() {
        let mut strokes: Vec<_> = (0..8).map(|i| stroke(&[[0.5, 0.5]], i * 200)).collect();
        strokes[1].laser = true;
        let mut pin = stroke(&[[0.25, 0.4]], 1600);
        pin.pin = Some(1);
        strokes.push(pin);
        strokes.push(stroke(&[[0.5, 0.5]], 1700));
        strokes.push(stroke(&[[0.5, 0.5]], 4000));
        let marks = marks_of(&strokes);
        assert_eq!(
            marks.iter().map(|m| m.strokes.len()).collect::<Vec<_>>(),
            vec![6, 1, 1, 1, 1]
        );
        assert_eq!(marks[0].strokes, vec![0, 2, 3, 4, 5, 6]);
        assert_eq!(marks[2].shape, Shape::Pin);
        assert_eq!(marks[2].id, "m3");
        assert_eq!(describe_mark(&marks[2]), "pin 1 at x 0.25, y 0.40");
        assert_eq!(marks[1].shape, Shape::Tap);
    }

    #[test]
    fn descriptions_include_group_count() {
        let strokes = vec![
            stroke(&[[0.1, 0.5], [0.8, 0.5]], 0),
            stroke(&[[0.2, 0.5], [0.7, 0.5]], 200),
        ];
        assert_eq!(
            marks_of(&strokes)[0].description,
            "underlined x 0.10–0.80 at y 0.50 (2 strokes)"
        );
    }

    #[test]
    fn debounce_accumulates_scrolls_across_other_events() {
        let scroll = |t, dy| InteractionEvent::Scroll {
            t,
            x: 0.5,
            y: 0.5,
            dx: 0.0,
            dy,
        };
        let point = |t| InteractionEvent::Point { t, x: 0.3, y: 0.12 };
        let events = settled_events(&[
            scroll(0, 10.0),
            point(100),
            scroll(1000, 20.0),
            point(800),
            scroll(2600, -5.0),
        ]);
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].timestamp_ms(), 800);
        assert!(matches!(
            events[1],
            InteractionEvent::Scroll {
                t: 1000,
                dy: 30.0,
                ..
            }
        ));
        assert_eq!(describe_event(&events[1]), "scrolled down");
        assert_eq!(describe_event(&events[0]), "pointed at (x 0.30, y 0.12)");

        let click = |t, x, y| InteractionEvent::Click {
            t,
            x,
            y,
            button: Some("left".into()),
            element: None,
        };
        let coalesced = settled_events(&[
            click(1000, 0.42, 0.18),
            click(1220, 0.425, 0.182),
            click(1450, 0.421, 0.181),
            click(2500, 0.80, 0.50),
        ]);
        assert_eq!(coalesced.len(), 2);
        assert_eq!(coalesced[0].timestamp_ms(), 1450);
        assert_eq!(describe_event(&coalesced[0]), "clicked (x 0.42, y 0.18)");

        let mut first = click(1000, 0.42, 0.18);
        if let InteractionEvent::Click { element, .. } = &mut first {
            *element = Some("button \"Open\"".into());
        }
        let double = settled_events(&[first, click(1220, 0.42, 0.18)]);
        assert_eq!(
            double.iter().map(name_event).collect::<Vec<_>>(),
            [Some("clicked button \"Open\"".into())]
        );
    }

    #[test]
    fn outline_is_closed_finite_and_has_caps() {
        assert!(freehand_outline(&[], 10.0).is_empty());
        for points in [
            vec![[0.0, 0.0]],
            vec![[0.0, 0.0]; 4],
            vec![[0.0, 0.0], [100.0, 0.0]],
            vec![[0.0, 0.0], [50.0, 0.0], [1.0, 1.0]],
        ] {
            let outline = freehand_outline(&points, 10.0);
            assert!(outline.len() > 10);
            assert_eq!(outline.first(), outline.last());
            assert!(outline.iter().flatten().all(|n| n.is_finite()));
        }
        let line = [[0.0, 0.0], [100.0, 0.0]];
        let b = bounds(&freehand_outline(&line, 10.0));
        assert!(b[0] < -3.0 && b[2] > 102.0 && b[1] < -3.0 && b[3] > 3.0);
    }

    #[test]
    fn a_pen_outline_is_as_wide_as_its_pressure() {
        assert!(pen_outline(&[], 4.0).is_empty());
        let point = |x: f32, y: f32, pressure: f32| PenPoint {
            at: [x, y],
            pressure,
        };
        let dot = bounds(&pen_outline(&[point(10.0, 10.0, 1.0); 2], 4.0));
        for (at, expected) in dot.into_iter().zip([8.0, 8.0, 12.0, 12.0]) {
            assert!((at - expected).abs() < 0.01, "{dot:?}");
        }
        let line = [
            point(0.0, 0.0, 0.5),
            point(50.0, 0.0, 1.0),
            point(100.0, 0.0, 0.5),
        ];
        let outline = pen_outline(&line, 4.0);
        let [left, top, right, bottom] = bounds(&outline);
        assert!((top + 2.0).abs() < 0.01 && (bottom - 2.0).abs() < 0.01);
        assert!((left + 1.0).abs() < 0.01 && (right - 101.0).abs() < 0.01);
    }

    #[test]
    fn smooth_laser_and_ink_handle_stationary_duplicate_points() {
        let stationary_laser = [([120.0, 240.0], 0.8), ([120.0, 240.0], 1.0)];
        let smoothed_laser = smooth_laser_points(&stationary_laser);
        assert_eq!(smoothed_laser.len(), 1);

        let stationary_ink = [[120.0, 240.0], [120.0, 240.0], [120.0, 240.0]];
        let smoothed_ink = smooth_ink_points(&stationary_ink);
        assert_eq!(smoothed_ink.len(), 1);
    }

    #[test]
    fn summary_lists_keyframes_and_explains_a_missing_transcript() {
        let bundle = CaptureBundle {
            duration_ms: 14_000,
            target: TargetInfo {
                mode: CaptureMode::Window,
                app: Some("App".into()),
                window_title: Some("Window".into()),
                ..fixtures::bundle().target
            },
            transcript: TranscriptData {
                text: "This row is too dense.".into(),
                ..Default::default()
            },
            keyframes: vec![Keyframe {
                index: 1,
                t: 5100,
                reason: KeyframeReason::Mark,
                file: "frames/frame-01.png".into(),
                event: "tapped x 0.50, y 0.50".into(),
                said: Some("This row is too dense.".into()),
                action: None,
                mark_id: None,
                cursor: None,
            }],
            ..fixtures::bundle()
        };
        let summary = summary_markdown(&bundle, std::path::Path::new("/recordings/test"));
        assert!(summary.starts_with("[Bespoke annotation 0:14 · App “Window” · /recordings/test]"));
        assert!(summary.contains("- #1 (0:05) “This row is too dense.”"));
        assert!(!summary.contains("No transcript"));

        let mut silent = bundle.clone();
        silent.transcript = TranscriptData {
            source: "offline".into(),
            missing: Some(crate::annotate::speech_model::missing(
                "downloading",
                "en_US",
                None,
            )),
            ..Default::default()
        };
        let summary = summary_markdown(&silent, std::path::Path::new("/recordings/test"));
        assert!(summary.contains("No transcript: "));
        assert!(summary.contains("(en_US) was still downloading. The audio is saved"));
    }

    #[test]
    fn a_narrated_keyframe_says_what_element_it_is_on() {
        let mut click = fixtures::click(1_000, 0.5, 0.5);
        if let InteractionEvent::Click { element, .. } = &mut click {
            *element = Some("link \"Inbox (3)\" (#inbox)".into());
        }
        let mut arrow = marks_of(&[
            stroke(&[[0.2, 0.8], [0.5, 0.5]], 0),
            stroke(&[[0.42, 0.5], [0.5, 0.5], [0.5, 0.58]], 200),
        ])
        .remove(0);
        arrow.element = Some("button \"Save\"".into());
        assert_eq!(
            name_mark(&arrow).as_deref(),
            Some("drew an arrow from x 0.20, y 0.80 pointing to button \"Save\"")
        );
        let keyframe = |index, reason, event, action| Keyframe {
            index,
            t: 1_000,
            reason,
            file: String::new(),
            event,
            action,
            said: Some("Look.".into()),
            mark_id: None,
            cursor: None,
        };
        let bundle = CaptureBundle {
            keyframes: vec![
                keyframe(
                    1,
                    KeyframeReason::Click,
                    describe_event(&click),
                    name_event(&click),
                ),
                keyframe(
                    2,
                    KeyframeReason::Mark,
                    describe_mark(&arrow),
                    name_mark(&arrow),
                ),
                keyframe(
                    3,
                    KeyframeReason::Click,
                    "clicked (x 0.50, y 0.50)".into(),
                    None,
                ),
            ],
            ..fixtures::bundle()
        };
        let summary = summary_markdown(&bundle, std::path::Path::new("/recordings/test"));
        for line in [
            "- #1 (0:01) [clicked link \"Inbox (3)\" (#inbox)] “Look.”",
            "- #2 (0:01) [drew an arrow from x 0.20, y 0.80 pointing to button \"Save\"] “Look.”",
            "- #3 (0:01) [clicked] “Look.”",
        ] {
            assert!(summary.contains(line), "{summary}");
        }
    }
}
