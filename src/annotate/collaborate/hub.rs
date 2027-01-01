use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::compose::{Composer, Now, Said, SeenMark};
use super::ears::{Ears, Heard};
use super::outline::{Highlight, Pointed};
use super::permissions::{Decision, Permissions, Question, Wanted};
use super::sessions::{self, Log, Reply};
use crate::annotate::model::Stroke;
use crate::annotate::screens::Rect;
use crate::settings::{AppRule, SentencePause};

const INVITATION_PATIENCE: Duration = Duration::from_secs(120);
const LIVE_PATIENCE: Duration = Duration::from_secs(15 * 60);
const LAST_WORDS: Duration = Duration::from_secs(8);

pub const CURSOR_GLIDE: Duration = Duration::from_millis(380);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Invited,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Declined,
    User,
    Agent,
    Timeout,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Caption {
    pub number: usize,
    pub step: Option<String>,
    pub text: String,
    pub at: u64,
    pub highlight: Highlight,
    pub target: Option<Rect>,
}

impl Caption {
    pub fn has_ink(&self) -> bool {
        self.target.is_some() && self.highlight.outline.is_ink()
    }

    pub fn pointed(&self) -> Option<Pointed> {
        self.target.map(|element| Pointed {
            element,
            highlight: self.highlight,
        })
    }
}

