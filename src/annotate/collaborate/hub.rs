//! The state of a Collaborate session, shared by the bar, the microphone, the pen and the agent's
//! calls. `Hub::revision` changes with it, which wakes everyone who waits on it.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::compose::{Composer, Now, Said, SeenMark};
use super::ears::{Ears, Heard};
use super::permissions::{Decision, Permissions, Question, Wanted};
use crate::annotate::screens::Rect;
use crate::settings::AppRule;

/// How long an invitation stays up after the agent stops asking.
const INVITATION: Duration = Duration::from_secs(120);
/// How long a session stays open without a call from its agent.
const ABANDONED: Duration = Duration::from_secs(15 * 60);
/// How long the agent waits for the user's last words once the session is over.
const LAST_WORDS: Duration = Duration::from_secs(8);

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
    /// When it went up, on the session's clock.
    pub at: u64,
    /// Where the element it points at shows, in global points. `None` without one, and while
    /// it's scrolled out of view.
    pub target: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub said: Said,
    /// The number and text of the caption that was up when they began.
    pub during: Option<(usize, String)>,
    pub at: Instant,
    /// Why what they said has no words here, when Bespoke heard them and couldn't transcribe it.
    pub lost: Option<String>,
}

/// Why the agent can't act yet.
#[derive(Debug, PartialEq)]
pub enum Interruption {
    None,
    Said(Vec<Message>),
    /// They spoke, and the agent went on without answering.
    Unanswered,
    /// They're still talking or drawing.
    Busy,
}

/// Whether the agent may use an app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permit {
    Allowed,
    Refused,
    /// They haven't answered yet.
    Waiting,
    /// The session ended first.
    Over,
}

/// What stops an action right before it's sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Objection {
    Over,
    NotAllowed,
    /// They're talking or drawing, or the agent hasn't answered what they said.
    Unanswered,
}

#[derive(Default)]
pub struct State {
    pub phase: Phase,
    /// Counts sessions, so a call or a thread from an earlier one can tell it's over.
    pub session: u64,
    pub ending: Option<Ending>,
    ended: Option<Instant>,
    title: String,
    agent: String,
    pub app: Option<String>,
    permissions: Permissions,
    /// The app the agent used last, and how many times it has used one.
    using: Option<(String, u64)>,
    /// The agent has the user's words and hasn't answered them. It sends no input until it does,
    /// so actions it had queued stop too.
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
    pub speaking: bool,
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
    pub session: u64,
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
    pub fn is_live(&self, session: u64) -> bool {
        self.session == session && self.phase == Phase::Live
    }

    /// How many captions the session has shown.
    #[cfg(debug_assertions)]
    pub fn captions(&self) -> usize {
        self.captions.len()
    }

    fn ms(&self) -> u64 {
        self.clock
            .map_or(0, |clock| clock.elapsed().as_millis() as u64)
    }

    /// Someone is in the middle of a sentence or a stroke.
    fn busy(&self) -> bool {
        self.hearing > 0 || self.drawing_since.is_some()
    }

    /// Turns what's complete into messages. Once the session is over, no words can follow a
    /// mark, so it stops waiting for them.
    pub fn compose(&mut self) -> bool {
        let now = Now {
            ms: match self.phase {
                Phase::Live => self.ms(),
                _ => u64::MAX,
            },
            hearing: self.hearing > 0,
            drawing_since: self.drawing_since,
        };
        let said = self.composer.take(now);
        let any = !said.is_empty();
        for said in said {
            self.note(said, None);
        }
        any
    }

    fn note(&mut self, said: Said, lost: Option<String>) {
        let during = self
            .captions
            .iter()
            .rfind(|caption| caption.at <= said.t0)
            .map(|caption| (caption.number, caption.text.clone()));
        self.messages.push_back(Message {
            said,
            during,
            at: Instant::now(),
            lost,
        });
    }

    /// Takes the messages for the agent, which has to answer them before it acts.
    fn deliver(&mut self) -> Vec<Message> {
        self.held |= !self.messages.is_empty();
        self.messages.drain(..).collect()
    }

