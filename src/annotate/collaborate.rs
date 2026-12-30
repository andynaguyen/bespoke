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

pub fn allow_recording() -> bool {
    HUB.withdraw()
}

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
    std::thread::spawn(ax::restore_manual_accessibility);
    crate::runtime::spawn(control::stop());
}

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
