mod ax;
mod compose;
pub mod control;
#[cfg(debug_assertions)]
mod dev;
mod ears;
mod find;
mod hub;
mod marks;
mod outline;
mod permissions;
pub mod sessions;
pub mod shortcuts;
pub mod tools;
mod view;

use std::sync::atomic::Ordering;
use std::sync::{LazyLock, mpsc};
use std::time::{Duration, Instant};

use gpui::SharedString;
use tokio::sync::watch;

use self::ears::{Ears, Heard};
use self::hub::{Ending, Hub, Phase};
use self::permissions::Wanted;
use crate::annotate::capture;
use crate::annotate::model::{CaptureMode, Stroke, TargetInfo};
use crate::app_handle::AppHandle;
use crate::settings::{AgentColor, SentencePause, get_settings};

pub use self::view::Logo;
#[cfg(debug_assertions)]
pub use self::view::{dev_preview, window_handle};

const TICK: Duration = Duration::from_millis(40);
const INK_AT_END_LIMIT: Duration = Duration::from_secs(1);
const QUIT_LIMIT: Duration = Duration::from_secs(2);

static HUB: LazyLock<Hub> = LazyLock::new(Hub::new);

#[derive(Clone, Debug, PartialEq)]
pub struct Live {
    pub title: String,
    pub agent: String,
    pub caption: Option<(usize, String)>,
    pub status: SharedString,
    pub begun: Option<Instant>,
    pub hears: bool,
    pub muted: bool,
}

pub fn live() -> Option<Live> {
    let snapshot = HUB.snapshot();
    (snapshot.phase == Phase::Live).then(|| Live {
        status: view::status(&snapshot),
        hears: snapshot.ready && !snapshot.muted,
        title: snapshot.title,
        agent: snapshot.agent,
        caption: snapshot
            .caption
            .map(|caption| (caption.number, caption.text)),
        begun: snapshot.begun,
        muted: snapshot.muted,
    })
}

/// Changes whenever `live`, `is_running` or `sessions::newest` may answer something new.
pub fn changes() -> watch::Receiver<u64> {
    HUB.revision.subscribe()
}

pub fn mute(muted: bool) {
    HUB.mute(muted);
}

pub fn set_pause(pause: SentencePause) {
    HUB.set_pause(pause);
}

pub fn end_session() {
    end(Ending::User);
}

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

pub fn is_running() -> bool {
    HUB.lock().phase == Phase::Live
}

fn accept(target: TargetInfo) {
    let Some(telemetry) = capture::telemetry() else {
        return;
    };
    if telemetry.active.load(Ordering::Acquire) || telemetry.selecting.load(Ordering::Acquire) {
        return;
    }
    let settings = AppHandle::try_global()
        .map(get_settings)
        .unwrap_or_default();
    telemetry.set_capture_mode(CaptureMode::Display);
    telemetry.start_glow.store(true, Ordering::Release);
    telemetry.reset_for_session(target.frame);
    let clock = telemetry.session_start();
    let muted = settings.collaborate_start_muted;
    let begun = HUB.begin(clock, muted, |state| {
        if !settings.collaborate_save_sessions {
            sessions::leave_unsaved(state.session);
            return None;
        }
        sessions::record(
            state.session,
            state.title.clone(),
            state.agent.clone(),
            target.clone(),
        )
    });
    let Some(session) = begun else {
        telemetry.finish_session();
        return;
    };
    let ears = Ears::open(
        source(),
        clock,
        muted,
        settings.collaborate_pause,
        move |heard| HUB.hear(session, heard),
    );
    match ears {
        Ok(ears) => HUB.attach(session, ears),
        Err(error) => HUB.hear(session, Heard::Failed(format!("{error:#}"))),
    }
    let (left, ink_at_end) = mpsc::channel();
    HUB.on_end_send_ink(session, left);
    let watching = std::thread::Builder::new()
        .name("collaborate".into())
        .spawn(move || watch_ink(session, &target, &ink_at_end));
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

fn watch_ink(session: u64, target: &TargetInfo, ink_at_end: &mpsc::Receiver<Vec<Stroke>>) {
    let Some(telemetry) = capture::telemetry() else {
        return;
    };
    let mut pen = marks::Pen::default();
    let mut taker = sessions::PictureTaker::default();
    let mut keep = |drawn: Vec<marks::Drawn>, drawing_since: &dyn Fn() -> Option<u64>| {
        let photo = (!drawn.is_empty())
            .then(|| sessions::photograph(telemetry, target))
            .flatten();
        let numbers = taker.number(drawn.len());
        let first = drawn.first().map(marks::Drawn::started_at);
        let caption = first.and_then(|first| HUB.caption_at(session, first));
        let (number, pointed) = caption.map_or((0, None), |c| (c.number, c.pointed()));
        let screen = photo.as_ref().map(|photo| {
            let mut screen = photo.screen.clone();
            if let Some(pointed) = &pointed {
                pointed.draw(&mut screen, target.frame.rect());
            }
            screen
        });
        let marks = numbers
            .clone()
            .zip(&drawn)
            .map(|(number, mark)| marks::look_at(mark, number, screen.as_ref(), target))
            .collect();
        HUB.drew(session, marks, drawing_since());
        if let (Some(photo), Some(log)) = (photo, HUB.log(session)) {
            let ink = numbers.zip(drawn);
            let picture = taker.drew(number, pointed, ink, photo, target.frame.rect());
            log.send(sessions::Event::Pictured { number, picture });
        }
    };
    loop {
        std::thread::sleep(TICK);
        if !HUB.watch(session, pen.drawing_since(telemetry)) {
            break;
        }
        let drawn = pen.finished(telemetry);
        if !drawn.is_empty() {
            keep(drawn, &|| pen.drawing_since(telemetry));
        }
    }
    let left = ink_at_end
        .recv_timeout(INK_AT_END_LIMIT)
        .unwrap_or_default();
    keep(pen.last(&left), &|| None);
}

fn agent_color() -> AgentColor {
    AppHandle::try_global().map_or_else(AgentColor::default, |app| {
        get_settings(app).collaborate_agent_color
    })
}

fn picture_caption(session: u64, number: usize, photo: sessions::Photo) {
    let Some(log) = HUB.log(session) else {
        return;
    };
    let app = HUB.lock().app.clone();
    let app = ax::running_app(app.as_deref()).ok().map(|app| app.pid);
    let never = |pid| ax::app_with(pid).is_some_and(|app| control::is_blocked(&app));
    let pointed = HUB.pointed_at(session, number);
    let display = log.display.frame.rect();
    if let Some(picture) = sessions::picture_caption(photo, display, pointed, app, never) {
        log.send(sessions::Event::Pictured { number, picture });
    }
}

fn photograph(session: u64) -> Option<sessions::Photo> {
    let log = HUB.log(session)?;
    sessions::photograph(capture::telemetry()?, &log.display)
}

/// Ends the session when Bespoke quits, and waits for what they said to reach the disk.
pub fn quit() {
    let session = HUB.lock().session;
    let log = HUB.log(session);
    end(Ending::User);
    if let Some(log) = log {
        log.flush(QUIT_LIMIT);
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
        let (_, strokes) = telemetry.finish_session();
        HUB.send_ink_at_end(strokes);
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
