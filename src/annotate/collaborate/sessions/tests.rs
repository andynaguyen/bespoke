use super::*;
use crate::annotate::model::RgbaFrame;

fn mark(number: usize) -> SeenMark {
    SeenMark {
        number,
        description: format!("circled button {number}"),
        ..SeenMark::default()
    }
}

fn picture_of(size: u32, marks: &[usize]) -> Picture {
    let bytes = size as usize * size as usize * 4;
    Picture {
        frame: RgbaFrame::new(0, size, size, vec![200; bytes]),
        ring: None,
        pins: marks
            .iter()
            .map(|&mark| Pin {
                mark,
                at: [0.5, 0.5],
            })
            .collect(),
    }
}

fn recorder(folder: &Path) -> Recorder {
    let session = Session {
        version: VERSION,
        title: "Checkout".into(),
        agent: "Claude".into(),
        created_at_ms: 1_000,
        ..Session::default()
    };
    Recorder::new(folder, session)
}

fn caption(number: usize, text: &str) -> Event {
    Event::Caption {
        number,
        text: text.into(),
    }
}

fn replied(number: usize, text: &str, marks: &[SeenMark]) -> Event {
    Event::Replied {
        number,
        reply: Reply::new(text, marks, false),
    }
}

#[test]
fn marks_keep_one_number_through_the_session() {
    let marks = [mark(4), mark(5)];
    for (said, saved) in [
        ("Move this [1] to here. [2]", "Move this [4] to here. [5]"),
        ("[2] and [1]", "[5] and [4]"),
        ("Item [3] of [x] in [", "Item [3] of [x] in ["),
        ("No marks", "No marks"),
    ] {
        assert_eq!(with_session_numbers(said, &marks), saved);
    }
}

#[test]
fn a_session_reads_back_as_it_was_written() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    for event in [
        replied(0, "Hello", &[]),
        caption(1, "The total"),
        caption(2, "The discount"),
        replied(1, "Make it bigger", &[]),
        Event::Ended { duration_ms: 9_000 },
        replied(2, "Collapse this [1]", &[mark(1)]),
    ] {
        assert!(recorder.write(event).unwrap());
    }
    let sessions = list_in(tmp.path());
    assert_eq!(sessions, [recorder.saved]);
    let session = &sessions[0].session;
    assert_eq!((session.duration_ms, session.marks()), (9_000, 1));
    let replies: Vec<_> = session
        .steps
        .iter()
        .map(|step| (step.number, step.replies.len()))
        .collect();
    assert_eq!(replies, [(0, 1), (1, 1), (2, 1)]);
}

#[test]
fn a_session_without_a_caption_or_a_word_leaves_no_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    assert!(!recorder.write(Event::Ended { duration_ms: 10 }).unwrap());
    assert!(list_in(tmp.path()).is_empty());
}

#[test]
fn a_picture_replaces_the_last_one_only_when_it_has_its_marks() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    recorder.write(caption(1, "The total")).unwrap();
    for (size, marks, widths) in [
        (8, &[][..], &[8][..]),
        (16, &[1], &[16]),
        (24, &[], &[16]),
        (32, &[1, 2], &[32]),
        (40, &[3], &[32, 40]),
        (48, &[3, 4], &[32, 48]),
    ] {
        let picture = picture_of(size, marks);
        let event = Event::Pictured { number: 1, picture };
        recorder.write(event).unwrap();
        let shots = &recorder.saved.session.steps[0].shots;
        let shown: Vec<u32> = shots.iter().map(|shot| shot.width).collect();
        assert_eq!(shown, widths, "after marks {marks:?}");
        assert!(
            shots
                .iter()
                .all(|shot| recorder.saved.picture(shot).is_some())
        );
        let files = std::fs::read_dir(recorder.saved.dir.join(PICTURES)).unwrap();
        assert_eq!(files.count(), widths.len(), "replaced pictures are deleted");
    }
}

#[test]
fn a_failed_write_loses_nothing_said() {
    let tmp = tempfile::tempdir().unwrap();
    let sessions = tmp.path().join("sessions");
    std::fs::write(&sessions, "in the way").unwrap();
    let mut recorder = recorder(&sessions);
    assert!(recorder.write(caption(1, "The total")).is_err());
    assert!(recorder.write(Event::Ended { duration_ms: 9 }).is_err());
    std::fs::remove_file(&sessions).unwrap();
    assert!(recorder.write(replied(1, "Bigger", &[])).unwrap());
    let saved = list_in(&sessions);
    let session = &saved[0].session;
    assert_eq!(session.duration_ms, 9);
    assert_eq!(session.steps[0].caption, "The total");
}

#[test]
fn an_agent_gets_the_picture_of_a_mark_drawn_after_the_next_caption() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    let picture = picture_of(8, &[1]);
    for event in [
        caption(1, "The total"),
        caption(2, "The discount"),
        Event::Pictured { number: 2, picture },
        replied(1, "Collapse this [1]", &[mark(1)]),
    ] {
        recorder.write(event).unwrap();
    }
    let text = recorder.saved.for_agent();
    assert!(text.contains("Caption 1"), "{text}");
    assert!(text.contains("pictures/02-1.png"), "{text}");
}

#[test]
fn the_card_shows_what_they_drew_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    let thumbnail_width = |recorder: &Recorder| {
        let path = thumbnail::existing(&recorder.saved.dir).unwrap();
        image::image_dimensions(path).unwrap().0
    };
    for (number, size, marks, shown) in [
        (1, 8, &[][..], 8),
        (2, 16, &[1][..], 16),
        (3, 24, &[][..], 16),
    ] {
        recorder.write(caption(number, "")).unwrap();
        let picture = picture_of(size, marks);
        recorder.write(Event::Pictured { number, picture }).unwrap();
        assert_eq!(thumbnail_width(&recorder), shown, "after caption {number}");
    }
}

#[test]
fn an_agent_reads_what_was_said_and_where_the_marks_are() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    recorder.write(caption(1, "The total")).unwrap();
    recorder.write(caption(2, "The discount")).unwrap();
    recorder
        .write(replied(2, "Collapse this [1]", &[mark(1)]))
        .unwrap();
    recorder
        .write(Event::Pictured {
            number: 2,
            picture: picture_of(8, &[1]),
        })
        .unwrap();
    let text = recorder.saved.for_agent();
    let picture = recorder.saved.dir.join("pictures/02-1.png");
    assert_eq!(
        text,
        format!(
            "Bespoke Collaborate session \"Checkout\" with Claude. What I said on each caption \
             you showed:\n\nCaption 2, \"The discount\":\n\"Collapse this [1]\"\n[1] I circled \
             button 1.\nMy marks in red: {}\n",
            picture.display()
        )
    );
}

#[test]
fn a_broken_session_does_not_hide_the_others() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    recorder.write(caption(1, "The total")).unwrap();
    let broken = tmp.path().join("broken.session");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join(MANIFEST), "{").unwrap();
    assert_eq!(list_in(tmp.path()).len(), 1);
}
