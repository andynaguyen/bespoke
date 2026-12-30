//! Draws a walkthrough in two windows. The stage covers the display and lets every click
//! through: it shows the caption and the ring around the element it points at. The bar sits
//! where Annotate's capsule does and holds the live transcript, Mute and End.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, Context, Entity, FontWeight, Pixels,
    SharedString, Subscription, Task, Window, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowHandle, WindowKind, WindowOptions, canvas, div, prelude::*, px, size,
};

use super::{Decision, Ending, HUB, Phase, Question, Snapshot, control};
use crate::annotate::audio::MIC_LEVEL_EVENT;
use crate::annotate::capsule::{EDGE_GAP, PAD_BOTTOM, PAD_TOP, PAD_X, capsule_origin};
use crate::annotate::capture::{self, annotate_log};
use crate::annotate::laser_overlay::MetalLaserOverlay;
use crate::annotate::screens::{self, Rect};
use crate::app_handle::{AppEvent, AppHandle};
use crate::i18n::{t, t_count, t_with};
use crate::settings::{OverlayPosition, get_settings};
use crate::ui::capsule::{self, ChipKind, Colors};
use crate::ui::components::icon;
use crate::ui::event_bus::event_bus;
use crate::ui::glass::{GlassSpec, GlassStyle, glass_with};
use crate::ui::platform::capsule::{self as native, CapsuleWindow};
use crate::ui::theme::Alpha;

/// Wide enough for the longest question and its four buttons. The clear part lets clicks through.
const BAR_W: f32 = 900.;
const BAR_H: f32 = capsule::HEIGHT + PAD_TOP + PAD_BOTTOM;
const LINE_W: f32 = 340.;
/// The newest characters of the live transcript that fit `LINE_W`.
const LINE_CHARS: usize = 50;
/// How long the last words stay on the bar.
const WORDS_LINGER: Duration = Duration::from_millis(1_800);
/// How long the bar names the app the agent used, because a click takes a tenth of that.
const USING_LINGER: Duration = Duration::from_secs(2);
/// The question shortens each name on its own. The agent picks its name, and a long one would
/// push the app's off the bar.
const AGENT_CHARS: usize = 18;
const APP_CHARS: usize = 28;
const POLL: Duration = Duration::from_millis(33);

const CARD_W: f32 = 300.;
const CARD_RADIUS: f32 = 16.;
const RING_PAD: f32 = 6.;
const RING_RADIUS: f32 = 10.;
const GAP: f32 = 12.;
const MOVE: Duration = Duration::from_millis(380);

/// Opens the bar with the invitation, on the display under the pointer.
pub fn open(cx: &mut App) {
    let bar = cx.new(|cx| Bar::new(HUB.snapshot(), cx));
    let Some(handle) = open_window(bar.clone(), [BAR_W, BAR_H], cx) else {
        super::end(Ending::Timeout);
        return;
    };
    let window = float(&handle, cx);
    bar.update(cx, |bar, cx| {
        bar.window = window;
        bar.place(cx);
        bar.show(cx);
    });
    #[cfg(debug_assertions)]
    if super::dev::scripted() {
        let bar = bar.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = cx.update(|cx| bar.update(cx, |bar, cx| bar.accept(cx)));
        })
        .detach();
    }
    let mut revision = HUB.revision.subscribe();
    cx.spawn(async move |cx| {
        let mut stage: Option<(Entity<Stage>, WindowHandle<Stage>)> = None;
        loop {
            let snapshot = HUB.snapshot();
            if snapshot.phase == Phase::Idle {
                break;
            }
            let _ = cx.update(|cx| {
                if snapshot.phase == Phase::Live && stage.is_none() {
                    stage = bar
                        .read(cx)
                        .display
                        .and_then(|display| open_stage(display, cx));
                }
                #[cfg(debug_assertions)]
                if snapshot.asking.is_some() && super::dev::scripted() {
                    control::decide(Decision::AlwaysAllow);
                }
                if let Some((stage, _)) = &stage {
                    stage.update(cx, |stage, cx| stage.apply(snapshot.clone(), cx));
                }
                bar.update(cx, |bar, cx| bar.apply(snapshot, cx));
            });
            if revision.changed().await.is_err() {
                break;
            }
        }
        let _ = cx.update(|cx| {
            bar.update(cx, |bar, cx| bar.close(cx));
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            if let Some((_, handle)) = stage {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    })
    .detach();
}

fn open_window<V: Render>(
    view: Entity<V>,
    [width, height]: [f32; 2],
    cx: &mut App,
) -> Option<WindowHandle<V>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            gpui::point(px(0.), px(0.)),
            size(px(width), px(height)),
        ))),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(crate::app_handle::APP_IDENTIFIER.into()),
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    };
    cx.open_window(options, move |window, _| {
        crate::ui::platform::prepare_overlay_window(window);
        view
    })
    .inspect_err(|error| log::error!("Couldn't open the walkthrough's window: {error}"))
    .ok()
}

