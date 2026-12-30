//! Listens for a whole session: cuts the microphone's audio into sentences at pauses and
//! transcribes each one, with a rough transcript every 0.6 seconds while someone speaks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::compose::{Utterance, is_wordless};
use crate::annotate::audio::OpenMicrophone;
use crate::annotate::capture::annotate_log;
use crate::annotate::model::TranscriptData;
use crate::annotate::transcribe;
use crate::app_handle::AppHandle;
use crate::audio_toolkit::vad::{SmoothedVad, frames_for_duration_ms};
use crate::audio_toolkit::{EarshotVad, VoiceActivityDetector};
use crate::managers::audio::AudioRecordingManager;

const SAMPLES_PER_MS: usize = 16;
const VAD_THRESHOLD: f32 = 0.5;
const ONSET_MS: u64 = 60;
const PREFILL_MS: u64 = 450;
/// The pause that ends a sentence.
const PAUSE_MS: u64 = 750;
/// The pause after which the rough transcript covers every word so far. Unless the speaker goes
/// on, it becomes the sentence's transcript, so the agent doesn't wait for another one.
const LULL_MS: usize = 220;
/// Audio kept after the last word.
const TAIL_MS: usize = 300;
const MIN_VOICED_MS: usize = 160;
const MAX_SENTENCE: usize = transcribe::MAX_CHUNK_SECS * 1_000 * SAMPLES_PER_MS;
const PARTIAL_EVERY: Duration = Duration::from_millis(600);
const POLL: Duration = Duration::from_millis(50);
const FORGET_AFTER: Duration = Duration::from_secs(60);
/// How long to wait before trying a microphone that wouldn't open again.
const REOPEN_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq)]
pub enum Heard {
    /// Someone started a sentence.
    Began,
    /// The sentence so far.
    Partial(String),
    /// The sentence ended. `Said`, `Nothing` or `Lost` follows.
    Ended,
    Said(Utterance),
    /// The sentence held no words.
    Nothing,
    /// The sentence that began at `t0` couldn't be transcribed.
    Lost {
        t0: u64,
        why: String,
    },
    /// The microphone opened.
    Ready,
    Failed(String),
}

pub enum Source {
    Microphone,
    /// 16 kHz samples from the test driver.
    #[cfg(debug_assertions)]
    Script(mpsc::Receiver<Vec<f32>>),
}

/// The open ears of one session. Dropping it closes the microphone.
pub struct Ears {
    muted: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
}

impl Drop for Ears {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

impl Ears {
    /// Starts listening. Times count from `clock`. `hear` runs on the listening threads.
    pub fn open(
        source: Source,
        clock: Instant,
        hear: impl Fn(Heard) + Send + Sync + 'static,
    ) -> Result<Self> {
        let ears = Self {
            muted: Arc::default(),
            stopped: Arc::default(),
        };
        let hear: Arc<dyn Fn(Heard) + Send + Sync> = Arc::new(hear);
        let (jobs, queue) = mpsc::channel();
        let answer = Arc::clone(&hear);
        std::thread::Builder::new()
            .name("collaborate-transcribe".into())
            .spawn(move || {
                let _model = transcribe::hold_model();
                transcribe_all(&queue, clock, |event| answer(event), transcribe::sentence);
            })?;
        let (muted, stopped) = (Arc::clone(&ears.muted), Arc::clone(&ears.stopped));
        std::thread::Builder::new()
            .name("collaborate-ears".into())
            .spawn(move || {
                let listener = Listener {
                    muted,
                    stopped,
                    clock,
                    jobs,
                    hear: Arc::clone(&hear),
                };
                if let Err(error) = listener.run(source) {
                    annotate_log(format!("Collaborate stopped listening: {error:#}"));
                    hear(Heard::Failed(format!("{error:#}")));
                }
            })?;
        Ok(ears)
    }

    /// Closes the microphone while `muted`, so the system's indicator turns off.
    pub fn mute(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }
}

struct Listener {
    muted: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    clock: Instant,
    jobs: mpsc::Sender<Job>,
    hear: Arc<dyn Fn(Heard) + Send + Sync>,
}

impl Listener {
    /// Listens until it's stopped, then ends the sentence someone was in.
    fn run(&self, source: Source) -> Result<()> {
        let mut segmenter = Segmenter::new(detector()?);
        let result = self.listen(&mut segmenter, source);
        if let Some(Cut::Ended(sentence)) = segmenter.cut_off() {
            (self.hear)(Heard::Ended);
            self.submit(sentence, true);
        }
        result
    }

