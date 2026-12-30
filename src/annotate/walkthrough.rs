//! A walkthrough: a coding agent shows someone the feature it built, one caption at a time, and
//! they answer by talking and drawing on the screen. The agent drives it through the MCP tools
//! in `walkthrough/tools.rs`. Bespoke shows its words beside the element it names, and listens
//! the whole time, so nobody holds a key or presses send.
//!
//! - `ears.rs` cuts the microphone into sentences and transcribes them.
//! - `marks.rs` turns ink into marks, with the element under each and a picture of it.
//! - `compose.rs` joins the two into messages.
//! - `ax.rs` and `find.rs` find the element a caption points at.
//! - `control.rs` lets the agent click and type in the apps the user allows.
//! - `view.rs` draws the captions and the bar.
//!
//! `Hub` holds the state they share. Its `revision` changes with it, which wakes the view and
//! the agent's waiting calls.

mod ax;
mod compose;
pub mod control;
#[cfg(debug_assertions)]
mod dev;
mod ears;
mod find;
mod marks;
pub mod tools;
mod view;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use self::compose::{Composer, Now, Said, SeenMark};
use self::ears::{Ears, Heard};
use crate::annotate::capture;
use crate::annotate::model::{CaptureMode, TargetInfo};
use crate::annotate::screens::Rect;
use crate::app_handle::AppHandle;
use crate::settings::{AppAccess, AppRule};

#[cfg(debug_assertions)]
pub use self::view::{dev_preview, window_handle};

/// How long an invitation stays up after the agent stops asking.
const INVITATION: Duration = Duration::from_secs(120);
/// How long a walkthrough stays open without a call from its agent.
const ABANDONED: Duration = Duration::from_secs(15 * 60);
const TICK: Duration = Duration::from_millis(40);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// The bar asks whether to start.
    Invited,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// They pressed Not Now.
    Declined,
    /// They pressed End.
    User,
    Agent,
    /// Nobody answered the invitation, or the agent went quiet for `ABANDONED`.
    Timeout,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Caption {
    pub number: usize,
    /// Like `2 of 5`.
    pub step: Option<String>,
    pub text: String,
    /// When it went up, on the walkthrough's clock.
    at: u64,
    /// Where the element it points at shows, in global points. `None` without one, and while
    /// it's scrolled out of view.
    pub target: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
struct Message {
    said: Said,
    /// The number and text of the caption that was up when they began.
    during: Option<(usize, String)>,
    at: Instant,
}

/// Why the agent can't act yet.
#[derive(Debug, PartialEq)]
enum Interruption {
    None,
    Said(Vec<Message>),
    /// They spoke before an earlier action, and the agent went on without answering.
    Unanswered,
}

/// An app the agent wants to use.
#[derive(Clone, Debug, PartialEq)]
struct Wanted {
    pid: i32,
    name: String,
    /// Its bundle ID, when it has one.
    id: Option<String>,
}

/// The question on the bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Question {
    pub app: String,
    /// Whether the bar offers Always Allow.
    pub can_save: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    DontAllow,
    /// Until the walkthrough ends.
    Allow,
    AlwaysAllow,
}

/// Whether the agent may use an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Permit {
    Allowed,
    Refused,
    /// They haven't answered yet.
    Waiting,
    /// The walkthrough ended first.
    Over,
}