/// Puts the window over other apps and full-screen spaces, letting clicks through.
fn float<V: Render>(handle: &WindowHandle<V>, cx: &mut App) -> Option<CapsuleWindow> {
    let window = handle
        .update(cx, |_, window, _| CapsuleWindow::of(window))
        .ok()
        .flatten()?;
    window.float();
    window.make_borderless(cx);
    window.set_ignores_mouse(true);
    Some(window)
}

/// The display a walkthrough runs on, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Display {
    frame: Rect,
    /// Without the menu bar and the Dock.
    visible: Rect,
}

struct Bar {
    window: Option<CapsuleWindow>,
    snapshot: Snapshot,
    /// Set once the walkthrough starts.
    display: Option<Display>,
    ink: Option<MetalLaserOverlay>,
    card: Bounds<Pixels>,
    levels: [f32; capsule::METER_BARS],
    words_until: Option<Instant>,
    using_until: Option<Instant>,
    at_top: bool,
    poll: Option<Task<()>>,
    _levels: Subscription,
}

impl Bar {
    fn new(snapshot: Snapshot, cx: &mut Context<Self>) -> Self {
        let levels = cx.subscribe(&event_bus(cx), |this, _, event: &AppEvent, cx| {
            if event.name == MIC_LEVEL_EVENT
                && let Some(levels) = event.parse::<Vec<f32>>()
            {
                capsule::smooth_levels(&mut this.levels, &levels);
                cx.notify();
            }
        });
        Self {
            window: None,
            display: None,
            ink: None,
            card: Bounds::default(),
            levels: [0.; capsule::METER_BARS],
            words_until: None,
            using_until: snapshot
                .using
                .is_some()
                .then(|| Instant::now() + USING_LINGER),
            snapshot,
            at_top: false,
            poll: None,
            _levels: levels,
        }
    }

    fn place(&mut self, cx: &App) {
        let (Some(window), Some((pointer, _))) = (&self.window, native::pointer()) else {
            return;
        };
        self.at_top = get_settings(AppHandle::global()).overlay_position == OverlayPosition::Top;
        let size = [f64::from(BAR_W), f64::from(BAR_H)];
        let Some(mut origin) = capsule_origin(pointer, size, self.at_top, EDGE_GAP) else {
            return;
        };
        if self.at_top {
            origin[1] -= f64::from(PAD_TOP);
        } else {
            origin[1] += f64::from(PAD_BOTTOM);
        }
        window.move_to(origin, cx);
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = &self.window {
            window.set_visible(true, cx);
        }
        capsule::spot(cx).update(cx, |spot, cx| spot.set_annotate_showing(true, cx));
        self.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.poll = None;
        self.ink = None;
        capsule::spot(cx).update(cx, |spot, cx| spot.set_annotate_showing(false, cx));
    }

    /// Takes clicks only while the pointer is on the bar, and drops old words from it.
    fn tick(&mut self, cx: &mut Context<Self>) {
        for until in [&mut self.words_until, &mut self.using_until] {
            if until.is_some_and(|until| Instant::now() >= until) {
                *until = None;
                cx.notify();
            }
        }
        if let Some(window) = &self.window
            && let Some((pointer, _)) = native::pointer()
            && let Some(inside) = capsule::pointer_on(window, self.card, pointer)
        {
            window.set_ignores_mouse(!inside);
        }
    }