    fn listen(&self, segmenter: &mut Segmenter, source: Source) -> Result<()> {
        let mut microphone: Option<OpenMicrophone> = None;
        let mut opened = Instant::now();
        let mut reopen_at = Instant::now();
        let (sender, from_microphone) = mpsc::channel();
        let (samples, scripted) = match source {
            Source::Microphone => (from_microphone, false),
            #[cfg(debug_assertions)]
            Source::Script(samples) => (samples, true),
        };
        if scripted {
            (self.hear)(Heard::Ready);
        }
        let mut partial_at = Instant::now();
        let mut lull_sent = false;
        while !self.stopped.load(Ordering::Acquire) {
            let deaf = self.muted.load(Ordering::Acquire) || dictating();
            if deaf || microphone.as_ref().is_some_and(OpenMicrophone::lost) {
                microphone = None;
            }
            if !scripted && !deaf && microphone.is_none() && Instant::now() >= reopen_at {
                let sender = sender.clone();
                let open = OpenMicrophone::open(move |heard: &[f32]| {
                    let _ = sender.send(heard.to_vec());
                });
                match open {
                    Ok(open) => {
                        opened = Instant::now();
                        (self.hear)(Heard::Ready);
                        microphone = Some(open);
                    }
                    Err(error) => {
                        reopen_at = Instant::now() + REOPEN_AFTER;
                        (self.hear)(Heard::Failed(format!("{error:#}")));
                    }
                }
            }
            let heard = match samples.recv_timeout(POLL) {
                Ok(heard) if !deaf => heard,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => Vec::new(),
            };
            let cuts = if deaf {
                segmenter.cut_off().into_iter().collect()
            } else {
                segmenter.push(&heard)?
            };
            for cut in cuts {
                match cut {
                    Cut::Began => {
                        partial_at = Instant::now();
                        lull_sent = false;
                        (self.hear)(Heard::Began);
                    }
                    Cut::Ended(sentence) => {
                        (self.hear)(Heard::Ended);
                        self.submit(sentence, true);
                    }
                }
            }
            let Some(sentence) = segmenter.current() else {
                if let Some(open) = &microphone
                    && opened.elapsed() >= FORGET_AFTER
                {
                    opened = Instant::now();
                    if let Err(error) = open.forget() {
                        annotate_log(format!("Collaborate reopens the microphone: {error:#}"));
                        microphone = None;
                    }
                }
                continue;
            };
            let lull = sentence.silence_ms() >= LULL_MS;
            let due = if lull {
                !lull_sent
            } else {
                partial_at.elapsed() >= PARTIAL_EVERY
            };
            if due && sentence.voiced_ms() >= MIN_VOICED_MS {
                partial_at = Instant::now();
                self.submit(sentence.clone(), false);
            }
            lull_sent = lull;
        }
        Ok(())
    }

    fn submit(&self, sentence: Sentence, last: bool) {
        let ended = sentence.samples.len() / SAMPLES_PER_MS;
        let now = self.clock.elapsed().as_millis() as u64;
        let _ = self.jobs.send(Job {
            t0: now.saturating_sub(ended as u64),
            sentence,
            last,
        });
    }
}

/// Dictation has the microphone, and what's said into it isn't meant for the agent.
fn dictating() -> bool {
    AppHandle::try_global()
        .and_then(|app| app.try_state::<Arc<AudioRecordingManager>>())
        .is_some_and(|manager| manager.is_recording())
}

fn detector() -> Result<Box<dyn VoiceActivityDetector>> {
    let vad = EarshotVad::new(VAD_THRESHOLD)?;
    let frame = vad.frame_samples();
    Ok(Box::new(SmoothedVad::new(
        Box::new(vad),
        frames_for_duration_ms(PREFILL_MS, frame),
        frames_for_duration_ms(PAUSE_MS, frame),
        frames_for_duration_ms(ONSET_MS, frame),
    )))
}

#[derive(Clone, Default)]
struct Sentence {
    id: u64,
    samples: Vec<f32>,
    /// Where the last voiced frame ends.
    voiced_end: usize,
    voiced: usize,
}

impl Sentence {
    fn silence_ms(&self) -> usize {
        (self.samples.len() - self.voiced_end) / SAMPLES_PER_MS
    }

    fn voiced_ms(&self) -> usize {
        self.voiced / SAMPLES_PER_MS
    }
}

enum Cut {
    Began,
    Ended(Sentence),
}

struct Segmenter {
    vad: Box<dyn VoiceActivityDetector>,
    waiting: Vec<f32>,
    sentence: Option<Sentence>,
    next_id: u64,
}

impl Segmenter {
    fn new(vad: Box<dyn VoiceActivityDetector>) -> Self {
        Self {
            vad,
            waiting: Vec::new(),
            sentence: None,
            next_id: 0,
        }
    }

