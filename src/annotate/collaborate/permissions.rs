//! Which apps the agent may use in one session. The bar asks about one app at a time, and an
//! answer names the app it's for, so a click can't land on a question that replaced it.

use std::collections::{HashMap, HashSet, VecDeque};

use super::control::can_save;
use crate::settings::{AppAccess, AppRule};

/// An app the agent wants to use.
#[derive(Clone, Debug, PartialEq)]
pub struct Wanted {
    pub pid: i32,
    pub name: String,
    /// Its bundle ID, when it has one.
    pub id: Option<String>,
}

/// The question on the bar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Question {
    pub pid: i32,
    pub app: String,
    /// Whether the bar offers Always Allow.
    pub can_save: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    DontAllow,
    /// Until the session ends.
    Allow,
    AlwaysAllow,
}

#[derive(Default)]
pub struct Permissions {
    /// The apps the user always allows, as the bar listed them when they pressed Start.
    always: Vec<AppRule>,
    /// The apps they allowed in this session, by pid, with their bundle IDs.
    allowed: HashMap<i32, Option<String>>,
    /// The apps they refused, until the agent hears about it.
    refused: HashSet<i32>,
    /// The questions they haven't answered. The bar shows the first.
    asking: VecDeque<Wanted>,
}

impl Permissions {
    pub fn new(always: Vec<AppRule>) -> Self {
        Self {
            always,
            ..Self::default()
        }
    }

    pub fn may_use(&self, wanted: &Wanted) -> bool {
        self.allowed.contains_key(&wanted.pid)
            || self
                .always
                .iter()
                .any(|app| Some(&app.id) == wanted.id.as_ref())
    }

    /// Puts the question to the user, unless they answered it or it's already waiting.
    pub fn ask(&mut self, wanted: &Wanted) {
        let answered = self.may_use(wanted) || self.refused.contains(&wanted.pid);
        if !answered && !self.asking.contains(wanted) {
            self.asking.push_back(wanted.clone());
        }
    }

    /// The answer about an app `ask` was called for, or `None` until there is one. A no counts
    /// once, so the agent can ask again when the user brings it up.
    pub fn answer(&mut self, wanted: &Wanted) -> Option<bool> {
        if self.may_use(wanted) {
            return Some(true);
        }
        if self.asking.contains(wanted) {
            return None;
        }
        self.refused.remove(&wanted.pid);
        Some(false)
    }

    pub fn question(&self) -> Option<Question> {
        self.asking.front().map(|wanted| Question {
            pid: wanted.pid,
            app: wanted.name.clone(),
            can_save: wanted.id.as_deref().is_some_and(can_save),
        })
    }

    pub fn always_names(&self) -> Vec<String> {
        self.always.iter().map(|app| app.name.clone()).collect()
    }

    /// Takes the user's answer about the app `pid`. Does nothing when the bar asks about another
    /// one by now. Returns the app to save, when they always allow it.
    pub fn decide(&mut self, pid: i32, decision: Decision) -> Option<AppRule> {
        let Wanted { pid, name, id } = self.asking.pop_front_if(|asked| asked.pid == pid)?;
        log::info!("Collaborate may use {name}: {decision:?}");
        if decision == Decision::DontAllow {
            self.refused.insert(pid);
        } else {
            self.allowed.insert(pid, id.clone());
        }
        let id = id.filter(|id| decision == Decision::AlwaysAllow && can_save(id))?;
        Some(AppRule {
            id,
            name,
            access: AppAccess::Always,
        })
    }

    /// Asks again before the agent uses the app `id`.
    pub fn revoke(&mut self, id: &str) {
        self.always.retain(|app| app.id != id);
        self.allowed
            .retain(|_, allowed| allowed.as_deref() != Some(id));
    }

    /// Takes back every permission for the app `id`, and answers no to a question about it.
    pub fn block(&mut self, id: &str) {
        self.revoke(id);
        let (blocked, others) = std::mem::take(&mut self.asking)
            .into_iter()
            .partition::<VecDeque<_>, _>(|app| app.id.as_deref() == Some(id));
        self.asking = others;
        self.refused.extend(blocked.iter().map(|app| app.pid));
    }