    fn apply(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        if snapshot.words != self.snapshot.words && !snapshot.words.is_empty() {
            self.words_until = Some(Instant::now() + WORDS_LINGER);
        }
        if snapshot.using != self.snapshot.using && snapshot.using.is_some() {
            self.using_until = Some(Instant::now() + USING_LINGER);
        }
        self.snapshot = snapshot;
        cx.notify();
    }

    /// Starts the walkthrough on the display the bar is on, and opens the ink over it.
    fn accept(&mut self, cx: &mut Context<Self>) {
        let Some([x, y, w, h]) = self.window.as_ref().and_then(CapsuleWindow::frame) else {
            return;
        };
        let center = [x + w / 2.0, y + h / 2.0];
        let target = capture::discover_target_at(None, Some(center));
        let f = target.frame;
        let frame = [f.x, f.y, f.width, f.height];
        let visible = screens::current()
            .into_iter()
            .find(|screen| screens::contains(screen.frame, center))
            .map_or(frame, |screen| screen.visible);
        self.display = Some(Display { frame, visible });
        super::accept(target);
        let Some(telemetry) = capture::telemetry().filter(|_| super::is_running()) else {
            return;
        };
        match MetalLaserOverlay::open(Arc::clone(telemetry), frame) {
            Ok(ink) => {
                for ids in [
                    &*telemetry.excluded_window_ids,
                    &telemetry.passthrough_window_ids,
                ] {
                    ids.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(ink.window_number());
                }
                self.ink = Some(ink);
            }
            Err(error) => annotate_log(format!("Walkthrough has no ink: {error}")),
        }
        cx.notify();
    }

    fn invitation(&self, c: &Colors, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let title = t_with(
            "annotate.walkthrough.invitation",
            &[
                ("agent", &self.snapshot.agent),
                ("title", &self.snapshot.title),
            ],
        );
        vec![
            capsule::status_row()
                .child(icon("nav-bot").size(px(15.)).text_color(c.accent))
                .child(capsule::label(title, c).max_w(px(380.)).truncate())
                .children(always(&self.snapshot).map(|always| {
                    capsule::label(always, c)
                        .max_w(px(280.))
                        .truncate()
                        .text_color(c.secondary)
                }))
                .into_any_element(),
            capsule::divider(c).into_any_element(),
            capsule::chip("walkthrough-decline", ChipKind::Plain, c)
                .on_click(|_, _, _| super::end(Ending::Declined))
                .child(t("annotate.walkthrough.notNow"))
                .into_any_element(),
            capsule::chip("walkthrough-start", ChipKind::Primary, c)
                .on_click(cx.listener(|this, _, _, cx| this.accept(cx)))
                .child(icon("mic").size(px(13.)))
                .child(t("annotate.walkthrough.start"))
                .into_any_element(),
        ]
    }