    fn current(&self) -> Option<&Sentence> {
        self.sentence.as_ref()
    }

    fn push(&mut self, samples: &[f32]) -> Result<Vec<Cut>> {
        self.waiting.extend_from_slice(samples);
        let size = self.vad.frame_samples();
        let mut cuts = Vec::new();
        let whole = self.waiting.len() / size * size;
        let frames: Vec<f32> = self.waiting.drain(..whole).collect();
        for frame in frames.chunks_exact(size) {
            let speech = match self.vad.push_frame(frame)? {
                crate::audio_toolkit::vad::VadFrame::Speech(samples) => Some(samples.to_vec()),
                crate::audio_toolkit::vad::VadFrame::Noise => None,
            };
            let voiced = self.vad.last_frame_voiced().unwrap_or(speech.is_some());
            let Some(speech) = speech else {
                cuts.extend(self.sentence.take().map(Cut::Ended));
                continue;
            };
            if self
                .sentence
                .as_ref()
                .is_some_and(|sentence| sentence.samples.len() + speech.len() > MAX_SENTENCE)
            {
                cuts.extend(self.sentence.take().map(Cut::Ended));
            }
            if self.sentence.is_none() {
                self.next_id += 1;
                cuts.push(Cut::Began);
            }
            let id = self.next_id;
            let sentence = self.sentence.get_or_insert_with(|| Sentence {
                id,
                ..Sentence::default()
            });
            sentence.samples.extend(speech);
            if voiced {
                sentence.voiced += size;
                sentence.voiced_end = sentence.samples.len();
            }
        }
        Ok(cuts)
    }