pub type ScreenPoint = [f64; 2];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor {
    pub at: ScreenPoint,
    pub moved: Instant,
    pub clicked: Option<(ScreenPoint, Instant)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub said: Said,
    pub during: Option<(usize, String)>,
    pub at: Instant,
    pub lost: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Interruption {
    None,
    Said(Vec<Message>),
    Unanswered,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permit {
    Allowed,
    Refused,
    Waiting,
    Over,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Read,
    Act,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Objection {
    Over,
    NotAllowed,
    UserFirst,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AgentReply {
    #[default]
    NotOwed,
    Owed,
    OwedAfterShortWait,
}

#[derive(Debug, PartialEq)]
pub struct Listened {
    pub messages: Vec<Message>,
    pub cut_short: bool,
}

#[derive(Default)]
pub struct State {
    pub phase: Phase,
    pub session: u64,
    pub ending: Option<Ending>,
    ended: Option<Instant>,
    pub title: String,
    pub agent: String,
    pub app: Option<String>,
    permissions: Permissions,
    using: Option<(String, u64)>,
    cursor: Option<Cursor>,
    reply: AgentReply,
    clock: Option<Instant>,
    called: Option<Instant>,
    waiting: usize,
    captions: Vec<Caption>,
    composer: Composer,
    drawing_since: Option<u64>,
    untranscribed: usize,
    pub speaking: bool,
    words: String,
    messages: VecDeque<Message>,
    muted: bool,
    ready: bool,
    trouble: Option<String>,
    ears: Option<Ears>,
    log: Option<Log>,
    ink_at_end: Option<mpsc::Sender<Vec<Stroke>>>,
    previous: Option<Box<State>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub phase: Phase,
    pub session: u64,
    pub title: String,
    pub agent: String,
    pub caption: Option<Caption>,
    pub always: Vec<String>,
    pub asking: Option<Question>,
    pub using: Option<(String, u64)>,
    pub cursor: Option<Cursor>,
    pub speaking: bool,
    pub words: String,
    pub ready: bool,
    pub muted: bool,
    pub trouble: Option<String>,
    pub unread: usize,
    pub agent_listens: bool,
    pub begun: Option<Instant>,
}

impl State {
    pub fn is_live(&self, session: u64) -> bool {
        self.session == session && self.phase == Phase::Live
    }

    #[cfg(debug_assertions)]
    pub fn captions(&self) -> usize {
        self.captions.len()
    }

    fn of(&mut self, session: u64) -> Option<&mut State> {
        if self.session == session {
            return Some(self);
        }
        self.previous
            .as_deref_mut()
            .filter(|state| state.session == session)
    }

    fn takes_last_words(&self) -> bool {
        self.phase == Phase::Live || self.ended.is_some_and(|at| at.elapsed() < LAST_WORDS)
    }

    fn ms(&self) -> u64 {
        self.clock
            .map_or(0, |clock| clock.elapsed().as_millis() as u64)
    }

    fn busy(&self) -> bool {
        self.untranscribed > 0 || self.drawing_since.is_some()
    }

    pub fn compose(&mut self) -> bool {
        let now = Now {
            ms: self.ms(),
            over: self.phase != Phase::Live,
            hearing: self.untranscribed > 0,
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
        self.write(|| sessions::Event::Replied {
            number: during.as_ref().map_or(0, |(number, _)| *number),
            reply: Reply::new(&said, lost.is_some()),
        });
        self.messages.push_back(Message {
            said,
            during,
            at: Instant::now(),
            lost,
        });
    }

    fn write(&self, event: impl FnOnce() -> sessions::Event) {
        if let Some(log) = &self.log {
            log.send(event());
        }
    }

    fn deliver(&mut self) -> Vec<Message> {
        if !self.messages.is_empty() {
            self.reply = AgentReply::Owed;
        }
        self.messages.drain(..).collect()
    }

    fn finish(&mut self, ending: Ending) -> Option<Ears> {
        if self.phase == Phase::Live {
            self.write(|| sessions::Event::Ended {
                duration_ms: self.ms(),
            });
        }
        self.phase = Phase::Idle;
        self.ending = Some(ending);
        self.ended = Some(Instant::now());
        self.permissions.stop_asking();
        self.speaking = false;
        if self.ink_at_end.is_none() {
            self.drawing_since = None;
        }
        self.compose();
        self.ears.take()
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase,
            session: self.session,
            title: self.title.clone(),
            agent: self.agent.clone(),
            caption: (self.phase == Phase::Live)
                .then(|| self.captions.last().cloned())
                .flatten(),
            always: self.permissions.always_names(),
            asking: self.permissions.question(),
            using: self.using.clone(),
            cursor: self.cursor.filter(|_| self.phase == Phase::Live),
            speaking: self.speaking,
            words: self.words.clone(),
            ready: self.ready,
            muted: self.muted,
            trouble: self.trouble.clone(),
            unread: self.messages.len(),
            agent_listens: self.waiting > 0,
            begun: self.clock,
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

    pub fn live_session(&self) -> Option<u64> {
        let state = self.lock();
        (state.phase == Phase::Live).then_some(state.session)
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
        let mut previous = std::mem::take(&mut *state);
        previous.previous = None;
        *state = State {
            previous: Some(Box::new(previous)),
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

    /// Starts the session they accepted. `record` opens its log before anyone can see it's live.
    pub fn begin(
        &self,
        clock: Instant,
        muted: bool,
        record: impl FnOnce(&State) -> Option<Log>,
    ) -> Option<u64> {
        let mut state = self.lock();
        if state.phase != Phase::Invited {
            return None;
        }
        state.log = record(&state);
        state.phase = Phase::Live;
        state.clock = Some(clock);
        state.muted = muted;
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

    pub fn abandon(&self) -> Option<Phase> {
        self.finish_if(Ending::Timeout, |state| {
            let patience = match state.phase {
                Phase::Live => LIVE_PATIENCE,
                _ => INVITATION_PATIENCE,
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
        let mut current = self.lock();
        let Some(state) = current.of(session) else {
            return;
        };
        let last_words = state.untranscribed > 0
            && matches!(heard, Heard::Said(_) | Heard::Lost { .. } | Heard::Nothing);
        if !(state.phase == Phase::Live || last_words) {
            return;
        }
        match heard {
            Heard::Began => {
                state.untranscribed += 1;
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
                state.untranscribed = state.untranscribed.saturating_sub(1);
                if !state.speaking {
                    state.words = utterance.text.clone();
                }
                state.composer.heard(utterance);
            }
            Heard::Lost { t0, why } => {
                state.untranscribed = state.untranscribed.saturating_sub(1);
                let said = Said {
                    t0,
                    ..Said::default()
                };
                state.note(said, Some(why));
            }
            Heard::Nothing => state.untranscribed = state.untranscribed.saturating_sub(1),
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
        drop(current);
        self.changed();
    }

    pub fn drew(&self, session: u64, marks: Vec<SeenMark>, still_drawing: Option<u64>) {
        let mut current = self.lock();
        let Some(state) = current.of(session).filter(|state| state.takes_last_words()) else {
            return;
        };
        for mark in marks {
            state.composer.drew(mark);
        }
        state.drawing_since = still_drawing;
        state.compose();
        drop(current);
        self.changed();
    }

    pub fn caption(
        &self,
        session: u64,
        text: &str,
        step: Option<String>,
        highlight: Highlight,
        target: Option<Rect>,
    ) -> Option<usize> {
        let mut number = None;
        self.update(session, |state| {
            let caption = Caption {
                number: state.captions.len() + 1,
                step,
                text: text.into(),
                at: state.ms(),
                highlight,
                target,
            };
            number = Some(caption.number);
            state.write(|| sessions::Event::Caption {
                number: caption.number,
                text: caption.text.clone(),
            });
            state.captions.push(caption);
            state.reply = AgentReply::NotOwed;
        });
        number
    }

    /// Moves caption `number`'s target. `false` once another caption is up.
    pub fn place(&self, session: u64, number: usize, target: Option<Rect>) -> bool {
        let mut state = self.lock();
        if !state.is_live(session) {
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

    pub fn toggle_mute(&self) {
        let muted = {
            let state = self.lock();
            if state.phase != Phase::Live {
                return;
            }
            state.muted
        };
        self.mute(!muted);
    }

    pub fn set_pause(&self, pause: SentencePause) {
        if let Some(ears) = &self.lock().ears {
            ears.set_pause(pause);
        }
    }

    pub fn log(&self, session: u64) -> Option<Log> {
        self.lock().of(session)?.log.clone()
    }

    pub fn caption_at(&self, session: u64, ms: u64) -> Option<Caption> {
        let mut current = self.lock();
        let captions = &current.of(session)?.captions;
        captions.iter().rfind(|caption| caption.at <= ms).cloned()
    }

    pub fn pointed_at(&self, session: u64, number: usize) -> Option<Pointed> {
        let mut current = self.lock();
        let captions = &current.of(session)?.captions;
        captions.iter().find(|c| c.number == number)?.pointed()
    }

    pub fn still_pointed_at(&self, session: u64, number: usize) -> Option<Pointed> {
        let mut current = self.lock();
        let newest = current.of(session)?.captions.last()?;
        (newest.number == number).then(|| newest.pointed())?
    }

    pub fn on_end_send_ink(&self, session: u64, to: mpsc::Sender<Vec<Stroke>>) {
        self.update(session, |state| state.ink_at_end = Some(to));
    }

    pub fn send_ink_at_end(&self, strokes: Vec<Stroke>) {
        let mut state = self.lock();
        let previous = state.previous.as_deref_mut();
        let to = previous
            .and_then(|previous| previous.ink_at_end.take())
            .or_else(|| state.ink_at_end.take());
        if let Some(to) = to {
            let _ = to.send(strokes);
        }
    }

    pub fn attach(&self, session: u64, ears: Ears) {
        self.update(session, |state| {
            ears.mute(state.muted);
            state.ears = Some(ears);
        });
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
        self.hear_out(session, soon, late, None).await.messages
    }

    /// Like `next_messages`, but stops after `short_wait` once the agent owes the user a reply,
    /// even when another call was the one that delivered their words. Each delivery shortens one
    /// wait.
    pub async fn wait_for_user(
        &self,
        session: u64,
        soon: Instant,
        late: Instant,
        short_wait: Duration,
    ) -> Listened {
        self.hear_out(session, soon, late, Some(short_wait)).await
    }

    async fn hear_out(
        &self,
        session: u64,
        asked: Instant,
        late: Instant,
        short_wait: Option<Duration>,
    ) -> Listened {
        let mut revision = self.revision.subscribe();
        let _listening = self.listen(session);
        let mut short: Option<Instant> = None;
        loop {
            revision.borrow_and_update();
            let now = Instant::now();
            let until = {
                let mut state = self.lock();
                if state.session != session {
                    return Listened {
                        messages: Vec::new(),
                        cut_short: false,
                    };
                }
                match (state.reply, short_wait) {
                    (AgentReply::NotOwed, _) => short = None,
                    (AgentReply::Owed, Some(short_wait)) => {
                        state.reply = AgentReply::OwedAfterShortWait;
                        short = Some(now + short_wait);
                    }
                    _ => {}
                }
                let soon = short.map_or(asked, |short| short.min(asked));
                let late = state.ended.map_or(late, |at| late.min(at + LAST_WORDS));
                let busy = state.busy();
                let over = state.phase != Phase::Live && !busy;
                let answered = !state.messages.is_empty() && !busy;
                let quiet = now >= soon && !busy && !state.composer.has_marks();
                if over || answered || quiet || now >= late {
                    return Listened {
                        messages: state.deliver(),
                        cut_short: short.is_some(),
                    };
                }
                if now >= soon { late } else { soon.min(late) }
            };
            tokio::select! {
                _ = revision.changed() => {}
                () = tokio::time::sleep_until(until.into()) => {}
            }
        }
    }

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
                match state.permissions.take_answer(wanted) {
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

    pub async fn interruption(&self, session: u64, late: Instant) -> Interruption {
        let messages = self.next_messages(session, Instant::now(), late).await;
        if !messages.is_empty() {
            return Interruption::Said(messages);
        }
        let state = self.lock();
        if state.busy() || state.composer.has_marks() {
            Interruption::Busy
        } else if state.reply != AgentReply::NotOwed {
            Interruption::Unanswered
        } else {
            Interruption::None
        }
    }

    pub fn objection(&self, session: u64, wanted: &Wanted, how: Use) -> Option<Objection> {
        let state = self.lock();
        if !state.is_live(session) {
            return Some(Objection::Over);
        }
        if !state.permissions.may_use(wanted) {
            return Some(Objection::NotAllowed);
        }
        let unanswered = state.reply != AgentReply::NotOwed
            || state.busy()
            || state.composer.has_marks()
            || !state.messages.is_empty();
        (how == Use::Act && unanswered).then_some(Objection::UserFirst)
    }

    pub fn decide(&self, pid: i32, decision: Decision) -> Option<AppRule> {
        let saved = self.lock().permissions.decide(pid, decision);
        self.changed();
        saved
    }

    pub fn revoke(&self, id: &str) {
        self.lock().permissions.revoke(id);
        self.changed();
    }

    pub fn block(&self, id: &str) {
        self.lock().permissions.block(id);
        self.changed();
    }

    pub fn using(&self, session: u64, app: &str) {
        self.update(session, |state| {
            let count = state.using.as_ref().map_or(0, |(_, count)| *count);
            state.using = Some((app.into(), count + 1));
        });
    }

    pub fn point(&self, session: u64, at: ScreenPoint) {
        self.update(session, |state| {
            state.cursor = Some(Cursor {
                at,
                moved: Instant::now(),
                clicked: state.cursor.and_then(|cursor| cursor.clicked),
            });
        });
    }

    pub fn clicked(&self, session: u64) {
        self.update(session, |state| {
            if let Some(cursor) = &mut state.cursor {
                cursor.clicked = Some((cursor.at, Instant::now()));
            }
        });
    }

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