    /// Asks whether the agent may use an app. End stays, so a no to everything is one click.
    fn question(&self, question: &Question, c: &Colors) -> Vec<AnyElement> {
        let text = t_with(
            "annotate.walkthrough.mayControl",
            &[
                ("agent", &shorten(&self.snapshot.agent, AGENT_CHARS)),
                ("app", &shorten(&question.app, APP_CHARS)),
            ],
        );
        let answer = |id: &'static str, kind: ChipKind, label: &str, decision: Decision| {
            capsule::chip(id, kind, c)
                .on_click(move |_, _, _| control::decide(decision))
                .child(t(label))
                .into_any_element()
        };
        let mut row = vec![
            capsule::status_row()
                .child(icon("nav-bot").size(px(15.)).text_color(c.accent))
                .child(capsule::label(text, c).max_w(px(500.)).truncate())
                .into_any_element(),
            capsule::divider(c).into_any_element(),
            answer(
                "walkthrough-refuse",
                ChipKind::Plain,
                "annotate.walkthrough.dontAllow",
                Decision::DontAllow,
            ),
        ];
        if question.can_save {
            row.push(answer(
                "walkthrough-always",
                ChipKind::Plain,
                "annotate.walkthrough.alwaysAllow",
                Decision::AlwaysAllow,
            ));
        }
        row.push(answer(
            "walkthrough-allow",
            ChipKind::Primary,
            "annotate.walkthrough.allow",
            Decision::Allow,
        ));
        row.push(
            capsule::chip("walkthrough-end", ChipKind::Plain, c)
                .on_click(|_, _, _| super::end(Ending::User))
                .child(t("annotate.walkthrough.end"))
                .into_any_element(),
        );
        row
    }

    fn controls(&self, c: &Colors) -> Vec<AnyElement> {
        let hears = self.snapshot.ready && !self.snapshot.muted;
        let lingering = self.words_until.is_some();
        let (text, strong) = line(&self.snapshot, lingering, self.using_until.is_some());
        let muted = self.snapshot.muted;
        vec![
            capsule::status_row()
                .child(capsule::live_dot(hears, c))
                .child(capsule::meter(&self.levels, hears, c))
                .child(
                    capsule::label(text, c)
                        .w(px(LINE_W))
                        .truncate()
                        .when(!strong, |el| el.text_color(c.secondary)),
                )
                .into_any_element(),
            capsule::divider(c).into_any_element(),
            capsule::chip("walkthrough-mute", ChipKind::Plain, c)
                .on_click(move |_, _, _| HUB.mute(!muted))
                .child(icon(if muted { "mic" } else { "pause" }).size(px(13.)))
                .child(t(if muted {
                    "annotate.walkthrough.unmute"
                } else {
                    "annotate.walkthrough.mute"
                }))
                .into_any_element(),
            capsule::chip("walkthrough-end", ChipKind::Plain, c)
                .on_click(|_, _, _| super::end(Ending::User))
                .child(t("annotate.walkthrough.end"))
                .into_any_element(),
        ]
    }
}

/// `text` on one line, with an ellipsis when it's longer than `most` characters.
fn shorten(text: &str, most: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= most {
        return text;
    }
    let start: String = text.chars().take(most.saturating_sub(1)).collect();
    format!("{}…", start.trim_end())
}

/// The apps the agent may use without asking: the first two by name, then how many more.
fn always(snapshot: &Snapshot) -> Option<SharedString> {
    let apps = &snapshot.always;
    let mut names = apps
        .iter()
        .take(2)
        .map(|app| shorten(app, 14))
        .collect::<Vec<_>>()
        .join(", ");
    if names.is_empty() {
        return None;
    }
    if apps.len() > 2 {
        names.push_str(&format!(" +{}", apps.len() - 2));
    }
    Some(t_with("annotate.walkthrough.canUse", &[("apps", &names)]))
}

/// The bar's line of text, and whether to show it at full strength: the user's own words, and
/// the app the agent uses.
fn line(snapshot: &Snapshot, lingering: bool, using: bool) -> (SharedString, bool) {
    let agent: (&str, &dyn std::fmt::Display) = ("agent", &snapshot.agent);
    if (snapshot.speaking || lingering) && !snapshot.words.is_empty() {
        return (newest(&snapshot.words).into(), true);
    }
    if using && let Some((app, _)) = &snapshot.using {
        return (
            t_with("annotate.walkthrough.using", &[agent, ("app", app)]),
            true,
        );
    }
    let status = if snapshot.trouble.is_some() {
        t("annotate.walkthrough.cannotHear")
    } else if snapshot.muted {
        t_with("annotate.walkthrough.muted", &[agent])
    } else if !snapshot.ready {
        t("annotate.walkthrough.opening")
    } else if snapshot.speaking {
        t("annotate.walkthrough.hearing")
    } else if snapshot.unread > 0 {
        t_count(
            "annotate.walkthrough.unread",
            snapshot.unread as i64,
            &[agent],
        )
    } else if snapshot.agent_listens {
        t("annotate.walkthrough.listening")
    } else {
        t_with("annotate.walkthrough.working", &[agent])
    };
    (status, false)
}