    /// Ends the sentence now, as when the microphone is muted halfway through it.
    fn cut_off(&mut self) -> Option<Cut> {
        self.waiting.clear();
        self.vad.reset();
        self.sentence.take().map(Cut::Ended)
    }
}

struct Job {
    t0: u64,
    sentence: Sentence,
    last: bool,
}

/// Transcribes jobs in order until their sender is gone. A rough transcript with a newer job
/// behind it is skipped, and one that already covers every word serves as the last one.
fn transcribe_all(
    jobs: &mpsc::Receiver<Job>,
    clock: Instant,
    hear: impl Fn(Heard),
    transcribe: impl Fn(&[f32]) -> Result<TranscriptData>,
) {
    let mut waiting = std::collections::VecDeque::new();
    let mut rough: Option<(u64, usize, TranscriptData)> = None;
    loop {
        if waiting.is_empty() {
            match jobs.recv() {
                Ok(job) => waiting.push_back(job),
                Err(_) => return,
            }
        }
        waiting.extend(jobs.try_iter());
        let Some(Job { t0, sentence, last }) = waiting.pop_front() else {
            continue;
        };
        if !last && !waiting.is_empty() {
            continue;
        }
        if last && sentence.voiced_ms() < MIN_VOICED_MS {
            hear(Heard::Nothing);
            continue;
        }
        let kept = rough
            .take()
            .filter(|(id, covers, _)| *id == sentence.id && *covers >= sentence.voiced_end)
            .map(|(_, covers, transcript)| (covers, transcript));
        let started = clock.elapsed();
        let (covers, transcript) = match kept {
            Some(kept) => kept,
            None => {
                let end =
                    (sentence.voiced_end + TAIL_MS * SAMPLES_PER_MS).min(sentence.samples.len());
                match transcribe(&sentence.samples[..end]) {
                    Ok(transcript) => (end, transcript),
                    Err(error) => {
                        annotate_log(format!("Collaborate couldn't transcribe: {error:#}"));
                        if last {
                            let why = format!("{error:#}");
                            hear(Heard::Lost { t0, why });
                        }
                        continue;
                    }
                }
            }
        };
        let text = transcript.text.trim().to_owned();
        if !last {
            if !is_wordless(&text) {
                hear(Heard::Partial(text));
            }
            rough = Some((sentence.id, covers, transcript));
            continue;
        }
        if is_wordless(&text) {
            hear(match transcript.missing {
                Some(missing) => Heard::Lost {
                    t0,
                    why: missing.reason,
                },
                None => Heard::Nothing,
            });
            continue;
        }
        let t1 = t0 + (sentence.voiced_end / SAMPLES_PER_MS) as u64;
        log::info!(
            "Collaborate heard {} characters, {} ms after the last word ({} ms transcribing)",
            text.len(),
            (clock.elapsed().as_millis() as u64).saturating_sub(t1),
            (clock.elapsed() - started).as_millis()
        );
        hear(Heard::Said(Utterance {
            t0,
            t1,
            text,
            words: transcript.words,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_toolkit::vad::VadFrame;
    use std::cell::RefCell;

    /// Hears a frame as speech when its first sample isn't 0.
    struct Loud;

    impl VoiceActivityDetector for Loud {
        fn push_frame<'a>(&'a mut self, frame: &'a [f32]) -> Result<VadFrame<'a>> {
            Ok(if frame[0] == 0.0 {
                VadFrame::Noise
            } else {
                VadFrame::Speech(frame)
            })
        }

        fn frame_samples(&self) -> usize {
            256
        }
    }

    fn segmenter() -> Segmenter {
        Segmenter::new(Box::new(SmoothedVad::new(Box::new(Loud), 2, 10, 2)))
    }

    fn frames(count: usize, level: f32) -> Vec<f32> {
        vec![level; 256 * count]
    }

    #[test]
    fn a_pause_ends_a_sentence() {
        let mut segmenter = segmenter();
        let mut audio = frames(5, 0.0);
        audio.extend(frames(20, 0.5));
        audio.extend(frames(20, 0.0));
        let mut ended = Vec::new();
        let mut began = 0;
        for piece in audio.chunks(480) {
            for cut in segmenter.push(piece).unwrap() {
                match cut {
                    Cut::Began => began += 1,
                    Cut::Ended(sentence) => ended.push(sentence),
                }
            }
        }
        assert_eq!((began, ended.len()), (1, 1));
        let sentence = &ended[0];
        // One frame of prefill, the 20 voiced ones, and the 10 of the pause.
        assert_eq!(sentence.samples.len(), 31 * 256);
        assert_eq!(sentence.voiced_end, 21 * 256);
        assert!(segmenter.current().is_none());
    }

    #[test]
    fn muting_ends_the_sentence_at_once() {
        let mut segmenter = segmenter();
        segmenter.push(&frames(10, 0.5)).unwrap();
        assert!(segmenter.current().is_some());
        assert!(matches!(segmenter.cut_off(), Some(Cut::Ended(_))));
        assert!(segmenter.cut_off().is_none());
    }

    fn job(id: u64, length: usize, voiced_end: usize, last: bool) -> Job {
        Job {
            t0: 1_000,
            sentence: Sentence {
                id,
                samples: vec![0.1; length],
                voiced_end,
                voiced: voiced_end,
            },
            last,
        }
    }

    fn run(jobs: Vec<Job>, text: &str) -> (Vec<Heard>, usize) {
        let (sender, receiver) = mpsc::channel();
        let heard = RefCell::new(Vec::new());
        let calls = RefCell::new(0);
        std::thread::scope(|scope| {
            // One at a time, so none is skipped for the one behind it.
            let (next, turn) = mpsc::channel::<()>();
            scope.spawn(move || {
                for job in jobs {
                    let _ = turn.recv_timeout(Duration::from_millis(200));
                    let _ = sender.send(job);
                }
            });
            let _ = next.send(());
            transcribe_all(
                &receiver,
                Instant::now(),
                |event| {
                    heard.borrow_mut().push(event);
                    let _ = next.send(());
                },
                |_| {
                    *calls.borrow_mut() += 1;
                    Ok(TranscriptData {
                        text: text.into(),
                        ..TranscriptData::default()
                    })
                },
            );
        });
        (heard.into_inner(), calls.into_inner())
    }

    #[test]
    fn a_rough_transcript_of_every_word_is_the_last_one() {
        let (heard, calls) = run(
            vec![job(1, 20_000, 16_000, false), job(1, 28_000, 16_000, true)],
            "Why is it red?",
        );
        assert_eq!(calls, 1);
        assert_eq!(heard[0], Heard::Partial("Why is it red?".into()));
        let Heard::Said(utterance) = &heard[1] else {
            panic!("{heard:?}");
        };
        assert_eq!((utterance.t0, utterance.t1), (1_000, 2_000));
    }

    #[test]
    fn words_after_a_rough_transcript_are_transcribed() {
        let (heard, calls) = run(
            vec![job(1, 20_000, 16_000, false), job(1, 60_000, 48_000, true)],
            "Why is it red?",
        );
        assert_eq!((heard.len(), calls), (2, 2));
    }

    #[test]
    fn coughs_and_sounds_say_nothing() {
        assert_eq!(run(vec![job(1, 9_000, 800, true)], "x").0, [Heard::Nothing]);
        assert_eq!(
            run(vec![job(1, 20_000, 16_000, true)], "[BLANK_AUDIO]").0,
            [Heard::Nothing]
        );
    }
}
