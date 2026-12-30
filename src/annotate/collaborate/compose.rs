//! Joins what someone said with what they drew while saying it. Every time is in milliseconds
//! on the session's clock, `SharedCaptureTelemetry::elapsed_ms`.

use crate::annotate::model::WordTiming;

/// A mark drawn this long after the last word still belongs to it.
const TRAILING_MARK_MS: u64 = 400;
/// How long a mark waits for words before it goes to the agent alone.
const LONE_MARK_MS: u64 = 2_500;
/// People start a word a moment after the pen, so a word that begins this soon after the mark
/// still counts as the one it points at.
const WORD_LEAD_MS: u64 = 250;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Utterance {
    pub t0: u64,
    pub t1: u64,
    pub text: String,
    /// Timed from the start of the utterance.
    pub words: Vec<WordTiming>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeenMark {
    pub t0: u64,
    pub t1: u64,
    /// What it is and what it's on, like `circled the button "Apply" (#apply)`.
    pub description: String,
    pub png: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Said {
    pub t0: u64,
    /// The words, with `[1]` after the word each mark was drawn at. Empty for marks alone.
    pub text: String,
    pub marks: Vec<SeenMark>,
}

#[derive(Default)]
pub struct Composer {
    utterances: Vec<Utterance>,
    marks: Vec<SeenMark>,
}

/// What the microphone and the pen are doing now.
#[derive(Clone, Copy, Debug, Default)]
pub struct Now {
    pub ms: u64,
    /// Someone is speaking, or their last words are still being transcribed.
    pub hearing: bool,
    /// When the ink that isn't a finished mark yet began.
    pub drawing_since: Option<u64>,
}

impl Composer {
    pub fn heard(&mut self, utterance: Utterance) {
        self.utterances.push(utterance);
    }

    pub fn drew(&mut self, mark: SeenMark) {
        self.marks.push(mark);
    }

    /// Whether marks wait for words, or to go to the agent alone.
    pub fn has_marks(&self) -> bool {
        !self.marks.is_empty()
    }

    /// Takes the messages that are complete at `now`.
    pub fn take(&mut self, now: Now) -> Vec<Said> {
        let mut out = Vec::new();
        while let Some(utterance) = self.utterances.first() {
            let until = utterance.t1 + TRAILING_MARK_MS;
            if now.drawing_since.is_some_and(|since| since <= until) {
                return out;
            }
            let utterance = self.utterances.remove(0);
            let (marks, later) = std::mem::take(&mut self.marks)
                .into_iter()
                .partition(|mark| mark.t0 <= until);
            self.marks = later;
            out.push(join(&utterance, marks));
        }
        let idle = !now.hearing && now.drawing_since.is_none();
        let newest = self.marks.iter().map(|mark| mark.t1).max();
        if idle && newest.is_some_and(|t1| now.ms >= t1 + LONE_MARK_MS) {
            let marks = std::mem::take(&mut self.marks);
            out.push(Said {
                t0: marks.first().map_or(now.ms, |mark| mark.t0),
                text: String::new(),
                marks,
            });
        }
        out
    }
}

fn join(utterance: &Utterance, marks: Vec<SeenMark>) -> Said {
    Said {
        t0: utterance.t0,
        text: with_references(utterance, &marks),
        marks,
    }
}

fn with_references(utterance: &Utterance, marks: &[SeenMark]) -> String {
    let words = &utterance.words;
    if marks.is_empty() || words.is_empty() {
        let refs: String = (1..=marks.len()).map(|n| format!(" [{n}]")).collect();
        return format!("{}{refs}", utterance.text.trim());
    }
    let mut out = String::new();
    let mut push = |piece: &str| {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(piece);
    };
    let word_of = |mark: &SeenMark| {
        words
            .iter()
            .rposition(|word| utterance.t0 + word.t0 <= mark.t0 + WORD_LEAD_MS)
    };
    let refs_at = |at: Option<usize>| {
        marks
            .iter()
            .enumerate()
            .filter(move |(_, mark)| word_of(mark) == at)
            .map(|(i, _)| format!("[{}]", i + 1))
            .collect::<Vec<_>>()
    };
    for reference in refs_at(None) {
        push(&reference);
    }
    for (i, word) in words.iter().enumerate() {
        push(word.text.trim());
        for reference in refs_at(Some(i)) {
            push(&reference);
        }
    }
    out
}

/// Whether a transcript holds no words: empty, punctuation, or a model's note about sound that
/// isn't speech, like `[BLANK_AUDIO]` or `(music)`.
pub fn is_wordless(text: &str) -> bool {
    let mut depth = 0_i32;
    !text.chars().any(|c| {
        match c {
            '[' | '(' | '*' if depth == 0 => depth = 1,
            ']' | ')' | '*' => depth = 0,
            _ => return depth == 0 && c.is_alphanumeric(),
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(timed: &[(u64, &str)]) -> Vec<WordTiming> {
        timed
            .iter()
            .map(|&(t0, text)| WordTiming {
                t0,
                t1: t0 + 200,
                text: text.into(),
            })
            .collect()
    }

    fn move_it() -> Utterance {
        let words = words(&[
            (0, "Collapse"),
            (400, "this,"),
            (800, "move"),
            (1_000, "it"),
            (1_200, "here."),
        ]);
        Utterance {
            t0: 10_000,
            t1: 11_400,
            text: "Collapse this, move it here.".into(),
            words,
        }
    }

    fn mark(t0: u64, t1: u64) -> SeenMark {
        SeenMark {
            t0,
            t1,
            description: "circled".into(),
            png: None,
        }
    }

    fn at(ms: u64) -> Now {
        Now {
            ms,
            ..Now::default()
        }
    }

    #[test]
    fn marks_follow_the_words_they_were_drawn_at() {
        let mut composer = Composer::default();
        composer.drew(mark(10_350, 10_900));
        composer.drew(mark(11_300, 12_000));
        composer.heard(move_it());
        let said = composer.take(at(12_500));
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].text, "Collapse this, [1] move it here. [2]");
        assert_eq!(said[0].marks.len(), 2);
    }

    #[test]
    fn a_mark_drawn_before_speaking_leads_the_sentence() {
        let mut composer = Composer::default();
        composer.drew(mark(8_000, 8_600));
        composer.heard(move_it());
        assert_eq!(
            composer.take(at(12_500))[0].text,
            "[1] Collapse this, move it here."
        );
    }

    #[test]
    fn words_wait_for_the_arrow_being_drawn() {
        let mut composer = Composer::default();
        composer.heard(move_it());
        let drawing = Now {
            ms: 12_500,
            hearing: false,
            drawing_since: Some(11_500),
        };
        assert!(composer.take(drawing).is_empty());
        composer.drew(mark(11_500, 13_000));
        assert_eq!(
            composer.take(at(13_700))[0].text,
            "Collapse this, move it here. [1]"
        );
    }

    #[test]
    fn ink_begun_after_the_sentence_does_not_hold_it_up() {
        let mut composer = Composer::default();
        composer.heard(move_it());
        let said = composer.take(Now {
            ms: 12_500,
            hearing: false,
            drawing_since: Some(12_400),
        });
        assert_eq!(said[0].text, "Collapse this, move it here.");
        assert!(said[0].marks.is_empty());
    }

    #[test]
    fn a_mark_without_words_goes_alone_after_a_pause() {
        let mut composer = Composer::default();
        composer.drew(mark(1_000, 2_000));
        assert!(composer.take(at(4_000)).is_empty());
        let hearing = Now {
            ms: 9_000,
            hearing: true,
            drawing_since: None,
        };
        assert!(composer.take(hearing).is_empty(), "words may be coming");
        let said = composer.take(at(4_500));
        assert_eq!((said[0].text.as_str(), said[0].marks.len()), ("", 1));
        assert!(composer.take(at(60_000)).is_empty());
    }

    #[test]
    fn references_go_last_without_word_times() {
        let mut composer = Composer::default();
        composer.drew(mark(10_100, 10_300));
        composer.heard(Utterance {
            words: Vec::new(),
            ..move_it()
        });
        assert_eq!(
            composer.take(at(12_500))[0].text,
            "Collapse this, move it here. [1]"
        );
    }

    #[test]
    fn notes_about_sound_are_not_words() {
        for text in [
            "",
            " . ",
            "[BLANK_AUDIO]",
            "(upbeat music)",
            "*sighs*",
            "[music] ...",
        ] {
            assert!(is_wordless(text), "{text:?}");
        }
        for text in ["No.", "[music] go on", "Why (this)?"] {
            assert!(!is_wordless(text), "{text:?}");
        }
    }
}