#[derive(Default)]
struct State {
    phase: Phase,
    /// Counts walkthroughs, so a thread from an earlier one can tell it's over.
    session: u64,
    ending: Option<Ending>,
    title: String,
    agent: String,
    app: Option<String>,
    /// The apps the user always allows, as the bar listed them when they pressed Start.
    always: Vec<AppRule>,
    /// The apps they allowed in this walkthrough, by pid, with their bundle IDs.
    allowed: HashMap<i32, Option<String>>,
    refused: HashSet<i32>,
    /// The app the bar asks about.
    asking: Option<Wanted>,
    /// The app the agent used last, and how many times it has used one.
    using: Option<(String, u64)>,
    /// The user spoke before an action, and the agent hasn't answered. It sends no input until
    /// it does, so actions it had queued stop too.
    held: bool,
    clock: Option<Instant>,
    /// When the agent last called a tool.
    called: Option<Instant>,
    /// Calls that wait for the user now.
    waiting: usize,
    captions: Vec<Caption>,
    /// Whether the newest caption is up.
    captioned: bool,
    composer: Composer,
    drawing_since: Option<u64>,
    /// Sentences begun and not transcribed yet.
    hearing: usize,
    speaking: bool,
    /// The newest words, rough while `speaking`.
    words: String,
    messages: VecDeque<Message>,
    muted: bool,
    ready: bool,
    trouble: Option<String>,
    ears: Option<Ears>,
}

/// What the bar and the captions show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub phase: Phase,
    pub title: String,
    pub agent: String,
    pub caption: Option<Caption>,
    /// The apps the agent may use without asking.
    pub always: Vec<String>,
    pub asking: Option<Question>,
    /// The app the agent used last. The number changes with each use.
    pub using: Option<(String, u64)>,
    pub speaking: bool,
    pub words: String,
    pub ready: bool,
    pub muted: bool,
    pub trouble: Option<String>,
    /// Messages the agent hasn't picked up.
    pub unread: usize,
    /// The agent waits for the user, rather than working on something.
    pub agent_listens: bool,
}

impl State {
    fn may_use(&self, wanted: &Wanted) -> bool {
        self.allowed.contains_key(&wanted.pid)
            || self
                .always
                .iter()
                .any(|app| Some(&app.id) == wanted.id.as_ref())
    }

    fn ms(&self) -> u64 {
        self.clock
            .map_or(0, |clock| clock.elapsed().as_millis() as u64)
    }

    fn compose(&mut self) -> bool {
        let now = Now {
            ms: self.ms(),
            hearing: self.hearing > 0,
            drawing_since: self.drawing_since,
        };
        let said = self.composer.take(now);
        let any = !said.is_empty();
        for said in said {
            let during = self
                .captions
                .iter()
                .rfind(|caption| caption.at <= said.t0)
                .map(|caption| (caption.number, caption.text.clone()));
            self.messages.push_back(Message {
                said,
                during,
                at: Instant::now(),
            });
        }
        any
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase,
            title: self.title.clone(),
            agent: self.agent.clone(),
            caption: self
                .captioned
                .then(|| self.captions.last().cloned())
                .flatten(),
            always: self.always.iter().map(|app| app.name.clone()).collect(),
            asking: self.asking.as_ref().map(|wanted| Question {
                app: wanted.name.clone(),
                can_save: wanted.id.as_deref().is_some_and(control::can_save),
            }),
            using: self.using.clone(),
            speaking: self.speaking,
            words: self.words.clone(),
            ready: self.ready,
            muted: self.muted,
            trouble: self.trouble.clone(),
            unread: self.messages.len(),
            agent_listens: self.waiting > 0,
        }
    }
}

struct Hub {
    state: Mutex<State>,
    revision: watch::Sender<u64>,
}

static HUB: LazyLock<Hub> = LazyLock::new(Hub::new);

/// Whether Annotate may record. It can't during a walkthrough, because both use the same ink. An
/// invitation nobody has answered goes away.
pub fn make_way() -> bool {
    let phase = HUB.lock().phase;
    if phase == Phase::Invited {
        end(Ending::Timeout);
    }
    phase != Phase::Live
}

