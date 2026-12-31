use super::super::agent_color;
use super::super::hub::{Caption, Cursor};
use super::super::outline::{Highlight, Outline};
use super::*;

#[derive(Default)]
struct Shown(Option<gpui::AnyWindowHandle>);

impl gpui::Global for Shown {}

pub fn window_handle(cx: &App) -> Option<gpui::AnyWindowHandle> {
    cx.try_global::<Shown>().and_then(|shown| shown.0)
}

pub fn dev_preview(form: &str, cx: &mut App) {
    let live = Snapshot {
        phase: Phase::Live,
        agent: "Claude".into(),
        title: "Discount codes at checkout".into(),
        ready: true,
        agent_listens: true,
        ..Snapshot::default()
    };
    let marked = |outline, target| {
        Some(Caption {
            number: 2,
            step: Some("2 of 4".into()),
            text: "Codes apply as you type. The total updates before you press anything.".into(),
            highlight: Highlight {
                outline,
                color: agent_color(),
            },
            target,
            ..Caption::default()
        })
    };
    let caption = |target| marked(Outline::Ring, target);
    let drawn = |outline, target| marked(outline, Some(target));
    let cursor = |at| {
        Some(Cursor {
            at,
            moved: Instant::now(),
            clicked: None,
        })
    };
    let snapshot = match form {
        "invite" => Snapshot {
            phase: Phase::Invited,
            ..live
        },
        "invite-codex" => Snapshot {
            phase: Phase::Invited,
            agent: "Codex".into(),
            ..live
        },
        "codex" => Snapshot {
            agent: "Codex".into(),
            ..live
        },
        "invite-gemini" => Snapshot {
            phase: Phase::Invited,
            agent: "Gemini".into(),
            ..live
        },
        "gemini" => Snapshot {
            agent: "Gemini".into(),
            ..live
        },
        "other-agent" => Snapshot {
            agent: "Your agent".into(),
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
                pid: 1,
                can_always_allow: true,
            }),
            ..live
        },
        "asking-long" => Snapshot {
            agent: "Claude Code on this Mac".into(),
            asking: Some(Question {
                app: "Adobe Lightroom Classic Quarterly Edition".into(),
                pid: 1,
                can_always_allow: true,
            }),
            ..live
        },
        "asking-sensitive" => Snapshot {
            asking: Some(Question {
                app: "1Password".into(),
                pid: 1,
                can_always_allow: false,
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
        "caption-cursor" => Snapshot {
            caption: caption(Some([420., 260., 360., 44.])),
            cursor: cursor([600., 282.]),
            ..live
        },
        "caption-cursor-corner" => Snapshot {
            cursor: cursor([1_190., 750.]),
            ..live
        },
        "caption-circle" => Snapshot {
            caption: drawn(Outline::Circle, [420., 260., 360., 44.]),
            ..live
        },
        "caption-circle-small" => Snapshot {
            caption: drawn(Outline::Circle, [600., 260., 48., 20.]),
            ..live
        },
        "caption-circle-large" => Snapshot {
            caption: drawn(Outline::Circle, [200., 80., 700., 380.]),
            ..live
        },
        "caption-circle-edge" => Snapshot {
            caption: drawn(Outline::Circle, [0., 400., 200., 80.]),
            ..live
        },
        "caption-underline" => Snapshot {
            caption: drawn(Outline::Underline, [420., 260., 360., 24.]),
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
            let window = float_click_through(&handle, cx);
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
