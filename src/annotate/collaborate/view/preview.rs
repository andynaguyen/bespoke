//! Sample bars and captions for dev snapshots.

use super::super::hub::Caption;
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
            text: "Codes apply as you type. The total updates before you press anything.".into(),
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
                pid: 1,
                can_save: true,
            }),
            ..live
        },
        "asking-long" => Snapshot {
            agent: "Claude Code on this Mac".into(),
            asking: Some(Question {
                app: "Adobe Lightroom Classic Quarterly Edition".into(),
                pid: 1,
                can_save: true,
            }),
            ..live
        },
        "asking-sensitive" => Snapshot {
            asking: Some(Question {
                app: "1Password".into(),
                pid: 1,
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