impl Hub {
    fn new() -> Self {
        Self {
            state: Mutex::default(),
            revision: watch::Sender::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn changed(&self) {
        self.revision.send_modify(|revision| *revision += 1);
    }

    /// Changes the state of walkthrough `session` and wakes everyone who follows it. Does
    /// nothing once that walkthrough is over.
    fn update(&self, session: u64, change: impl FnOnce(&mut State)) -> bool {
        let mut state = self.lock();
        if state.session != session || state.phase != Phase::Live {
            return false;
        }
        change(&mut state);
        drop(state);
        self.changed();
        true
    }

    fn snapshot(&self) -> Snapshot {
        self.lock().snapshot()
    }

    /// Puts the invitation up, or keeps it up when the agent asks again. `Ok(true)` is a new one.
    /// `always` are the apps the agent may use without asking, which the invitation lists.
    fn invite(
        &self,
        title: &str,
        agent: &str,
        app: Option<String>,
        always: Vec<AppRule>,
    ) -> Result<bool, String> {
        let mut state = self.lock();
        if state.phase != Phase::Idle {
            if state.title == title && state.agent == agent {
                return Ok(false);
            }
            return Err(format!(
                "Another walkthrough is running: \"{}\", from {}. End it with end_walkthrough \
                 if it's yours.",
                state.title, state.agent
            ));
        }
        *state = State {
            phase: Phase::Invited,
            session: state.session + 1,
            title: title.into(),
            agent: agent.into(),
            app,
            always,
            called: Some(Instant::now()),
            ..State::default()
        };
        drop(state);
        self.changed();
        Ok(true)
    }

    /// Starts the invited walkthrough's clock at `clock` and returns its session number.
    fn begin(&self, clock: Instant) -> Option<u64> {
        let mut state = self.lock();
        if state.phase != Phase::Invited {
            return None;
        }
        state.phase = Phase::Live;
        state.clock = Some(clock);
        let session = state.session;
        drop(state);
        self.changed();
        Some(session)
    }

    /// Ends the walkthrough. Messages the agent hasn't read stay until the next invitation.
    fn finish(&self, ending: Ending) -> bool {
        let mut state = self.lock();
        if state.phase == Phase::Idle {
            return false;
        }
        state.phase = Phase::Idle;
        state.ending = Some(ending);
        state.captioned = false;
        state.asking = None;
        state.speaking = false;
        let ears = state.ears.take();
        drop(state);
        drop(ears);
        self.changed();
        true
    }

    fn hear(&self, session: u64, heard: Heard) {
        self.update(session, |state| match heard {
            Heard::Began => {
                state.hearing += 1;
                state.speaking = true;
                state.words.clear();
            }
            Heard::Partial(text) => {
                if state.speaking {
                    state.words = text;
                }
            }
            Heard::Ended => state.speaking = false,
            Heard::Said(utterance) => {
                state.hearing = state.hearing.saturating_sub(1);
                if !state.speaking {
                    state.words = utterance.text.clone();
                }
                state.composer.heard(utterance);
                state.compose();
            }
            Heard::Nothing => state.hearing = state.hearing.saturating_sub(1),
            Heard::Ready => {
                state.ready = true;
                state.trouble = None;
            }
            Heard::Failed(why) => {
                log::warn!("Walkthrough can't hear: {why}");
                state.trouble = Some(why);
            }
        });
    }

    fn drew(&self, session: u64, mark: SeenMark, still_drawing: Option<u64>) {
        self.update(session, |state| {
            state.composer.drew(mark);
            state.drawing_since = still_drawing;
            state.compose();
        });
    }

    /// Puts up a caption and returns its number.
    fn caption(&self, text: &str, step: Option<String>, target: Option<Rect>) -> Option<usize> {
        let mut state = self.lock();
        if state.phase != Phase::Live {
            return None;
        }
        let caption = Caption {
            number: state.captions.len() + 1,
            step,
            text: text.into(),
            at: state.ms(),
            target,
        };
        let number = caption.number;
        state.captions.push(caption);
        state.captioned = true;
        drop(state);
        self.changed();
        Some(number)
    }

    /// Moves caption `number`'s target. `false` once another caption is up.
    fn place(&self, session: u64, number: usize, target: Option<Rect>) -> bool {
        let mut state = self.lock();
        if state.session != session || state.phase != Phase::Live || !state.captioned {
            return false;
        }
        let Some(caption) = state.captions.last_mut().filter(|c| c.number == number) else {
            return false;
        };
        if caption.target != target {
            caption.target = target;
            drop(state);
            self.changed();
        }
        true
    }

    fn mute(&self, muted: bool) {
        let mut state = self.lock();
        state.muted = muted;
        if let Some(ears) = &state.ears {
            ears.mute(muted);
        }
        drop(state);
        self.changed();
    }

    /// Notes a call from the agent. While the guard lives, the bar says the agent is listening.
    fn listen(&self) -> Listening<'_> {
        let mut state = self.lock();
        state.waiting += 1;
        state.called = Some(Instant::now());
        drop(state);
        self.changed();
        Listening(self)
    }

    /// Waits until the user has said or drawn something, the walkthrough ends, or `soon`
    /// passes. When they're in the middle of a sentence it waits on, up to `late`.
    async fn next_messages(&self, soon: Instant, late: Instant) -> Vec<Message> {
        let mut revision = self.revision.subscribe();
        let _listening = self.listen();
        loop {
            revision.borrow_and_update();
            let now = Instant::now();
            let until = {
                let mut state = self.lock();
                let busy = state.hearing > 0 || state.drawing_since.is_some();
                let over = state.phase != Phase::Live;
                let answered = !state.messages.is_empty() && !busy;
                if over || answered || now >= late || (now >= soon && !busy) {
                    return state.messages.drain(..).collect();
                }
                if busy { late } else { soon }
            };
            tokio::select! {
                _ = revision.changed() => {}
                () = tokio::time::sleep_until(until.into()) => {}
            }
        }
    }

    /// Waits until the invitation is answered, or `until`.
    async fn answer(&self, until: Instant) -> Phase {
        let mut revision = self.revision.subscribe();
        let _listening = self.listen();
        loop {
            revision.borrow_and_update();
            let phase = self.lock().phase;
            if phase != Phase::Invited || Instant::now() >= until {
                return phase;
            }
            tokio::select! {
                _ = revision.changed() => {}
                () = tokio::time::sleep_until(until.into()) => {}
            }
        }
    }

    /// Asks on the bar whether the agent may use `wanted`, and waits for the answer until
    /// `until`. An app they allowed stays allowed for the walkthrough.
    async fn permit(&self, session: u64, wanted: &Wanted, until: Instant) -> Permit {
        let mut revision = self.revision.subscribe();
        let asked = self.update(session, |state| {
            let waiting = state.asking.as_ref() == Some(wanted);
            if !waiting && !state.may_use(wanted) {
                state.refused.remove(&wanted.pid);
                state.asking = Some(wanted.clone());
            }
        });
        if !asked {
            return Permit::Over;
        }
        let _listening = self.listen();
        loop {
            revision.borrow_and_update();
            {
                let state = self.lock();
                if state.session != session || state.phase != Phase::Live {
                    return Permit::Over;
                }
                if state.may_use(wanted) {
                    return Permit::Allowed;
                }
                if state.refused.contains(&wanted.pid) {
                    return Permit::Refused;
                }
            }
            if Instant::now() >= until {
                return Permit::Waiting;
            }
            tokio::select! {
                _ = revision.changed() => {}
                () = tokio::time::sleep_until(until.into()) => {}
            }
        }
    }

    /// Waits out a sentence, then returns what the user said that the agent hasn't heard. That
    /// holds the agent's input until its next caption or wait.
    async fn interruption(&self, late: Instant) -> Interruption {
        let messages = self.next_messages(Instant::now(), late).await;
        let mut state = self.lock();
        if !messages.is_empty() {
            state.held = true;
            return Interruption::Said(messages);
        }
        if state.held {
            Interruption::Unanswered
        } else {
            Interruption::None
        }
    }

    /// The agent answered, or listens.
    fn release(&self) {
        self.lock().held = false;
    }

    /// Takes the user's answer to the app the bar asks about. Returns the app to save, when they
    /// always allow it.
    fn decide(&self, decision: Decision) -> Option<AppRule> {
        let mut state = self.lock();
        let Wanted { pid, name, id } = state.asking.take()?;
        log::info!("Walkthrough may use {name}: {decision:?}");
        if decision == Decision::DontAllow {
            state.refused.insert(pid);
        } else {
            state.allowed.insert(pid, id.clone());
        }
        drop(state);
        self.changed();
        let id = id.filter(|id| decision == Decision::AlwaysAllow && control::can_save(id))?;
        Some(AppRule {
            id,
            name,
            access: AppAccess::Always,
        })
    }

    /// Asks again before the agent uses the app `id`, in a live walkthrough too.
    fn revoke(&self, id: &str) {
        let mut state = self.lock();
        state.always.retain(|app| app.id != id);
        state
            .allowed
            .retain(|_, allowed| allowed.as_deref() != Some(id));
        drop(state);
        self.changed();
    }

    /// Takes back every permission for the app `id`, and answers no when the bar asks about it.
    fn block(&self, id: &str) {
        self.revoke(id);
        let mut state = self.lock();
        if let Some(asked) = state.asking.take_if(|app| app.id.as_deref() == Some(id)) {
            state.refused.insert(asked.pid);
        }
        drop(state);
        self.changed();
    }

    /// Shows on the bar that the agent uses `app`.
    fn using(&self, session: u64, app: &str) {
        self.update(session, |state| {
            let count = state.using.as_ref().map_or(0, |(_, count)| *count);
            state.using = Some((app.into(), count + 1));
        });
    }

    /// Returns when walkthrough `session` is over.
    async fn done(&self, session: u64) {
        let mut revision = self.revision.subscribe();
        loop {
            revision.borrow_and_update();
            {
                let state = self.lock();
                if state.session != session || state.phase != Phase::Live {
                    return;
                }
            }
            if revision.changed().await.is_err() {
                return;
            }
        }
    }

    /// Whether the agent stopped calling long enough ago to give up on it.
    fn abandoned(&self) -> bool {
        let state = self.lock();
        let patience = match state.phase {
            Phase::Idle => return false,
            Phase::Invited => INVITATION,
            Phase::Live => ABANDONED,
        };
        state.waiting == 0 && state.called.is_some_and(|at| at.elapsed() >= patience)
    }
}

struct Listening<'a>(&'a Hub);

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.waiting = state.waiting.saturating_sub(1);
        state.called = Some(Instant::now());
        drop(state);
        self.0.changed();
    }
}