/// The end of a long sentence, cut at a word, because the newest words are the ones to check.
fn newest(words: &str) -> String {
    let count = words.chars().count();
    if count <= LINE_CHARS {
        return words.to_owned();
    }
    let tail: String = words.chars().skip(count - LINE_CHARS).collect();
    let tail = tail.split_once(' ').map_or(tail.as_str(), |(_, rest)| rest);
    format!("…{tail}")
}

impl Render for Bar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = Colors::current(cx);
        let items = match self.snapshot.phase {
            Phase::Invited => self.invitation(&c, cx),
            _ => match &self.snapshot.asking {
                Some(question) => self.question(question, &c),
                None => self.controls(&c),
            },
        };
        let tracked = cx.entity().downgrade();
        div()
            .size_full()
            .flex()
            .justify_center()
            .px(px(PAD_X))
            .pt(px(PAD_TOP))
            .pb(px(PAD_BOTTOM))
            .when(self.at_top, |el| el.items_start())
            .when(!self.at_top, |el| el.items_end())
            .child(
                capsule::surface("walkthrough-bar", px(capsule::RADIUS), &c)
                    .h(px(capsule::HEIGHT))
                    .items_center()
                    .px(px(capsule::INSET - 1.))
                    .gap(px(4.))
                    .when(crate::i18n::is_rtl(), |el| el.flex_row_reverse())
                    .children(items)
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let _ = tracked.update(cx, |this, _| this.card = bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    ),
            )
    }
}

fn open_stage(display: Display, cx: &mut App) -> Option<(Entity<Stage>, WindowHandle<Stage>)> {
    let [x, y, w, h] = display.frame;
    let stage = cx.new(|_| Stage::new(display));
    let handle = open_window(stage.clone(), [w as f32, h as f32], cx)?;
    if let Some(window) = float(&handle, cx) {
        window.set_frame([x, y], [w, h], cx);
        window.set_visible(true, cx);
        if let Some(telemetry) = capture::telemetry() {
            telemetry
                .passthrough_window_ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(window.number());
        }
    }
    Some((stage, handle))
}

/// Where the ring and the caption are, in the stage's own points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Layout {
    ring: Option<[f32; 4]>,
    card: [f32; 2],
}

struct Stage {
    /// The display without the menu bar and the Dock, in the stage's own points.
    area: [f32; 4],
    origin: [f64; 2],
    at_top: bool,
    snapshot: Snapshot,
    card_size: Option<[f32; 2]>,
    from: Option<Layout>,
    to: Layout,
    moved: Option<Instant>,
}

impl Stage {
    fn new(display: Display) -> Self {
        let [x, y, ..] = display.frame;
        let [vx, vy, vw, vh] = display.visible;
        Self {
            area: [(vx - x) as f32, (vy - y) as f32, vw as f32, vh as f32],
            origin: [x, y],
            at_top: AppHandle::try_global()
                .is_some_and(|app| get_settings(app).overlay_position == OverlayPosition::Top),
            snapshot: Snapshot::default(),
            card_size: None,
            from: None,
            to: Layout::default(),
            moved: None,
        }
    }

    fn apply(&mut self, snapshot: Snapshot, cx: &mut Context<Self>) {
        let number = |s: &Snapshot| s.caption.as_ref().map(|caption| caption.number);
        if number(&snapshot) != number(&self.snapshot) {
            // The first caption fades in where it is. Later ones move there from the last.
            self.from = number(&self.snapshot).map(|_| self.layout());
            self.moved = Some(Instant::now());
            self.card_size = None;
        }
        if snapshot.caption != self.snapshot.caption {
            cx.notify();
        }
        self.snapshot = snapshot;
    }

    fn settle(&mut self) {
        let Some(caption) = &self.snapshot.caption else {
            return;
        };
        let ring = caption.target.map(|[x, y, w, h]| {
            [
                (x - self.origin[0]) as f32,
                (y - self.origin[1]) as f32,
                w as f32,
                h as f32,
            ]
        });
        let ring = ring.filter(|ring| touches(*ring, self.area));
        let size = self.card_size.unwrap_or([CARD_W, 74.]);
        self.to = Layout {
            ring,
            card: place(size, ring, self.area, self.at_top),
        };
    }

