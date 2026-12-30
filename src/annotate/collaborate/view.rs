//! Draws a Collaborate session in two windows. The stage covers the display and lets every click
//! through: it shows the caption and the ring around the element it points at. The bar sits
//! where Annotate's capsule does and holds the live transcript, Mute and End.

#[cfg(debug_assertions)]
mod preview;
mod stage;

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, Entity, Pixels, SharedString, Subscription, Task, Window,
    WindowBackgroundAppearance, WindowBounds, WindowDecorations, WindowHandle, WindowKind,
    WindowOptions, canvas, div, prelude::*, px, size,
};

use self::stage::{Stage, open_stage};
use super::hub::{Ending, Phase, Snapshot};
use super::permissions::{Decision, Question};
use super::{HUB, control};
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
use crate::ui::platform::capsule::{self as native, CapsuleWindow};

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

/// Opens the bar with the invitation to `session`, on the display under the pointer.
pub fn open(session: u64, cx: &mut App) {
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
            if snapshot.session != session || snapshot.phase == Phase::Idle {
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
                if let Some(question) = &snapshot.asking
                    && super::dev::scripted()
                {
                    control::decide(question.pid, Decision::Allow);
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
    .inspect_err(|error| log::error!("Couldn't open the session's window: {error}"))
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

/// The display a session runs on, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Display {
    frame: Rect,
    /// Without the menu bar and the Dock.
    visible: Rect,
}

struct Bar {
    window: Option<CapsuleWindow>,
    snapshot: Snapshot,
    /// Set once the session starts.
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
        // The next session's bar can be up already.
        if HUB.lock().phase == Phase::Idle {
            capsule::spot(cx).update(cx, |spot, cx| spot.set_annotate_showing(false, cx));
        }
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

    /// Starts the session on the display the bar is on, and opens the ink over it.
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
            Err(error) => annotate_log(format!("Collaborate has no ink: {error}")),
        }
        cx.notify();
    }

    fn invitation(&self, c: &Colors, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let title = t_with(
            "annotate.collaborate.invitation",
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
            capsule::chip("collaborate-decline", ChipKind::Plain, c)
                .on_click(|_, _, _| super::end(Ending::Declined))
                .child(t("annotate.collaborate.notNow"))
                .into_any_element(),
            capsule::chip("collaborate-start", ChipKind::Primary, c)
                .on_click(cx.listener(|this, _, _, cx| this.accept(cx)))
                .child(icon("mic").size(px(13.)))
                .child(t("annotate.collaborate.start"))
                .into_any_element(),
        ]
    }

    /// Asks whether the agent may use an app. End stays, so a no to everything is one click.
    fn question(&self, question: &Question, c: &Colors) -> Vec<AnyElement> {
        let text = t_with(
            "annotate.collaborate.mayControl",
            &[
                ("agent", &shorten(&self.snapshot.agent, AGENT_CHARS)),
                ("app", &shorten(&question.app, APP_CHARS)),
            ],
        );
        let pid = question.pid;
        let answer = |id: &'static str, kind: ChipKind, label: &str, decision: Decision| {
            capsule::chip(id, kind, c)
                .on_click(move |_, _, _| control::decide(pid, decision))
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
                "collaborate-refuse",
                ChipKind::Plain,
                "annotate.collaborate.dontAllow",
                Decision::DontAllow,
            ),
        ];
        if question.can_save {
            row.push(answer(
                "collaborate-always",
                ChipKind::Plain,
                "annotate.collaborate.alwaysAllow",
                Decision::AlwaysAllow,
            ));
        }
        row.push(answer(
            "collaborate-allow",
            ChipKind::Primary,
            "annotate.collaborate.allow",
            Decision::Allow,
        ));
        row.push(
            capsule::chip("collaborate-end", ChipKind::Plain, c)
                .on_click(|_, _, _| super::end(Ending::User))
                .child(t("annotate.collaborate.end"))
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
            capsule::chip("collaborate-mute", ChipKind::Plain, c)
                .on_click(move |_, _, _| HUB.mute(!muted))
                .child(icon(if muted { "mic" } else { "pause" }).size(px(13.)))
                .child(t(if muted {
                    "annotate.collaborate.unmute"
                } else {
                    "annotate.collaborate.mute"
                }))
                .into_any_element(),
            capsule::chip("collaborate-end", ChipKind::Plain, c)
                .on_click(|_, _, _| super::end(Ending::User))
                .child(t("annotate.collaborate.end"))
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
    Some(t_with("annotate.collaborate.canUse", &[("apps", &names)]))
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
            t_with("annotate.collaborate.using", &[agent, ("app", app)]),
            true,
        );
    }
    let status = if snapshot.trouble.is_some() {
        t("annotate.collaborate.cannotHear")
    } else if snapshot.muted {
        t_with("annotate.collaborate.muted", &[agent])
    } else if !snapshot.ready {
        t("annotate.collaborate.opening")
    } else if snapshot.speaking {
        t("annotate.collaborate.hearing")
    } else if snapshot.unread > 0 {
        t_count(
            "annotate.collaborate.unread",
            snapshot.unread as i64,
            &[agent],
        )
    } else if snapshot.agent_listens {
        t("annotate.collaborate.listening")
    } else {
        t_with("annotate.collaborate.working", &[agent])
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
                capsule::surface("collaborate-bar", px(capsule::RADIUS), &c)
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

#[cfg(debug_assertions)]
pub use preview::{dev_preview, window_handle};

#[cfg(test)]
mod tests {
    use super::*;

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