/// Asks the user whether to start, on the bar. `Err` says why it can't ask now.
/// `local` is whether the agent is on this Mac, so it can use apps.
fn invite(title: &str, agent: &str, app: Option<String>, local: bool) -> Result<(), String> {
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
    if HUB.invite(title, agent, app, always)? {
        handle.with_ui(view::open);
        crate::runtime::spawn(async {
            while HUB.lock().phase != Phase::Idle {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if HUB.abandoned() {
                    end(Ending::Timeout);
                }
            }
        });
    }
    Ok(())
}

fn is_running() -> bool {
    HUB.lock().phase == Phase::Live
}

/// Starts the invited walkthrough on the display `target`: the ink, the microphone, and the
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
        Ok(ears) => {
            HUB.update(session, |state| state.ears = Some(ears));
        }
        Err(error) => HUB.hear(session, Heard::Failed(format!("{error:#}"))),
    }
    let watching = std::thread::Builder::new()
        .name("walkthrough".into())
        .spawn(move || watch_ink(session, &target));
    if let Err(error) = watching {
        log::error!("Walkthrough couldn't watch the ink: {error}");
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
        let drawing = pen.drawing_since(telemetry);
        let mut changed = false;
        {
            let mut state = HUB.lock();
            if state.session != session || state.phase != Phase::Live {
                return;
            }
            if state.drawing_since != drawing {
                state.drawing_since = drawing;
                changed = true;
            }
            changed |= state.compose();
        }
        if changed {
            HUB.changed();
        }
        for mark in pen.finished(telemetry) {
            let seen = marks::look_at(&mark, telemetry, target);
            HUB.drew(session, seen, pen.drawing_since(telemetry));
        }
    }
}

