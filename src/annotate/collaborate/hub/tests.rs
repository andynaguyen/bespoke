use super::super::compose::Utterance;
use super::super::permissions::tests::wanted;
use super::*;

fn live() -> (Hub, u64) {
    let hub = Hub::new();
    assert_eq!(
        hub.invite("Discounts", "Claude", None, Vec::new()),
        Ok(Some(1))
    );
    let session = hub.begin(Instant::now(), false, |_| None).unwrap();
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
        Ok(Some(1))
    );
    assert_eq!(
        hub.invite("Discounts", "Claude", None, Vec::new()),
        Ok(None)
    );
    assert!(hub.invite("Billing", "Codex", None, Vec::new()).is_err());
    assert_eq!(hub.finish(Ending::Declined), Some(Phase::Invited));
    assert_eq!(hub.finish(Ending::User), None);
    assert!(hub.begin(Instant::now(), false, |_| None).is_none());
    assert_eq!(
        hub.invite("Billing", "Codex", None, Vec::new()),
        Ok(Some(2))
    );
}

#[tokio::test]
async fn words_reach_a_waiting_agent_with_the_caption_they_answer() {
    let (hub, session) = live();
    assert_eq!(
        hub.caption(
            session,
            "The discount field",
            None,
            Highlight::default(),
            None
        ),
        Some(1)
    );
    let (messages, ()) = tokio::join!(
        hub.next_messages(session, soon(5_000), soon(6_000)),
        async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(hub.snapshot().agent_listens);
            say(&hub, session, "Why is it red?");
        }
    );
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
    hub.caption(session, "First", None, Highlight::default(), None);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let t0 = hub.lock().ms();
    hub.hear(session, Heard::Began);
    tokio::time::sleep(Duration::from_millis(5)).await;
    hub.caption(session, "Second", None, Highlight::default(), None);
    hub.hear(
        session,
        Heard::Said(Utterance {
            t0,
            t1: t0 + 3,
            text: "Wait, go back.".into(),
            words: Vec::new(),
        }),
    );
    let messages = hub.next_messages(session, soon(100), soon(100)).await;
    assert_eq!(messages[0].during, Some((1, "First".to_owned())));
}