    fn progress(&self) -> f32 {
        if crate::ui::platform::reduce_motion() {
            return 1.;
        }
        self.moved.map_or(1., |at| {
            (at.elapsed().as_secs_f32() / MOVE.as_secs_f32()).min(1.)
        })
    }

    fn layout(&self) -> Layout {
        let Some(from) = self.from else {
            return self.to;
        };
        let t = capsule::ease_morph(self.progress());
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Layout {
            ring: self.to.ring.map(|to| {
                let from = from.ring.unwrap_or(to);
                std::array::from_fn(|i| mix(from[i], to[i]))
            }),
            card: std::array::from_fn(|i| mix(from.card[i], self.to.card[i])),
        }
    }
}

fn touches(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// Puts a caption of `size` beside `ring`: below it, above, right, then left, the first that
/// fits in `area` and clears the bar. Without a ring or a side that fits, it goes next to the bar.
fn place(size: [f32; 2], ring: Option<[f32; 4]>, area: [f32; 4], bar_at_top: bool) -> [f32; 2] {
    let [ax, ay, aw, ah] = area;
    let [w, h] = size;
    let bar_h = capsule::HEIGHT + EDGE_GAP as f32;
    let bar_w = 560.;
    let bar = [
        ax + (aw - bar_w) / 2.,
        if bar_at_top { ay } else { ay + ah - bar_h },
        bar_w,
        bar_h,
    ];
    let docked = [
        ax + (aw - w) / 2.,
        if bar_at_top {
            ay + bar_h + GAP
        } else {
            ay + ah - bar_h - GAP - h
        },
    ];
    let Some([rx, ry, rw, rh]) = ring else {
        return docked;
    };
    let along_x = rx.clamp(ax + GAP, (ax + aw - w - GAP).max(ax + GAP));
    let along_y = ry.clamp(ay + GAP, (ay + ah - h - GAP).max(ay + GAP));
    let away = RING_PAD + GAP;
    [
        [along_x, ry + rh + away],
        [along_x, ry - away - h],
        [rx + rw + away, along_y],
        [rx - away - w, along_y],
    ]
    .into_iter()
    .find(|&[x, y]| {
        x >= ax + GAP
            && y >= ay + GAP
            && x + w <= ax + aw - GAP
            && y + h <= ay + ah - GAP
            && !touches([x, y, w, h], bar)
    })
    .unwrap_or(docked)
}

impl Render for Stage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.settle();
        let Some(caption) = self.snapshot.caption.clone() else {
            return div().size_full();
        };
        if self.progress() < 1. {
            window.request_animation_frame();
        }
        let c = Colors::current(cx);
        let layout = self.layout();
        let header = match &caption.step {
            Some(step) => format!("{} · {step}", self.snapshot.agent),
            None => self.snapshot.agent.clone(),
        };
        let measured = cx.entity().downgrade();
        let fade = |el: gpui::Div, id: &str| {
            el.with_animation(
                SharedString::from(format!("walkthrough-{id}-{}", caption.number)),
                Animation::new(Duration::from_millis(200)),
                |el, t| el.opacity(t),
            )
        };
        let card = div()
            .absolute()
            .left(px(layout.card[0]))
            .top(px(layout.card[1]))
            .max_w(px(CARD_W))
            .rounded(px(CARD_RADIUS))
            .overflow_hidden()
            .border_1()
            .border_color(c.rim)
            .child(glass_with(
                "walkthrough-caption",
                GlassSpec {
                    style: GlassStyle::Regular,
                    radius: px(CARD_RADIUS),
                    // The page behind can be any color, and the words have to stay readable.
                    tint: Some(c.tint.a(0.86)),
                },
            ))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .px(px(14.))
                    .pt(px(10.))
                    .pb(px(12.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.secondary)
                            .child(header),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .text_color(c.text)
                            .child(caption.text.clone()),
                    ),
            )
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let size = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
                        let _ = measured.update(cx, |this, cx| {
                            if this.card_size != Some(size) {
                                this.card_size = Some(size);
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            );
        // A light line around the colored one, so the ring shows on any page. No shadow: GPUI
        // fills it in under the element, which would tint what the ring points at.
        let ring = layout.ring.map(|[x, y, w, h]| {
            div()
                .absolute()
                .left(px(x - RING_PAD))
                .top(px(y - RING_PAD))
                .w(px(w + 2. * RING_PAD))
                .h(px(h + 2. * RING_PAD))
                .rounded(px(RING_RADIUS))
                .border_1()
                .border_color(gpui::white().a(0.7))
                .child(
                    div()
                        .size_full()
                        .rounded(px(RING_RADIUS - 1.))
                        .border_2()
                        .border_color(c.accent),
                )
        });
        div()
            .relative()
            .size_full()
            .children(ring.map(|ring| fade(ring, "ring")))
            .child(fade(card, "card"))
    }
}