fn end(ending: Ending) {
    let was_running = is_running();
    if !HUB.finish(ending) {
        return;
    }
    log::info!("Walkthrough over: {ending:?}");
    if was_running && let Some(telemetry) = capture::telemetry() {
        telemetry.finish_session();
    }
    std::thread::spawn(ax::restore);
    control::stop();
}

/// Follows caption `number`'s element while the caption is up, and finds it again when the page
/// draws it anew.
fn follow(session: u64, number: usize, node: ax::Node, app: Option<String>, query: find::Query) {
    const EVERY: Duration = Duration::from_millis(33);
    const LOOK_AGAIN: Duration = Duration::from_millis(500);
    let run = move || {
        let mut followed = ax::Followed::new(node);
        loop {
            let Ok(frame) = followed.visible_frame() else {
                if !HUB.place(session, number, None) {
                    return;
                }
                std::thread::sleep(LOOK_AGAIN);
                if let Ok(found) = ax::find(app.as_deref(), &query, false) {
                    followed = ax::Followed::new(found.node);
                }
                continue;
            };
            if !HUB.place(session, number, frame) {
                return;
            }
            std::thread::sleep(EVERY);
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("walkthrough-follow".into())
        .spawn(run)
    {
        log::warn!("Walkthrough can't follow the element: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::compose::Utterance;
    use super::*;

    fn live() -> (Hub, u64) {
        let hub = Hub::new();
        assert_eq!(
            hub.invite("Discounts", "Claude", None, Vec::new()),
            Ok(true)
        );
        let session = hub.begin(Instant::now()).unwrap();
        (hub, session)
    }

    fn say(hub: &Hub, session: u64, text: &str) {
        let t0 = hub.lock().ms();
        hub.hear(session, Heard::Began);
        hub.hear(session, Heard::Ended);
        hub.hear(
            session,
            Heard::Said(Utterance {
                t0,
                t1: t0,
                text: text.into(),
                words: Vec::new(),
            }),
        );
    }

    fn soon(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[test]
    fn an_invitation_belongs_to_one_agent() {
        let hub = Hub::new();
        assert_eq!(
            hub.invite("Discounts", "Claude", None, Vec::new()),
            Ok(true)
        );
        assert_eq!(
            hub.invite("Discounts", "Claude", None, Vec::new()),
            Ok(false)
        );
        assert!(hub.invite("Billing", "Codex", None, Vec::new()).is_err());
        assert!(hub.finish(Ending::Declined));
        assert!(!hub.finish(Ending::User));
        assert!(hub.begin(Instant::now()).is_none());
        assert_eq!(hub.invite("Billing", "Codex", None, Vec::new()), Ok(true));
    }

    #[tokio::test]
    async fn words_reach_a_waiting_agent_with_the_caption_they_answer() {
        let (hub, session) = live();
        assert_eq!(hub.caption("The discount field", None, None), Some(1));
        let (messages, ()) = tokio::join!(hub.next_messages(soon(5_000), soon(6_000)), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(hub.snapshot().agent_listens);
            say(&hub, session, "Why is it red?");
        });
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].said.text, "Why is it red?");
        assert_eq!(
            messages[0].during,
            Some((1, "The discount field".to_owned()))
        );
        assert!(!hub.snapshot().agent_listens);
    }

    #[tokio::test]
    async fn a_sentence_belongs_to_the_caption_that_was_up_when_it_began() {
        let (hub, session) = live();
        hub.caption("First", None, None);
        tokio::time::sleep(Duration::from_millis(5)).await;
        let t0 = hub.lock().ms();
        hub.hear(session, Heard::Began);
        tokio::time::sleep(Duration::from_millis(5)).await;
        hub.caption("Second", None, None);
        hub.hear(
            session,
            Heard::Said(Utterance {
                t0,
                t1: t0 + 3,
                text: "Wait, go back.".into(),
                words: Vec::new(),
            }),
        );
        let messages = hub.next_messages(soon(100), soon(100)).await;
        assert_eq!(messages[0].during, Some((1, "First".to_owned())));
    }

    #[tokio::test]
    async fn an_agent_waits_out_a_sentence_past_its_deadline() {
        let (hub, session) = live();
        hub.hear(session, Heard::Began);
        let (messages, ()) = tokio::join!(hub.next_messages(soon(10), soon(5_000)), async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            say(&hub, session, "Make it blue.");
            hub.hear(session, Heard::Nothing);
        });
        assert_eq!(messages.len(), 1);
        let started = Instant::now();
        assert!(
            hub.next_messages(soon(30), soon(5_000)).await.is_empty(),
            "a quiet user"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn ending_wakes_the_agent_and_keeps_unread_messages() {
        let (hub, session) = live();
        say(&hub, session, "Ship it.");
        hub.finish(Ending::User);
        let messages = hub.next_messages(soon(5_000), soon(5_000)).await;
        assert_eq!(messages.len(), 1);
        assert_eq!(hub.lock().ending, Some(Ending::User));
        say(&hub, session, "Too late.");
        assert!(hub.lock().messages.is_empty());
    }

    #[test]
    fn an_older_caption_cannot_be_moved() {
        let (hub, session) = live();
        hub.caption("First", None, None);
        hub.caption("Second", None, None);
        assert!(!hub.place(session, 1, None));
        assert!(hub.place(session, 2, Some([1.0, 2.0, 3.0, 4.0])));
        let caption = hub.snapshot().caption.unwrap();
        assert_eq!(caption.target, Some([1.0, 2.0, 3.0, 4.0]));
        assert!(!hub.place(session + 1, 2, None));
    }

    #[tokio::test]
    async fn an_invitation_is_answered() {
        let hub = Hub::new();
        hub.invite("Discounts", "Claude", None, Vec::new()).unwrap();
        assert_eq!(hub.answer(soon(10)).await, Phase::Invited);
        let (phase, _) = tokio::join!(hub.answer(soon(5_000)), async { hub.begin(Instant::now()) });
        assert_eq!(phase, Phase::Live);
    }

    fn wanted(pid: i32, id: &str) -> Wanted {
        Wanted {
            pid,
            name: format!("App {pid}"),
            id: (!id.is_empty()).then(|| id.into()),
        }
    }

    #[tokio::test]
    async fn an_app_needs_a_yes_each_walkthrough() {
        let (hub, session) = live();
        let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
        let now = Instant::now;
        assert_eq!(hub.permit(session, &safari, now()).await, Permit::Waiting);
        let question = hub.snapshot().asking.unwrap();
        assert_eq!((question.app.as_str(), question.can_save), ("App 7", true));
        assert_eq!(hub.decide(Decision::Allow), None);
        assert_eq!(hub.snapshot().asking, None);
        assert_eq!(hub.permit(session, &safari, now()).await, Permit::Allowed);

        assert_eq!(hub.permit(session, &notes, now()).await, Permit::Waiting);
        let later = now() + Duration::from_secs(5);
        let (answer, _) = tokio::join!(hub.permit(session, &notes, later), async {
            hub.decide(Decision::DontAllow)
        });
        assert_eq!(answer, Permit::Refused);

        hub.finish(Ending::User);
        assert_eq!(hub.permit(session, &safari, now()).await, Permit::Over);
        assert_eq!(hub.invite("Again", "Claude", None, Vec::new()), Ok(true));
        let next = hub.begin(now()).unwrap();
        assert_eq!(hub.permit(next, &safari, now()).await, Permit::Waiting);
    }

    #[tokio::test]
    async fn a_saved_app_skips_the_question_until_it_is_removed() {
        let hub = Hub::new();
        let saved = AppRule {
            id: "com.apple.Safari".into(),
            name: "Safari".into(),
            access: AppAccess::Always,
        };
        let invited = hub.invite("Discounts", "Claude", None, vec![saved]);
        assert_eq!(invited, Ok(true));
        assert_eq!(hub.snapshot().always, ["Safari"]);
        let session = hub.begin(Instant::now()).unwrap();
        let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
        let permit = |app| hub.permit(session, app, Instant::now());
        assert_eq!(permit(&safari).await, Permit::Allowed);
        assert_eq!(permit(&notes).await, Permit::Waiting);
        let to_save = hub.decide(Decision::AlwaysAllow).unwrap();
        assert_eq!(to_save.id, "com.apple.Notes");
        assert_eq!(to_save.access, AppAccess::Always);

        // Removing one app leaves the other alone.
        hub.revoke("com.apple.Safari");
        assert_eq!(permit(&safari).await, Permit::Waiting);
        assert_eq!(permit(&notes).await, Permit::Allowed);
        hub.revoke("com.apple.Notes");
        assert_eq!(permit(&notes).await, Permit::Waiting);
    }

    #[tokio::test]
    async fn blocking_an_app_answers_its_question_and_takes_back_a_yes() {
        let (hub, session) = live();
        let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
        let now = Instant::now;
        assert_eq!(hub.permit(session, &notes, now()).await, Permit::Waiting);
        hub.decide(Decision::Allow);

        let later = now() + Duration::from_secs(5);
        let (answer, ()) = tokio::join!(hub.permit(session, &safari, later), async {
            hub.block("com.apple.Notes");
            assert_eq!(hub.snapshot().asking.unwrap().app, "App 7");
            hub.block("com.apple.Safari");
        });
        assert_eq!(answer, Permit::Refused);
        assert_eq!(hub.snapshot().asking, None);
        assert!(!hub.lock().may_use(&notes));
    }

    #[tokio::test]
    async fn a_sensitive_app_cannot_be_saved() {
        let (hub, session) = live();
        for id in ["com.1password.1password", ""] {
            let app = wanted(9, id);
            let asked = hub.permit(session, &app, Instant::now()).await;
            assert_eq!(asked, Permit::Waiting);
            assert!(!hub.snapshot().asking.unwrap().can_save);
            assert_eq!(hub.decide(Decision::AlwaysAllow), None);
            assert_eq!(
                hub.permit(session, &app, Instant::now()).await,
                Permit::Allowed
            );
            hub.lock().allowed.clear();
        }
    }

    #[tokio::test]
    async fn pressing_end_stops_a_call() {
        let (hub, session) = live();
        let wait = tokio::time::timeout(Duration::from_secs(5), hub.done(session));
        let (stopped, ()) = tokio::join!(wait, async {
            hub.finish(Ending::User);
        });
        assert!(stopped.is_ok());
    }

    #[tokio::test]
    async fn a_word_stops_queued_actions_until_the_agent_answers() {
        let (hub, session) = live();
        let act = || hub.interruption(Instant::now());
        assert_eq!(act().await, Interruption::None);
        say(&hub, session, "We're done with this");
        assert!(matches!(act().await, Interruption::Said(said) if said.len() == 1));
        assert_eq!(act().await, Interruption::Unanswered);
        assert_eq!(act().await, Interruption::Unanswered);
        hub.release();
        assert_eq!(act().await, Interruption::None);
    }
}
