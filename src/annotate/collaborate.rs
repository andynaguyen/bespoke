//! Collaborate: a coding agent shows someone the feature it built, one caption at a time, and
//! they answer by talking and drawing on the screen. The agent drives it through the MCP tools
//! in `collaborate/tools.rs`. Bespoke shows its words beside the element it names, and listens
//! the whole time, so nobody holds a key or presses send.
//!
//! - `ears.rs` cuts the microphone into sentences and transcribes them.
//! - `marks.rs` turns ink into marks, with the element under each and a picture of it.
//! - `compose.rs` joins the two into messages.
//! - `ax.rs` and `find.rs` find the element a caption points at.
//! - `control.rs` lets the agent click and type in apps, and `permissions.rs` holds which ones.
//! - `view.rs` draws the captions and the bar.
//! - `hub.rs` holds the state they share.

mod ax;
mod compose;
pub mod control;
#[cfg(debug_assertions)]
mod dev;
mod ears;
mod find;
mod hub;
mod marks;
mod permissions;
pub mod tools;
mod view;

use std::sync::LazyLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

use self::ears::{Ears, Heard};
use self::hub::{Ending, Hub, Phase};
use self::permissions::Wanted;
use crate::annotate::capture;
use crate::annotate::model::{CaptureMode, TargetInfo};
use crate::app_handle::AppHandle;

#[cfg(debug_assertions)]
pub use self::view::{dev_preview, window_handle};

const TICK: Duration = Duration::from_millis(40);

static HUB: LazyLock<Hub> = LazyLock::new(Hub::new);

/// Whether Annotate may record. It can't during a session, because both use the same ink. An
/// invitation nobody has answered goes away.
pub fn make_way() -> bool {
    HUB.withdraw()
}

/// Asks the user whether to start, on the bar, and returns the session's number. `Err` says why
/// it can't ask now. `local` is whether the agent is on this Mac, so it can use apps.
fn invite(title: &str, agent: &str, app: Option<String>, local: bool) -> Result<u64, String> {
    let handle = AppHandle::try_global().ok_or("Bespoke isn't running")?;
    let telemetry = capture::telemetry().ok_or("Annotate hasn't started")?;
    if telemetry.active.load(Ordering::Acquire) != is_running()
        || telemetry.selecting.load(Ordering::Acquire)
    {
        return Err(
            "The user is recording a capture with Annotate. Ask again when it's done.".into(),
        );
    }
    let always = if local {
        control::always_allowed()
    } else {
        Vec::new()
    };
    let Some(session) = HUB.invite(title, agent, app, always)? else {
        return Ok(HUB.lock().session);
    };
    handle.with_ui(move |cx| view::open(session, cx));
    crate::runtime::spawn(async move {
        let over = || {
            let state = HUB.lock();
            state.session != session || state.phase == Phase::Idle
        };
        while !over() {
            tokio::time::sleep(Duration::from_secs(5)).await;
            wrap_up(HUB.abandon(), Ending::Timeout);
        }
    });
    Ok(session)
}

fn is_running() -> bool {
    HUB.lock().phase == Phase::Live
}

/// Starts the invited session on the display `target`: the ink, the microphone, and the
/// thread that joins them.
fn accept(target: TargetInfo) {
    let Some(telemetry) = capture::telemetry() else {
        return;
    };
    if telemetry.active.load(Ordering::Acquire) || telemetry.selecting.load(Ordering::Acquire) {
        return;
    }
    telemetry.set_capture_mode(CaptureMode::Display);
    telemetry.start_glow.store(true, Ordering::Release);
    telemetry.reset_for_session(target.frame);
    let clock = telemetry.session_start();
    let Some(session) = HUB.begin(clock) else {
        telemetry.finish_session();
        return;
    };
    let ears = Ears::open(source(), clock, move |heard| HUB.hear(session, heard));
    match ears {
        Ok(ears) => HUB.attach(session, ears),
        Err(error) => HUB.hear(session, Heard::Failed(format!("{error:#}"))),
    }
    let watching = std::thread::Builder::new()
        .name("collaborate".into())
        .spawn(move || watch_ink(session, &target));
    if let Err(error) = watching {
        log::error!("Collaborate couldn't watch the ink: {error}");
    }
}

fn source() -> ears::Source {
    #[cfg(debug_assertions)]
    if let Some(samples) = dev::microphone() {
        return ears::Source::Script(samples);
    }
    ears::Source::Microphone
}

fn watch_ink(session: u64, target: &TargetInfo) {
    let Some(telemetry) = capture::telemetry() else {
        return;
    };
    let mut pen = marks::Pen::default();
    loop {
        std::thread::sleep(TICK);
        if !HUB.watch(session, pen.drawing_since(telemetry)) {
            return;
        }
        let marks: Vec<_> = pen
            .finished(telemetry)
            .iter()
            .map(|mark| marks::look_at(mark, telemetry, target))
            .collect();
        if !marks.is_empty() {
            HUB.drew(session, marks, pen.drawing_since(telemetry));
        }
    }
}

fn end(ending: Ending) {
    wrap_up(HUB.finish(ending), ending);
}

/// Cleans up after what ended, if anything did.
fn wrap_up(ended: Option<Phase>, ending: Ending) {
    let Some(was) = ended else {
        return;
    };
    log::info!("Collaborate over: {ending:?}");
    if was == Phase::Live
        && let Some(telemetry) = capture::telemetry()
    {
        telemetry.finish_session();
    }
    std::thread::spawn(ax::restore);
    crate::runtime::spawn(control::stop());
}

/// Follows caption `number`'s element while the caption is up, and finds it again when the page
/// draws it anew. Each search reads the app's whole window, so they get further apart.
fn follow(
    session: u64,
    number: usize,
    mut followed: ax::Followed,
    app: Wanted,
    query: find::Query,
) {
    const EVERY: Duration = Duration::from_millis(33);
    const LOOK_AGAIN: Duration = Duration::from_millis(500);
    const LONGEST_REST: Duration = Duration::from_secs(8);
    let run = move || {
        let mut rest = LOOK_AGAIN;
        loop {
            if let Ok(frame) = followed.visible_frame() {
                rest = LOOK_AGAIN;
                if !HUB.place(session, number, frame) {
                    return;
                }
                std::thread::sleep(EVERY);
                continue;
            }
            if !HUB.place(session, number, None) {
                return;
            }
            std::thread::sleep(rest);
            rest = (rest * 2).min(LONGEST_REST);
            if !HUB.place(session, number, None) || control::is_blocked(&app) {
                return;
            }
            if let Some(found) = ax::find_again(&app, &query) {
                followed = ax::Followed::new(found.node);
            }
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("collaborate-follow".into())
        .spawn(run)
    {
        log::warn!("Collaborate can't follow the element: {error}");
    }
}