    /// Drops the questions, when the session is over.
    pub fn stop_asking(&mut self) {
        self.asking.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(pid: i32, id: &str) -> Wanted {
        Wanted {
            pid,
            name: format!("App {pid}"),
            id: (!id.is_empty()).then(|| id.into()),
        }
    }

    fn asked(permissions: &mut Permissions, app: &Wanted) -> Option<bool> {
        permissions.ask(app);
        permissions.answer(app)
    }

    #[test]
    fn an_answer_counts_only_for_the_app_on_the_bar() {
        let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
        let mut permissions = Permissions::default();
        assert_eq!(asked(&mut permissions, &safari), None);
        assert_eq!(asked(&mut permissions, &notes), None);
        assert_eq!(permissions.question().map(|q| q.pid), Some(7));

        assert_eq!(permissions.decide(8, Decision::AlwaysAllow), None);
        assert!(!permissions.may_use(&notes));
        assert_eq!(permissions.decide(7, Decision::Allow), None);
        assert!(permissions.may_use(&safari));
        assert_eq!(
            permissions.question().map(|q| q.pid),
            Some(8),
            "next in line"
        );
        // A second click on the first question.
        assert_eq!(permissions.decide(7, Decision::Allow), None);
        assert!(!permissions.may_use(&notes));
    }

    #[test]
    fn a_no_between_two_calls_still_reaches_the_agent() {
        let safari = wanted(7, "com.apple.Safari");
        let mut permissions = Permissions::default();
        assert_eq!(asked(&mut permissions, &safari), None);
        permissions.decide(7, Decision::DontAllow);
        assert_eq!(asked(&mut permissions, &safari), Some(false));
        assert_eq!(asked(&mut permissions, &safari), None, "they brought it up");
    }

    #[test]
    fn a_saved_app_skips_the_question_until_it_is_removed() {
        let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
        let mut permissions = Permissions::new(vec![AppRule {
            id: "com.apple.Safari".into(),
            name: "Safari".into(),
            access: AppAccess::Always,
        }]);
        assert_eq!(permissions.always_names(), ["Safari"]);
        assert_eq!(asked(&mut permissions, &safari), Some(true));
        assert_eq!(asked(&mut permissions, &notes), None);
        let saved = permissions.decide(8, Decision::AlwaysAllow).unwrap();
        assert_eq!(saved.id, "com.apple.Notes");
        assert_eq!(saved.access, AppAccess::Always);

        // Removing one app leaves the other alone.
        permissions.revoke("com.apple.Safari");
        assert_eq!(asked(&mut permissions, &safari), None);
        assert_eq!(asked(&mut permissions, &notes), Some(true));
        permissions.revoke("com.apple.Notes");
        assert_eq!(asked(&mut permissions, &notes), None);
    }

    #[test]
    fn blocking_an_app_answers_its_question_and_takes_back_a_yes() {
        let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
        let mut permissions = Permissions::default();
        permissions.ask(&notes);
        permissions.decide(8, Decision::Allow);
        permissions.ask(&safari);
        permissions.block("com.apple.Notes");
        assert!(!permissions.may_use(&notes));
        assert_eq!(permissions.question().map(|q| q.pid), Some(7));
        permissions.block("com.apple.Safari");
        assert_eq!(permissions.question(), None);
        assert_eq!(permissions.answer(&safari), Some(false));
    }

    #[test]
    fn a_sensitive_app_cannot_be_saved() {
        for id in ["com.1password.1password", ""] {
            let app = wanted(9, id);
            let mut permissions = Permissions::default();
            permissions.ask(&app);
            assert!(!permissions.question().unwrap().can_save);
            assert_eq!(permissions.decide(9, Decision::AlwaysAllow), None);
            assert!(permissions.may_use(&app));
        }
    }
}
