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
fn the_picture_they_drew_on_replaces_the_agents_and_stays() {
    let tmp = tempfile::tempdir().unwrap();
    let mut recorder = recorder(tmp.path());
    let pictured = |size, marks: &[usize]| Event::Pictured {
        number: 1,
        picture: picture_of(size, marks),
    };
    recorder.write(caption(1, "The total")).unwrap();
    for (event, width) in [
        (pictured(8, &[]), 8),
        (pictured(16, &[1]), 16),
        (pictured(24, &[]), 16),
        (pictured(32, &[1, 2]), 32),
    ] {
        recorder.write(event).unwrap();
        let shot = recorder.saved.session.steps[0].shot.clone().unwrap();
        assert_eq!(shot.width, width);
        assert!(recorder.saved.picture(&shot).is_some());
    }
    let pictures = std::fs::read_dir(recorder.saved.dir.join(PICTURES)).unwrap();
    assert_eq!(pictures.count(), 1, "replaced pictures are deleted");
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