#[cfg(debug_assertions)]
mod preview {
    use super::super::Caption;
    use super::*;

    #[derive(Default)]
    struct Shown(Option<gpui::AnyWindowHandle>);

    impl gpui::Global for Shown {}

    /// The window the last `dev_preview` opened, for `ui::dev_snapshot`.
    pub fn window_handle(cx: &App) -> Option<gpui::AnyWindowHandle> {
        cx.try_global::<Shown>().and_then(|shown| shown.0)
    }

    /// Opens the bar or the stage with sample content: `invite`, `listening`, `speaking`,
    /// `unread`, `working`, `muted`, `caption`, `caption-edge` or `caption-alone`.
    pub fn dev_preview(form: &str, cx: &mut App) {
        let live = Snapshot {
            phase: Phase::Live,
            agent: "Claude".into(),
            title: "Discount codes at checkout".into(),
            ready: true,
            agent_listens: true,
            ..Snapshot::default()
        };
        let caption = |target| {
            Some(Caption {
                number: 2,
                step: Some("2 of 4".into()),
                text: "Codes apply as you type. The total updates before you press anything."
                    .into(),
                target,
                ..Caption::default()
            })
        };
        let snapshot = match form {
            "invite" => Snapshot {
                phase: Phase::Invited,
                ..live
            },
            "speaking" => Snapshot {
                speaking: true,
                words: "Can you collapse the discount field, and then move it down below the \
                        order total"
                    .into(),
                ..live
            },
            "unread" => Snapshot {
                unread: 2,
                agent_listens: false,
                ..live
            },
            "working" => Snapshot {
                agent_listens: false,
                ..live
            },
            "asking" => Snapshot {
                asking: Some(Question {
                    app: "Safari".into(),
                    can_save: true,
                }),
                ..live
            },
            "asking-long" => Snapshot {
                agent: "Claude Code on this Mac".into(),
                asking: Some(Question {
                    app: "Adobe Lightroom Classic Quarterly Edition".into(),
                    can_save: true,
                }),
                ..live
            },
            "asking-sensitive" => Snapshot {
                asking: Some(Question {
                    app: "1Password".into(),
                    can_save: false,
                }),
                ..live
            },
            "using" => Snapshot {
                using: Some(("Ardia".into(), 1)),
                ..live
            },
            "invite-always" => Snapshot {
                phase: Phase::Invited,
                always: vec!["Ardia".into(), "Slack".into(), "Safari".into()],
                ..live
            },
            "muted" => Snapshot {
                muted: true,
                ..live
            },
            "caption" => Snapshot {
                caption: caption(Some([420., 260., 360., 44.])),
                ..live
            },
            "caption-edge" => Snapshot {
                caption: caption(Some([20., 640., 200., 80.])),
                ..live
            },
            "caption-alone" => Snapshot {
                caption: caption(None),
                ..live
            },
            _ => live,
        };
        let handle = if form.starts_with("caption") {
            let frame = [0., 0., 1_200., 760.];
            let stage = open_stage(
                Display {
                    frame,
                    visible: [0., 30., 1_200., 730.],
                },
                cx,
            );
            stage.map(|(stage, handle)| {
                stage.update(cx, |stage, cx| stage.apply(snapshot, cx));
                handle.into()
            })
        } else {
            let bar = cx.new(|cx| Bar::new(snapshot, cx));
            open_window(bar.clone(), [BAR_W, BAR_H], cx).map(|handle| {
                let window = float(&handle, cx);
                bar.update(cx, |bar, cx| {
                    bar.levels = [0.2, 0.8, 0.5, 0.9, 0.4];
                    bar.window = window;
                    if let Some(window) = &bar.window {
                        window.set_visible(true, cx);
                    }
                });
                handle.into()
            })
        };
        if let Some(old) = std::mem::replace(&mut cx.default_global::<Shown>().0, handle) {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
    }
}

#[cfg(debug_assertions)]
pub use preview::{dev_preview, window_handle};

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: [f32; 4] = [0., 30., 1_200., 730.];
    const CARD: [f32; 2] = [300., 80.];

