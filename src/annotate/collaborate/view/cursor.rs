use std::time::{Duration, Instant};

use gpui::{Div, FontWeight, div, prelude::*, px};

use super::super::hub::{CURSOR_GLIDE, Cursor, ScreenPoint};
use crate::settings::AgentColor;
use crate::ui::capsule;
use crate::ui::components::icon;
use crate::ui::theme::{Alpha, agent};

const SIZE: f32 = 26.;
const TIP_AS_PART_OF_ICON: [f32; 2] = [4. / 24., 3. / 24.];
const ENTERS_FROM: f32 = 48.;
const LINGER: Duration = Duration::from_secs(4);
pub const FADE: Duration = Duration::from_millis(250);
const INTO_THE_FADE: Duration = Duration::from_millis(20);
pub const REDRAW_TO_FADE_AFTER: Duration = LINGER.saturating_add(INTO_THE_FADE);
const PULSE: Duration = Duration::from_millis(450);
const PULSE_SIZE: f32 = 44.;
const LONGEST_NAME_WIDTH: f32 = 180.;
const NAME_DEPTH: f32 = 42.;

type StagePoint = [f32; 2];

#[derive(Clone, Copy)]
pub struct Clock {
    now: Instant,
    reduce_motion: bool,
}

impl Clock {
    pub fn reduce_motion(self) -> bool {
        self.reduce_motion
    }

    pub fn now() -> Self {
        Self {
            now: Instant::now(),
            reduce_motion: crate::ui::platform::reduce_motion(),
        }
    }

    pub fn part_done(self, start: Instant, duration: Duration) -> f32 {
        let run = self.now.saturating_duration_since(start);
        (run.as_secs_f32() / duration.as_secs_f32()).min(1.)
    }
}

struct Ring {
    center: StagePoint,
    size: f32,
    opacity: f32,
}

#[derive(Debug, PartialEq)]
struct NameSide {
    right: bool,
    below: bool,
}

impl NameSide {
    fn of([x, y]: StagePoint, [stage_w, stage_h]: [f32; 2]) -> Self {
        Self {
            right: x + LONGEST_NAME_WIDTH <= stage_w,
            below: y + NAME_DEPTH <= stage_h,
        }
    }
}

pub struct AgentCursor {
    from: StagePoint,
    to: StagePoint,
    moved: Instant,
    clicked: Option<(StagePoint, Instant)>,
}

impl AgentCursor {
    pub fn follow(before: Option<&Self>, new: &Cursor, origin: ScreenPoint, clock: Clock) -> Self {
        let on_stage =
            |at: ScreenPoint| -> StagePoint { std::array::from_fn(|i| (at[i] - origin[i]) as f32) };
        let to = on_stage(new.at);
        Self {
            from: Self::glide_start(before, new.moved, to, clock),
            to,
            moved: new.moved,
            clicked: new.clicked.map(|(at, when)| (on_stage(at), when)),
        }
    }

    fn glide_start(
        before: Option<&Self>,
        moved: Instant,
        to: StagePoint,
        clock: Clock,
    ) -> StagePoint {
        let same_glide = before.filter(|before| before.moved == moved);
        let still_visible = before.filter(|before| before.opacity(clock) > 0.);
        let near_target = to.map(|side| side + ENTERS_FROM);
        same_glide
            .map(|before| before.from)
            .or_else(|| still_visible.map(|before| before.at(clock)))
            .unwrap_or(near_target)
    }

    fn glide(&self, clock: Clock) -> f32 {
        if clock.reduce_motion {
            return 1.;
        }
        clock.part_done(self.moved, CURSOR_GLIDE)
    }

    fn at(&self, clock: Clock) -> StagePoint {
        let t = capsule::ease_morph(self.glide(clock));
        std::array::from_fn(|i| self.from[i] + (self.to[i] - self.from[i]) * t)
    }

    fn opacity(&self, clock: Clock) -> f32 {
        let used = self
            .clicked
            .map_or(self.moved, |(_, when)| when.max(self.moved));
        1. - clock.part_done(used + LINGER, FADE)
    }

    fn click_ring(&self, clock: Clock) -> Option<Ring> {
        let (center, when) = self.clicked?;
        let t = clock.part_done(when, PULSE);
        let grown = if clock.reduce_motion {
            1.
        } else {
            capsule::ease_morph(t)
        };
        (t < 1.).then_some(Ring {
            center,
            size: PULSE_SIZE * grown,
            opacity: 1. - t,
        })
    }

    pub fn is_moving(&self, clock: Clock) -> bool {
        let opacity = self.opacity(clock);
        self.glide(clock) < 1. || self.click_ring(clock).is_some() || (opacity > 0. && opacity < 1.)
    }

    pub fn draw(
        &self,
        name: String,
        stage: [f32; 2],
        clock: Clock,
        color: AgentColor,
    ) -> Option<Div> {
        let opacity = self.opacity(clock);
        let on_stage = (0..2).all(|i| (0. ..=stage[i]).contains(&self.to[i]));
        if opacity <= 0. || !on_stage {
            return None;
        }
        let ring = self.click_ring(clock).map(|ring| {
            let [x, y] = ring.center;
            div()
                .absolute()
                .left(px(x - ring.size / 2.))
                .top(px(y - ring.size / 2.))
                .size(px(ring.size))
                .rounded_full()
                .border_2()
                .border_color(agent(color).a(ring.opacity))
        });
        let cursor = pointer(name, self.at(clock), self.to, stage, opacity, color);
        Some(div().absolute().inset_0().children(ring).child(cursor))
    }
}