    fn finish(&mut self, ending: Ending) -> Option<Ears> {
        self.phase = Phase::Idle;
        self.ending = Some(ending);
        self.ended = Some(Instant::now());
        self.captioned = false;
        self.permissions.stop_asking();
        self.speaking = false;
        self.drawing_since = None;
        self.compose();
        self.ears.take()
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase,
            session: self.session,
            title: self.title.clone(),
            agent: self.agent.clone(),
            caption: self
                .captioned
                .then(|| self.captions.last().cloned())
                .flatten(),
            always: self.permissions.always_names(),
            asking: self.permissions.question(),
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

pub struct Hub {
    state: Mutex<State>,
    pub revision: watch::Sender<u64>,
}

impl Hub {
    pub fn new() -> Self {
        Self {
            state: Mutex::default(),
            revision: watch::Sender::new(0),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn changed(&self) {
        self.revision.send_modify(|revision| *revision += 1);
    }

    /// Changes the state of `session` and wakes everyone who follows it. Does nothing once it's
    /// over.
    pub fn update(&self, session: u64, change: impl FnOnce(&mut State)) -> bool {
        let mut state = self.lock();
        if !state.is_live(session) {
            return false;
        }
        change(&mut state);
        drop(state);
        self.changed();
        true
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock().snapshot()
    }

    /// Puts the invitation up and returns its session number, or `None` when the agent asked
    /// again and it's already up. `always` are the apps the agent may use without asking, which
    /// the invitation lists.
    pub fn invite(
        &self,
        title: &str,
        agent: &str,
        app: Option<String>,
        always: Vec<AppRule>,
    ) -> Result<Option<u64>, String> {
        let mut state = self.lock();
        if state.phase != Phase::Idle {
            if state.title == title && state.agent == agent {
                return Ok(None);
            }
            return Err(format!(
                "Another Collaborate session is running: \"{}\", from {}. End it with \
                 end_collaboration if it's yours.",
                state.title, state.agent
            ));
        }
        let session = state.session + 1;
        *state = State {
            phase: Phase::Invited,
            session,
            title: title.into(),
            agent: agent.into(),
            app,
            permissions: Permissions::new(always),
            called: Some(Instant::now()),
            ..State::default()
        };
        drop(state);
        self.changed();
        Ok(Some(session))
    }

    /// Starts the invited session's clock at `clock` and returns its session number.
    pub fn begin(&self, clock: Instant) -> Option<u64> {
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

    /// Ends the session or the invitation, and returns which it was. Messages the agent hasn't
    /// read stay until the next invitation, and a sentence they had begun still joins them.
    pub fn finish(&self, ending: Ending) -> Option<Phase> {
        self.finish_if(ending, |_| true)
    }

    /// As `finish`, for an invitation alone. `false` when a session is live.
    pub fn withdraw(&self) -> bool {
        self.finish_if(Ending::Timeout, |state| state.phase == Phase::Invited);
        self.lock().phase != Phase::Live
    }

    /// As `finish`, once the agent stopped calling long enough ago to give up on it.
    pub fn abandon(&self) -> Option<Phase> {
        self.finish_if(Ending::Timeout, |state| {
            let patience = match state.phase {
                Phase::Live => ABANDONED,
                _ => INVITATION,
            };
            state.waiting == 0 && state.called.is_some_and(|at| at.elapsed() >= patience)
        })
    }

    fn finish_if(&self, ending: Ending, when: impl FnOnce(&State) -> bool) -> Option<Phase> {
        let mut state = self.lock();
        let was = state.phase;
        if was == Phase::Idle || !when(&state) {
            return None;
        }
        let ears = state.finish(ending);
        drop(state);
        drop(ears);
        self.changed();
        Some(was)
    }

    pub fn hear(&self, session: u64, heard: Heard) {
        let mut state = self.lock();
        // Words begun before the end still count. Nothing after it does.
        let last_words = state.hearing > 0
            && matches!(heard, Heard::Said(_) | Heard::Lost { .. } | Heard::Nothing);
        if state.session != session || !(state.phase == Phase::Live || last_words) {
            return;
        }
        match heard {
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
            }
            Heard::Lost { t0, why } => {
                state.hearing = state.hearing.saturating_sub(1);
                let said = Said {
                    t0,
                    ..Said::default()
                };
                state.note(said, Some(why));
            }
            Heard::Nothing => state.hearing = state.hearing.saturating_sub(1),
            Heard::Ready => {
                state.ready = true;
                state.trouble = None;
            }
            Heard::Failed(why) => {
                log::warn!("Collaborate can't hear: {why}");
                state.trouble = Some(why);
            }
        }
        state.compose();
        drop(state);
        self.changed();
    }

    /// Adds the marks that were finished together, so a sentence that waits for them gets all.
    pub fn drew(&self, session: u64, marks: Vec<SeenMark>, still_drawing: Option<u64>) {
        self.update(session, |state| {
            for mark in marks {
                state.composer.drew(mark);
            }
            state.drawing_since = still_drawing;
            state.compose();
        });
    }

    /// Puts up a caption, which answers what the user said, and returns its number.
    pub fn caption(
        &self,
        session: u64,
        text: &str,
        step: Option<String>,
        target: Option<Rect>,
    ) -> Option<usize> {
        let mut number = None;
        self.update(session, |state| {
            let caption = Caption {
                number: state.captions.len() + 1,
                step,
                text: text.into(),
                at: state.ms(),
                target,
            };
            number = Some(caption.number);
            state.captions.push(caption);
            state.captioned = true;
            state.held = false;
        });
        number
    }

    /// Moves caption `number`'s target. `false` once another caption is up.
    pub fn place(&self, session: u64, number: usize, target: Option<Rect>) -> bool {
        let mut state = self.lock();
        if !state.is_live(session) || !state.captioned {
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

    pub fn mute(&self, muted: bool) {
        let mut state = self.lock();
        state.muted = muted;
        if let Some(ears) = &state.ears {
            ears.mute(muted);
        }
        drop(state);
        self.changed();
    }

    pub fn attach(&self, session: u64, ears: Ears) {
        self.update(session, |state| state.ears = Some(ears));
    }

    /// Notes how long the pen has been down, and composes what's ready. `false` once `session`
    /// is over.
    pub fn watch(&self, session: u64, drawing_since: Option<u64>) -> bool {
        let mut state = self.lock();
        if !state.is_live(session) {
            return false;
        }
        let moved = state.drawing_since != drawing_since;
        state.drawing_since = drawing_since;
        let composed = state.compose();
        drop(state);
        if moved || composed {
            self.changed();
        }
        true
    }

    /// Notes a call from the agent. While the guard lives, the bar says the agent is listening.
    fn listen(&self, session: u64) -> Listening<'_> {
        let mut state = self.lock();
        if state.session == session {
            state.waiting += 1;
            state.called = Some(Instant::now());
        }
        drop(state);
        self.changed();
        Listening { hub: self, session }
    }

    /// Waits until the user has said or drawn something, `session` ends, or `soon` passes. When
    /// they're in the middle of a sentence it waits on, up to `late`.
    pub async fn next_messages(&self, session: u64, soon: Instant, late: Instant) -> Vec<Message> {
        let mut revision = self.revision.subscribe();
        let _listening = self.listen(session);
        loop {
            revision.borrow_and_update();
            let now = Instant::now();
            let until = {
                let mut state = self.lock();
                if state.session != session {
                    return Vec::new();
                }
                let late = state.ended.map_or(late, |at| late.min(at + LAST_WORDS));
                let busy = state.busy();
                let over = state.phase != Phase::Live && !busy;
                let answered = !state.messages.is_empty() && !busy;
                // A mark without words becomes a message only after a while.
                let quiet = now >= soon && !busy && !state.composer.has_marks();
                if over || answered || quiet || now >= late {
                    return state.deliver();
                }
                if now >= soon { late } else { soon.min(late) }
            };
            tokio::select! {
                _ = revision.changed() => {}
                () = tokio::time::sleep_until(until.into()) => {}
            }
        }
    }

    /// Waits until the invitation is answered, or `until`.
    pub async fn answer(&self, session: u64, until: Instant) -> Phase {
        let mut revision = self.revision.subscribe();
        let _listening = self.listen(session);
        loop {
            revision.borrow_and_update();
            let phase = {
                let state = self.lock();
                if state.session == session {
                    state.phase
                } else {
                    Phase::Idle
                }
            };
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
    /// `until`. An app they allowed stays allowed for the session.
    pub async fn permit(&self, session: u64, wanted: &Wanted, until: Instant) -> Permit {
        let mut revision = self.revision.subscribe();
        if !self.update(session, |state| state.permissions.ask(wanted)) {
            return Permit::Over;
        }
        let _listening = self.listen(session);
        loop {
            revision.borrow_and_update();
            {
                let mut state = self.lock();
                if !state.is_live(session) {
                    return Permit::Over;
                }
                match state.permissions.answer(wanted) {
                    Some(true) => return Permit::Allowed,
                    Some(false) => return Permit::Refused,
                    None => {}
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

    /// Waits out a sentence, then returns what the user said that the agent hasn't heard.
    pub async fn interruption(&self, session: u64, late: Instant) -> Interruption {
        let messages = self.next_messages(session, Instant::now(), late).await;
        if !messages.is_empty() {
            return Interruption::Said(messages);
        }
        let state = self.lock();
        if state.busy() || state.composer.has_marks() {
            Interruption::Busy
        } else if state.held {
            Interruption::Unanswered
        } else {
            Interruption::None
        }
    }

    /// What stops the agent from using `wanted` this moment. `acting` is whether it sends input,
    /// which waits for the user where reading doesn't.
    pub fn objection(&self, session: u64, wanted: &Wanted, acting: bool) -> Option<Objection> {
        let state = self.lock();
        if !state.is_live(session) {
            return Some(Objection::Over);
        }
        if !state.permissions.may_use(wanted) {
            return Some(Objection::NotAllowed);
        }
        let unanswered =
            state.held || state.busy() || state.composer.has_marks() || !state.messages.is_empty();
        (acting && unanswered).then_some(Objection::Unanswered)
    }

    /// The agent listens, which lets it act again.
    pub fn release(&self, session: u64) {
        self.update(session, |state| state.held = false);
    }

    /// Takes the user's answer about the app `pid`. Returns the app to save, when they always
    /// allow it.
    pub fn decide(&self, pid: i32, decision: Decision) -> Option<AppRule> {
        let saved = self.lock().permissions.decide(pid, decision);
        self.changed();
        saved
    }

    /// Asks again before the agent uses the app `id`, in a live session too.
    pub fn revoke(&self, id: &str) {
        self.lock().permissions.revoke(id);
        self.changed();
    }

    /// Takes back every permission for the app `id`, and answers no when the bar asks about it.
    pub fn block(&self, id: &str) {
        self.lock().permissions.block(id);
        self.changed();
    }

    /// Shows on the bar that the agent uses `app`.
    pub fn using(&self, session: u64, app: &str) {
        self.update(session, |state| {
            let count = state.using.as_ref().map_or(0, |(_, count)| *count);
            state.using = Some((app.into(), count + 1));
        });
    }

    /// Returns when `session` is over.
    pub async fn done(&self, session: u64) {
        let mut revision = self.revision.subscribe();
        loop {
            revision.borrow_and_update();
            if !self.lock().is_live(session) || revision.changed().await.is_err() {
                return;
            }
        }
    }
}

struct Listening<'a> {
    hub: &'a Hub,
    session: u64,
}

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        let mut state = self.hub.lock();
        if state.session == self.session {
            state.waiting = state.waiting.saturating_sub(1);
            state.called = Some(Instant::now());
        }
        drop(state);
        self.hub.changed();
    }
}

#[cfg(test)]
mod tests;