#[tokio::test]
async fn an_agent_waits_out_a_sentence_past_its_deadline() {
    let (hub, session) = live();
    hub.hear(session, Heard::Began);
    let (messages, ()) = tokio::join!(hub.next_messages(session, soon(10), soon(5_000)), async {
        tokio::time::sleep(Duration::from_millis(60)).await;
        say(&hub, session, "Make it blue.");
        hub.hear(session, Heard::Nothing);
    });
    assert_eq!(messages.len(), 1);
    let started = Instant::now();
    assert!(
        hub.next_messages(session, soon(30), soon(5_000))
            .await
            .is_empty(),
        "a quiet user"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn ending_wakes_the_agent_and_keeps_unread_messages() {
    let (hub, session) = live();
    say(&hub, session, "Ship it.");
    hub.finish(Ending::User);
    let messages = hub.next_messages(session, soon(5_000), soon(5_000)).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(hub.lock().ending, Some(Ending::User));
    say(&hub, session, "Too late.");
    assert!(hub.lock().messages.is_empty());
}

#[test]
fn an_older_caption_cannot_be_moved() {
    let (hub, session) = live();
    hub.caption(session, "First", None, Highlight::default(), None);
    hub.caption(session, "Second", None, Highlight::default(), None);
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
    assert_eq!(hub.answer(1, soon(10)).await, Phase::Invited);
    let (phase, _) = tokio::join!(hub.answer(1, soon(5_000)), async {
        hub.begin(Instant::now(), false, |_| None)
    });
    assert_eq!(phase, Phase::Live);
}

#[tokio::test]
async fn an_app_needs_a_yes_each_session() {
    let (hub, session) = live();
    let (safari, notes) = (wanted(7, "com.apple.Safari"), wanted(8, "com.apple.Notes"));
    let now = Instant::now;
    assert_eq!(hub.permit(session, &safari, now()).await, Permit::Waiting);
    let question = hub.snapshot().asking.unwrap();
    assert_eq!(
        (question.app.as_str(), question.can_always_allow),
        ("App 7", true)
    );
    assert_eq!(hub.decide(7, Decision::Allow), None);
    assert_eq!(hub.snapshot().asking, None);
    assert_eq!(hub.permit(session, &safari, now()).await, Permit::Allowed);

    assert_eq!(hub.permit(session, &notes, now()).await, Permit::Waiting);
    let later = now() + Duration::from_secs(5);
    let (answer, _) = tokio::join!(hub.permit(session, &notes, later), async {
        hub.decide(8, Decision::DontAllow)
    });
    assert_eq!(answer, Permit::Refused);

    hub.finish(Ending::User);
    assert_eq!(hub.permit(session, &safari, now()).await, Permit::Over);
    assert_eq!(hub.invite("Again", "Claude", None, Vec::new()), Ok(Some(2)));
    let next = hub.begin(now(), false, |_| None).unwrap();
    assert_eq!(hub.permit(next, &safari, now()).await, Permit::Waiting);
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
    let act = || hub.interruption(session, Instant::now());
    assert_eq!(act().await, Interruption::None);
    say(&hub, session, "We're done with this");
    assert!(matches!(act().await, Interruption::Said(said) if said.len() == 1));
    assert_eq!(act().await, Interruption::Unanswered);
    assert_eq!(act().await, Interruption::Unanswered);
    wait(&hub, session).await;
    wait(&hub, session).await;
    assert_eq!(act().await, Interruption::Unanswered, "listening isn't one");
    hub.caption(session, "Okay.", None, Highlight::default(), None);
    assert_eq!(act().await, Interruption::None);
}

const ASKED: Duration = Duration::from_millis(400);
const SHORT: Duration = Duration::from_millis(40);

async fn wait(hub: &Hub, session: u64) -> (Listened, Duration) {
    let began = Instant::now();
    let asked = began + ASKED;
    let listened = hub
        .next_messages_or_stop_early(session, asked, asked, SHORT)
        .await;
    (listened, began.elapsed())
}

#[tokio::test]
async fn one_wait_is_short_while_the_agent_owes_a_reply() {
    let (hub, session) = live();
    say(&hub, session, "I want to see quantity.");
    hub.next_messages(session, soon(10), soon(10)).await;
    let (listened, took) = wait(&hub, session).await;
    assert!(listened.cut_short && listened.messages.is_empty());
    assert!((SHORT..ASKED).contains(&took), "{took:?}");
    let (listened, took) = wait(&hub, session).await;
    assert!(
        !listened.cut_short && took >= ASKED,
        "a second one: {took:?}"
    );
}

#[tokio::test]
async fn a_wait_already_running_is_cut_short_by_another_calls_delivery() {
    let (hub, session) = live();
    let ((listened, took), ()) = tokio::join!(wait(&hub, session), async {
        say(&hub, session, "I want to see quantity.");
        assert_eq!(hub.next_messages(session, soon(0), soon(10)).await.len(), 1);
    });
    assert!(listened.cut_short && listened.messages.is_empty());
    assert!(took < ASKED, "{took:?}");
}

#[tokio::test]
async fn a_caption_gives_a_short_wait_its_full_time_back() {
    let (hub, session) = live();
    say(&hub, session, "I want to see quantity.");
    hub.next_messages(session, soon(10), soon(10)).await;
    let ((listened, took), ()) = tokio::join!(wait(&hub, session), async {
        hub.caption(session, "Adding it now.", None, Highlight::default(), None);
    });
    assert!(!listened.cut_short && took >= ASKED, "{took:?}");
}

#[tokio::test]
async fn a_short_wait_hears_out_a_sentence() {
    let (hub, session) = live();
    say(&hub, session, "Can you make it say");
    hub.next_messages(session, soon(10), soon(10)).await;
    let (listened, ()) = tokio::join!(
        hub.next_messages_or_stop_early(session, soon(400), soon(5_000), SHORT),
        async {
            hub.hear(session, Heard::Began);
            tokio::time::sleep(SHORT * 2).await;
            let text = "update note?".into();
            hub.hear(session, Heard::Ended);
            hub.hear(
                session,
                Heard::Said(Utterance {
                    text,
                    ..Utterance::default()
                }),
            );
        }
    );
    assert_eq!(listened.messages[0].said.text, "update note?");
}

#[tokio::test]
async fn words_delivered_by_a_caption_stop_queued_actions_too() {
    let (hub, session) = live();
    let safari = wanted(7, "com.apple.Safari");
    hub.permit(session, &safari, Instant::now()).await;
    hub.decide(7, Decision::Allow);
    let objection = || hub.objection(session, &safari, Use::Act);
    assert_eq!(objection(), None);

    hub.caption(
        session,
        "I'll press Pay now",
        None,
        Highlight::default(),
        None,
    );
    hub.hear(session, Heard::Began);
    assert_eq!(objection(), Some(Objection::UserFirst), "mid-sentence");
    assert_eq!(
        hub.objection(session, &safari, Use::Read),
        None,
        "reading is fine"
    );
    hub.hear(session, Heard::Nothing);
    say(&hub, session, "No, stop.");
    assert_eq!(objection(), Some(Objection::UserFirst), "unread");
    assert_eq!(
        hub.next_messages(session, soon(10), soon(10)).await.len(),
        1
    );
    assert_eq!(
        objection(),
        Some(Objection::UserFirst),
        "read, not answered"
    );
    hub.caption(session, "Okay, I won't.", None, Highlight::default(), None);
    assert_eq!(objection(), None);

    hub.revoke("com.apple.Safari");
    assert_eq!(objection(), Some(Objection::NotAllowed));
    hub.finish(Ending::User);
    assert_eq!(objection(), Some(Objection::Over));
}

#[tokio::test]
async fn a_mark_without_words_stops_an_action() {
    let (hub, session) = live();
    let now = hub.lock().ms();
    let mark = SeenMark {
        t0: now,
        t1: now,
        ..SeenMark::default()
    };
    hub.drew(session, vec![mark], None);
    let act = hub.interruption(session, soon(10)).await;
    assert_eq!(act, Interruption::Busy);
    hub.finish(Ending::User);
    let last = hub.next_messages(session, soon(10), soon(10)).await;
    assert_eq!(last.len(), 1, "ending doesn't lose it");
}

#[tokio::test]
async fn talking_past_the_deadline_still_stops_an_action() {
    let (hub, session) = live();
    hub.hear(session, Heard::Began);
    let act = hub.interruption(session, soon(10)).await;
    assert_eq!(act, Interruption::Busy);
}

#[tokio::test]
async fn a_sentence_begun_before_the_end_still_arrives() {
    let (hub, session) = live();
    let t0 = hub.lock().ms();
    hub.hear(session, Heard::Began);
    hub.finish(Ending::User);
    let (messages, ()) = tokio::join!(
        hub.next_messages(session, Instant::now(), soon(5_000)),
        async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let text = "But make the button blue.".into();
            let said = Utterance {
                t0,
                text,
                ..Utterance::default()
            };
            hub.hear(session, Heard::Said(said));
        }
    );
    assert_eq!(messages[0].said.text, "But make the button blue.");
}

#[tokio::test]
async fn words_that_could_not_be_transcribed_are_not_silence() {
    let (hub, session) = live();
    hub.hear(session, Heard::Began);
    let why = "no model".to_owned();
    hub.hear(session, Heard::Lost { t0: 0, why });
    let messages = hub.next_messages(session, soon(10), soon(10)).await;
    assert_eq!(messages[0].lost.as_deref(), Some("no model"));
}

#[tokio::test]
async fn an_old_call_cannot_touch_the_next_session() {
    let (hub, old) = live();
    hub.finish(Ending::User);
    hub.invite("Again", "Claude", None, Vec::new()).unwrap();
    let session = hub.begin(Instant::now(), false, |_| None).unwrap();
    say(&hub, session, "Hello.");
    assert_eq!(
        hub.caption(old, "Stale", None, Highlight::default(), None),
        None
    );
    assert!(hub.next_messages(old, soon(10), soon(10)).await.is_empty());
    assert_eq!(hub.snapshot().unread, 1);
}

#[test]
fn making_way_for_a_recording_never_ends_a_live_session() {
    let hub = Hub::new();
    hub.invite("Discounts", "Claude", None, Vec::new()).unwrap();
    assert!(hub.withdraw());
    assert_eq!(hub.lock().phase, Phase::Idle);
    let (hub, session) = live();
    assert!(!hub.withdraw());
    assert!(hub.lock().is_live(session));
}

#[test]
fn the_cursor_shows_only_during_its_session() {
    let (hub, session) = live();
    hub.clicked(session);
    assert_eq!(hub.snapshot().cursor, None, "nothing to click with yet");
    hub.point(session, [40., 60.]);
    hub.clicked(session);
    hub.point(session, [400., 600.]);
    let cursor = hub.snapshot().cursor.unwrap();
    assert_eq!(cursor.at, [400., 600.]);
    assert_eq!(
        cursor.clicked.map(|(at, _)| at),
        Some([40., 60.]),
        "a click stays where it was"
    );
    hub.finish(Ending::User);
    assert_eq!(hub.snapshot().cursor, None);
}

fn recorded() -> (Hub, u64, flume::Receiver<sessions::Event>) {
    let hub = Hub::new();
    hub.invite("Discounts", "Claude", None, Vec::new()).unwrap();
    let (log, events) = Log::for_test();
    let session = hub.begin(Instant::now(), false, |_| Some(log)).unwrap();
    (hub, session, events)
}

fn replies(events: &flume::Receiver<sessions::Event>) -> Vec<(usize, String, Vec<usize>)> {
    let replied = |event| match event {
        sessions::Event::Replied { number, reply } => Some((
            number,
            reply.text,
            reply.marks.iter().map(|mark| mark.number).collect(),
        )),
        _ => None,
    };
    events.drain().filter_map(replied).collect()
}

fn mark(number: usize, at: u64) -> SeenMark {
    SeenMark {
        number,
        t0: at,
        t1: at,
        ..SeenMark::default()
    }
}

fn said(t0: u64, text: &str) -> Heard {
    Heard::Said(Utterance {
        t0,
        t1: t0,
        text: text.into(),
        words: Vec::new(),
    })
}

#[test]
fn a_sentence_and_its_mark_are_saved_on_the_caption_it_began_on() {
    let (hub, session, events) = recorded();
    hub.caption(session, "The total", None, Highlight::default(), None)
        .unwrap();
    let began = hub.lock().ms();
    hub.hear(session, Heard::Began);
    std::thread::sleep(Duration::from_millis(5));
    hub.caption(session, "The discount", None, Highlight::default(), None)
        .unwrap();
    hub.drew(session, vec![mark(1, began)], None);
    hub.hear(session, Heard::Ended);
    hub.hear(session, said(began, "Make it bigger"));
    assert_eq!(
        replies(&events),
        [(1, "Make it bigger [1]".into(), vec![1])]
    );
}

#[test]
fn only_the_caption_on_screen_still_points_at_something() {
    let (hub, session, _events) = recorded();
    let show = |text| {
        let element = Some([10., 10., 80., 20.]);
        hub.caption(session, text, None, Highlight::default(), element)
            .unwrap();
    };
    show("The total");
    assert!(hub.still_pointed_at(session, 1).is_some());
    show("The discount");
    assert!(hub.still_pointed_at(session, 1).is_none());
    assert!(hub.still_pointed_at(session, 2).is_some());
}

#[test]
fn ink_still_down_at_the_end_joins_the_last_words() {
    let (hub, session, events) = recorded();
    let (left, ink_at_end) = mpsc::channel();
    hub.on_end_send_ink(session, left);
    hub.hear(session, Heard::Began);
    hub.watch(session, Some(0));
    hub.finish(Ending::User);
    hub.hear(session, said(0, "Collapse this"));
    assert!(replies(&events).is_empty(), "the ink isn't read yet");
    hub.send_ink_at_end(Vec::new());
    assert!(ink_at_end.try_recv().is_ok());
    hub.drew(session, vec![mark(4, 0)], None);
    assert_eq!(replies(&events), [(0, "Collapse this [4]".into(), vec![4])]);
}

#[test]
fn last_words_are_saved_after_the_next_invitation() {
    let (hub, session, events) = recorded();
    hub.hear(session, Heard::Began);
    hub.finish(Ending::User);
    hub.invite("Again", "Claude", None, Vec::new()).unwrap();
    hub.hear(session, said(0, "One more thing"));
    assert_eq!(replies(&events), [(0, "One more thing".into(), vec![])]);
    assert!(
        hub.lock().messages.is_empty(),
        "the next session starts empty"
    );
}

#[test]
fn a_sentence_that_was_not_transcribed_is_saved_as_one() {
    let (hub, session, events) = recorded();
    hub.hear(session, Heard::Began);
    hub.hear(
        session,
        Heard::Lost {
            t0: 0,
            why: "No model".into(),
        },
    );
    let lost = events.drain().any(
        |event| matches!(event, sessions::Event::Replied { reply, .. } if reply.untranscribed),
    );
    assert!(lost);
}

#[test]
fn the_mute_shortcut_only_works_in_a_live_session() {
    let hub = Hub::new();
    hub.toggle_mute();
    assert!(!hub.snapshot().muted);
    hub.invite("Discounts", "Claude", None, Vec::new()).unwrap();
    hub.toggle_mute();
    assert!(!hub.snapshot().muted, "an invitation hears nothing yet");
    hub.begin(Instant::now(), true, |_| None).unwrap();
    assert!(hub.snapshot().muted, "the session starts muted");
    hub.toggle_mute();
    assert!(!hub.snapshot().muted);
}