    #[test]
    fn a_caption_goes_below_its_element() {
        assert_eq!(
            place(CARD, Some([400., 200., 100., 40.]), AREA, false),
            [400., 258.]
        );
    }

    #[test]
    fn a_caption_moves_to_a_side_that_fits() {
        let low = place(CARD, Some([400., 640., 100., 40.]), AREA, false);
        assert_eq!(low, [400., 542.], "above, clear of the bar");
        let tall = place(CARD, Some([100., 40., 300., 700.]), AREA, false);
        assert_eq!(tall, [418., 42.], "to the right");
        let right = place(CARD, Some([1_100., 200., 90., 40.]), AREA, false);
        assert_eq!(right, [888., 258.], "pushed in from the edge");
    }

    #[test]
    fn a_caption_without_an_element_sits_by_the_bar() {
        assert_eq!(place(CARD, None, AREA, false), [450., 614.]);
        assert_eq!(place(CARD, None, AREA, true), [450., 96.]);
        assert_eq!(
            place(CARD, Some([0., 30., 1_200., 730.]), AREA, false),
            [450., 614.],
            "an element as big as the screen"
        );
    }

    #[test]
    fn a_long_sentence_shows_its_end() {
        assert_eq!(newest("Make it blue."), "Make it blue.");
        let long = "Can you collapse the discount field and then move it below the order total";
        let shown = newest(long);
        assert!(
            shown.starts_with('…') && shown.ends_with("order total"),
            "{shown}"
        );
        assert!(shown.chars().count() <= LINE_CHARS + 1);
    }

    #[test]
    fn the_bar_prefers_your_words_to_a_status() {
        let mut snapshot = Snapshot {
            words: "Make it blue.".into(),
            ready: true,
            agent: "Claude".into(),
            ..Snapshot::default()
        };
        assert_eq!(line(&snapshot, true, false).0, "Make it blue.");
        assert!(!line(&snapshot, false, false).1);
        snapshot.unread = 1;
        assert!(line(&snapshot, false, false).0.contains("Claude"));

        snapshot.using = Some(("Ardia".into(), 3));
        assert!(!line(&snapshot, false, false).0.contains("Ardia"));
        assert!(line(&snapshot, false, true).0.contains("Ardia"));
        snapshot.words = "Wait".into();
        assert_eq!(line(&snapshot, true, true).0, "Wait");
    }

    #[test]
    fn a_long_name_keeps_to_its_own_room() {
        assert_eq!(shorten("Claude", 18), "Claude");
        assert_eq!(shorten("Claude\n Code", 18), "Claude Code");
        let long = shorten("Claude, who would like to look at nothing", 18);
        assert_eq!(long, "Claude, who would…");
    }

    #[test]
    fn the_invitation_names_the_apps_it_lets_the_agent_use() {
        let named = |apps: &[&str]| {
            always(&Snapshot {
                always: apps.iter().map(|app| (*app).to_owned()).collect(),
                ..Snapshot::default()
            })
        };
        assert_eq!(named(&[]), None);
        assert!(
            named(&["Ardia", "Slack"])
                .unwrap()
                .contains("Ardia, Slack ")
        );
        assert!(
            named(&["Ardia", "Slack", "Safari"])
                .unwrap()
                .contains("Slack +1")
        );
    }
}