/// The agent's arrow and name with its tip at `[x, y]`. The name takes the side that fits at
/// `rests_at`, so it doesn't switch on the way there.
pub fn pointer(
    name: String,
    [x, y]: StagePoint,
    rests_at: StagePoint,
    stage: [f32; 2],
    opacity: f32,
    color: AgentColor,
) -> Div {
    let (contrast, color) = (agent(color.contrast()), agent(color));
    let arrow = |name: &str| {
        icon(name)
            .absolute()
            .left(px(-SIZE * TIP_AS_PART_OF_ICON[0]))
            .top(px(-SIZE * TIP_AS_PART_OF_ICON[1]))
            .size(px(SIZE))
    };
    let side = NameSide::of(rests_at, stage);
    let name = div()
        .absolute()
        .map(|el| match side.right {
            true => el.left(px(SIZE * 0.62)),
            false => el.right(px(SIZE * 0.2)),
        })
        .map(|el| match side.below {
            true => el.top(px(SIZE * 0.78)),
            false => el.bottom(px(SIZE * 0.2)),
        })
        .px(px(7.))
        .rounded(px(9.))
        .border_1()
        .border_color(contrast.a(0.7))
        .bg(color)
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(contrast)
        .whitespace_nowrap()
        .child(name);
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .size_0()
        .opacity(opacity)
        .child(arrow("agent-cursor-outline").text_color(contrast))
        .child(arrow("agent-cursor").text_color(color))
        .child(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: [f64; 2] = [1_000., 0.];

    fn after(start: Instant, ms: u64) -> Clock {
        Clock {
            now: start + Duration::from_millis(ms),
            reduce_motion: false,
        }
    }

    fn moved_to(at: [f64; 2], moved: Instant) -> Cursor {
        Cursor {
            at,
            moved,
            clicked: None,
        }
    }

    fn shown(cursor: &AgentCursor, clock: Clock) -> [f32; 2] {
        cursor.at(clock).map(f32::round)
    }

    #[test]
    fn a_cursor_glides_on_from_where_it_shows() {
        let start = Instant::now();
        let first = moved_to([1_100., 100.], start);
        let first = AgentCursor::follow(None, &first, ORIGIN, after(start, 0));
        assert_eq!(shown(&first, after(start, 0)), [148., 148.]);
        assert_eq!(shown(&first, after(start, 380)), [100., 100.]);

        let soon = after(start, 1_000);
        let next = moved_to([1_500., 400.], soon.now);
        let next = AgentCursor::follow(Some(&first), &next, ORIGIN, soon);
        assert_eq!(shown(&next, soon), [100., 100.]);

        let late = after(start, 10_000);
        let next = moved_to([1_500., 400.], late.now);
        let next = AgentCursor::follow(Some(&first), &next, ORIGIN, late);
        assert_eq!(shown(&next, late), [548., 448.], "the first had faded");
    }

    #[test]
    fn a_click_pulses_where_it_landed() {
        let start = Instant::now();
        let click = Cursor {
            clicked: Some(([1_100., 100.], start)),
            ..moved_to([1_500., 400.], start)
        };
        let cursor = AgentCursor::follow(None, &click, ORIGIN, after(start, 0));
        let ring = cursor.click_ring(after(start, 100)).unwrap();
        assert_eq!(ring.center, [100., 100.]);
        assert!(ring.size < PULSE_SIZE);
        assert!(cursor.click_ring(after(start, 450)).is_none());
    }

    #[test]
    fn a_cursor_fades_once_it_is_unused() {
        let start = Instant::now();
        let cursor = moved_to([1_100., 100.], start);
        let cursor = AgentCursor::follow(None, &cursor, ORIGIN, after(start, 0));
        assert!(cursor.is_moving(after(start, 100)));
        assert!(!cursor.is_moving(after(start, 1_000)));
        assert_eq!(cursor.opacity(after(start, 4_000)), 1.);
        assert!(cursor.is_moving(after(start, 4_100)));
        assert_eq!(cursor.opacity(after(start, 4_250)), 0.);
    }

    #[test]
    fn reduced_motion_only_fades() {
        let start = Instant::now();
        let clock = Clock {
            reduce_motion: true,
            ..after(start, 100)
        };
        let mut new = moved_to([1_100., 100.], start);
        let cursor = AgentCursor::follow(None, &new, ORIGIN, clock);
        assert_eq!(cursor.at(clock), [100., 100.]);
        assert!(!cursor.is_moving(clock));
        new.clicked = Some((new.at, start));
        let cursor = AgentCursor::follow(Some(&cursor), &new, ORIGIN, clock);
        assert_eq!(cursor.click_ring(clock).unwrap().size, PULSE_SIZE);
    }

    #[test]
    fn a_name_keeps_to_the_screen() {
        let side = |at| NameSide::of(at, [1_200., 760.]);
        let fits = |right, below| NameSide { right, below };
        assert_eq!(side([600., 300.]), fits(true, true));
        assert_eq!(side([1_190., 300.]), fits(false, true));
        assert_eq!(side([600., 750.]), fits(true, false));
    }
}
