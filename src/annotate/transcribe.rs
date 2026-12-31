use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, ensure};

use crate::annotate::model::{TranscriptData, TranscriptSegment, WordTiming};

use crate::app_handle::AppHandle;
use crate::audio_toolkit::{
    TimedText, apply_custom_words, apply_custom_words_to_timed, expand_snippets,
    expand_snippets_in_timed,
};
use crate::managers::model::{EngineType, ModelInfo, ModelManager};
use crate::managers::transcription::{
    EngineSettings, ModelHold, TimedTranscript, TranscriptionManager,
};
use crate::settings::{AppSettings, get_settings};

mod early;
use early::EarlyPiece;
pub use early::{EarlyTranscript, Feed};

const SAMPLE_RATE: usize = 16_000;
pub const MAX_CHUNK_SECS: usize = 28;
const CUT_WINDOW_SECS: usize = 8;
const QUIET_SPAN: usize = SAMPLE_RATE / 20;
/// Shortest last piece. A capture's trailing silence is often its quietest place, and a cut
/// there would leave a sliver of silence, where Whisper tends to invent text.
const MIN_TAIL: usize = 2 * SAMPLE_RATE;

pub fn transcribe(
    wav: Option<&Path>,
    audio: Option<&[f32]>,
    early: Option<EarlyTranscript>,
) -> TranscriptData {
    let (Some(wav), Some(_)) = (wav, audio.filter(|audio| !audio.is_empty())) else {
        return TranscriptData {
            source: "none".into(),
            ..Default::default()
        };
    };
    let transcript = run_with(wav, early).unwrap_or_else(|error| {
        crate::annotate::capture::annotate_log(format!("Transcription failed: {error:#}"));
        TranscriptData {
            source: "offline".into(),
            missing: Some(crate::annotate::model::MissingTranscript {
                reason: format!("Transcription failed ({error:#})."),
                retry: false,
            }),
            ..Default::default()
        }
    });
    if let Some(missing) = &transcript.missing {
        crate::annotate::capture::annotate_log(format!("No transcript: {}", missing.reason));
        if missing.retry {
            crate::annotate::speech_model::ensure();
        }
    }
    transcript
}

/// Transcribes a capture's `audio.wav` with the model picked on the Models page, or with Apple
/// Speech without a running Bespoke, as in tests.
pub fn run(wav: &Path) -> Result<TranscriptData> {
    run_with(wav, None)
}

fn run_with(wav: &Path, early: Option<EarlyTranscript>) -> Result<TranscriptData> {
    match AppHandle::try_global() {
        Some(app) => with_selected_model(app, wav, early),
        None => crate::annotate::helper::transcribe(wav, &[]),
    }
}

pub fn sentence(samples: &[f32]) -> Result<TranscriptData> {
    ensure!(
        ms(samples.len()) <= MAX_CHUNK_SECS as u64 * 1_000,
        "A sentence can be {MAX_CHUNK_SECS} seconds at most"
    );
    let Some(app) = AppHandle::try_global() else {
        return crate::apple_speech::transcribe(samples, &[]);
    };
    let settings = get_settings(app);
    if let Some(model) = local_model(app, &settings) {
        match app
            .state::<Arc<TranscriptionManager>>()
            .transcribe_timed(samples)
        {
            Ok(part) => {
                let mut timed = CaptureTranscript::default();
                timed.add(part, 0, ms(samples.len()));
                return Ok(timed.into_transcript(model.name, &settings));
            }
            Err(error) => log::warn!(
                "Couldn't transcribe a sentence with {}, so Apple Speech will: {error:#}",
                model.name
            ),
        }
    }
    crate::apple_speech::transcribe(samples, &settings.custom_words)
        .map(|transcript| with_dictionary(transcript, &settings))
}

/// Keeps the picked model loaded, so each sentence doesn't wait for it. `None` when Apple Speech
/// transcribes, which loads nothing here.
pub fn hold_model() -> Option<ModelHold> {
    let app = AppHandle::try_global()?;
    local_model(app, &get_settings(app))?;
    Some(app.state::<Arc<TranscriptionManager>>().hold_model())
}

fn local_model(app: &AppHandle, settings: &AppSettings) -> Option<ModelInfo> {
    app.state::<Arc<ModelManager>>()
        .get_model_info(&settings.selected_model)
        .filter(|model| {
            model.is_downloaded && !matches!(model.engine_type, EngineType::AppleSpeech)
        })
}

fn with_selected_model(
    app: &AppHandle,
    wav: &Path,
    early: Option<EarlyTranscript>,
) -> Result<TranscriptData> {
    let settings = get_settings(app);
    let Some(model) = local_model(app, &settings) else {
        return apple_speech(wav, &settings);
    };
    match transcribe_pieces(app, wav, &settings, early) {
        Ok(timed) => {
            log::info!("Annotate transcribed {} with {}", wav.display(), model.name);
            Ok(timed.into_transcript(model.name, &settings))
        }
        Err(error) => {
            log::warn!(
                "Annotate couldn't transcribe with {}, so Apple Speech will: {error:#}",
                model.name
            );
            apple_speech(wav, &settings)
        }
    }
}

fn apple_speech(wav: &Path, settings: &AppSettings) -> Result<TranscriptData> {
    crate::apple_speech::transcribe_file(wav, &settings.custom_words)
        .map(|transcript| with_dictionary(transcript, settings))
}

fn with_dictionary(mut transcript: TranscriptData, settings: &AppSettings) -> TranscriptData {
    if transcript.missing.is_some() {
        return transcript;
    }
    let dictionary = Dictionary::new(settings);
    transcript.text = dictionary.text(&transcript.text);
    for segment in &mut transcript.segments {
        segment.text = dictionary.text(&segment.text);
    }
    let words: Vec<TimedText> = transcript
        .words
        .iter()
        .map(|w| TimedText {
            t0: w.t0,
            t1: w.t1,
            text: w.text.clone(),
        })
        .collect();
    transcript.words = dictionary
        .timed(&words)
        .into_iter()
        .map(word_timing)
        .collect();
    transcript
}

struct Dictionary<'a> {
    words: &'a [String],
    threshold: f64,
    replacements: Vec<(&'a str, String)>,
}

impl<'a> Dictionary<'a> {
    fn new(settings: &'a AppSettings) -> Self {
        Self {
            words: &settings.custom_words,
            threshold: settings.word_correction_threshold,
            replacements: settings
                .snippets
                .iter()
                .map(|s| (s.trigger.as_str(), on_one_line(&s.text)))
                .collect(),
        }
    }

    fn replacements_only(settings: &'a AppSettings) -> Self {
        Self {
            words: &[],
            ..Self::new(settings)
        }
    }

    fn replacements(&self) -> impl Iterator<Item = (&str, &str)> {
        self.replacements
            .iter()
            .map(|(t, text)| (*t, text.as_str()))
    }

    fn text(&self, text: &str) -> String {
        let text = apply_custom_words(text, self.words, self.threshold);
        expand_snippets(&text, self.replacements())
    }

    fn timed(&self, words: &[TimedText]) -> Vec<TimedText> {
        let words = apply_custom_words_to_timed(words, self.words, self.threshold);
        expand_snippets_in_timed(&words, self.replacements())
    }
}

fn on_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Default)]
struct CaptureTranscript {
    texts: Vec<String>,
    segments: Vec<TimedText>,
    words: Vec<TimedText>,
    estimated: bool,
    dictionary_prompted: bool,
}

impl CaptureTranscript {
    fn into_transcript(self, model: String, settings: &AppSettings) -> TranscriptData {
        let dictionary = if self.dictionary_prompted {
            Dictionary::replacements_only(settings)
        } else {
            Dictionary::new(settings)
        };
        let text = dictionary.text(&self.texts.join(" "));
        let words = dictionary.timed(&self.words);
        let segments: Vec<TimedText> = self
            .segments
            .into_iter()
            .map(|s| TimedText {
                text: dictionary.text(&s.text),
                ..s
            })
            .collect();
        TranscriptData {
            source: "bespoke".into(),
            model: Some(model),
            text,
            segments: segments
                .into_iter()
                .map(|s| TranscriptSegment {
                    t0: s.t0,
                    t1: s.t1,
                    text: s.text,
                })
                .collect(),
            words: words.into_iter().map(word_timing).collect(),
            estimated: self.estimated,
            missing: None,
        }
    }
}

fn word_timing(word: TimedText) -> WordTiming {
    WordTiming {
        t0: word.t0,
        t1: word.t1,
        text: word.text,
    }
}

fn transcribe_pieces(
    app: &AppHandle,
    wav: &Path,
    settings: &AppSettings,
    early: Option<EarlyTranscript>,
) -> Result<CaptureTranscript> {
    let samples = crate::audio_toolkit::read_wav_samples(wav)?;
    let manager = app.state::<Arc<TranscriptionManager>>();
    let (early, _hold) = finish_early(early, &EngineSettings::of(settings), || {
        manager.hold_model()
    });
    transcribe_chunks(
        &samples,
        early,
        |piece| manager.transcribe_timed(piece),
        |piece| apple_speech_piece(piece, settings),
    )
}

/// The pieces transcribed during the recording, and a hold on the model for the rest. The hold
/// comes first, so the model stays loaded after the last early piece. After a settings change it
/// comes last, because the model still loaded may be the one picked before.
fn finish_early<H>(
    early: Option<EarlyTranscript>,
    settings: &EngineSettings,
    hold: impl FnOnce() -> H,
) -> (Vec<EarlyPiece>, H) {
    match early {
        Some(early) if early.used(settings) => {
            let hold = hold();
            (early.finish(), hold)
        }
        stale => {
            if let Some(stale) = stale {
                stale.finish();
            }
            (Vec::new(), hold())
        }
    }
}

/// Transcribes `samples` piece by piece, except the pieces that `early` already holds. When one of
/// those isn't exactly a piece of `samples`, it transcribes everything.
fn transcribe_chunks(
    samples: &[f32],
    early: Vec<EarlyPiece>,
    transcribe: impl Fn(&[f32]) -> Result<TimedTranscript>,
    fall_back: impl Fn(&[f32]) -> Option<TimedTranscript>,
) -> Result<CaptureTranscript> {
    let ranges = chunks(samples);
    let matches = early.len() <= ranges.len()
        && early
            .iter()
            .zip(&ranges)
            .all(|(done, range)| done.is_of(&samples[range.clone()]));
    if matches && !early.is_empty() {
        log::info!(
            "Annotate transcribed {} of {} pieces during the recording",
            early.len(),
            ranges.len()
        );
    } else if !matches {
        log::warn!("The recording isn't what Annotate transcribed early, so it starts over");
    }
    let mut early = matches.then_some(early).into_iter().flatten();
    let mut timed = CaptureTranscript::default();
    let mut transcribed = 0;
    let mut last_error = None;
    for range in ranges {
        let piece = &samples[range.clone()];
        let part = match early
            .next()
            .map_or_else(|| transcribe(piece), |done| Ok(done.part))
        {
            Ok(part) => {
                transcribed += 1;
                part
            }
            Err(error) => {
                log::warn!(
                    "Annotate couldn't transcribe {:.1}s to {:.1}s with the picked model: {error:#}",
                    range.start as f64 / SAMPLE_RATE as f64,
                    range.end as f64 / SAMPLE_RATE as f64
                );
                last_error = Some(error);
                match fall_back(piece) {
                    Some(part) => part,
                    None => continue,
                }
            }
        };
        timed.add(part, ms(range.start), ms(range.len()));
    }
    match last_error {
        Some(error) if transcribed == 0 => Err(error),
        _ => Ok(timed),
    }
}

fn apple_speech_piece(piece: &[f32], settings: &AppSettings) -> Option<TimedTranscript> {
    let transcript = crate::apple_speech::transcribe(piece, &settings.custom_words)
        .inspect_err(|error| log::warn!("Apple Speech couldn't transcribe it either: {error:#}"))
        .ok()
        .filter(|transcript| transcript.missing.is_none())?;
    let timed = |t0, t1, text: &str| TimedText {
        t0,
        t1,
        text: text.to_string(),
    };
    Some(TimedTranscript {
        segments: transcript
            .segments
            .iter()
            .map(|s| timed(s.t0, s.t1, &s.text))
            .collect(),
        words: transcript
            .words
            .iter()
            .map(|w| timed(w.t0, w.t1, &w.text))
            .collect(),
        text: transcript.text,
        dictionary_prompted: false,
    })
}

impl CaptureTranscript {
    fn add(&mut self, part: TimedTranscript, start_ms: u64, length_ms: u64) {
        self.dictionary_prompted |= part.dictionary_prompted;
        let text = part.text.trim();
        if text.is_empty() {
            return;
        }
        let mut words: Vec<TimedText> = part
            .words
            .into_iter()
            .filter(|w| !w.text.trim().is_empty())
            .collect();
        // transcribe-cpp reports Whisper's `max_timestamp_kind` as Segment and rejects a Word
        // request, and Moonshine, GigaAM, Canary and Cohere in transcribe-rs report no times.
        if words.is_empty() {
            words = if part.segments.is_empty() {
                spread_words(text, 0, length_ms)
            } else {
                part.segments
                    .iter()
                    .flat_map(|s| spread_words(&s.text, s.t0, s.t1))
                    .collect()
            };
            self.estimated = true;
        }
        let shift = |t: TimedText| TimedText {
            t0: t.t0 + start_ms,
            t1: t.t1 + start_ms,
            text: t.text,
        };
        self.segments.extend(part.segments.into_iter().map(shift));
        self.words.extend(words.into_iter().map(shift));
        self.texts.push(text.to_string());
    }
}

fn ms(samples: usize) -> u64 {
    (samples * 1000 / SAMPLE_RATE) as u64
}

fn spread_words(text: &str, t0: u64, t1: u64) -> Vec<TimedText> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let each = t1.saturating_sub(t0) / words.len().max(1) as u64;
    words
        .into_iter()
        .enumerate()
        .map(|(i, word)| TimedText {
            t0: t0 + i as u64 * each,
            t1: t0 + (i as u64 + 1) * each,
            text: word.to_string(),
        })
        .collect()
}

fn chunks(samples: &[f32]) -> Vec<Range<usize>> {
    let max = MAX_CHUNK_SECS * SAMPLE_RATE;
    let window = CUT_WINDOW_SECS * SAMPLE_RATE;
    let mut ranges = Vec::new();
    let mut start = 0;
    while samples.len() - start > max {
        let search = (start + max - window)..(start + max).min(samples.len() - MIN_TAIL);
        let cut = quietest(samples, search);
        ranges.push(start..cut);
        start = cut;
    }
    if start < samples.len() {
        ranges.push(start..samples.len());
    }
    ranges
}

fn quietest(samples: &[f32], search: Range<usize>) -> usize {
    let energy = |at: usize| -> f32 { samples[at..at + QUIET_SPAN].iter().map(|s| s * s).sum() };
    (search.start..search.end - QUIET_SPAN)
        .step_by(QUIET_SPAN / 2)
        .min_by(|a, b| energy(*a).total_cmp(&energy(*b)))
        .map_or(search.end, |at| at + QUIET_SPAN / 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_audio_is_one_chunk() {
        let audio = vec![0.1; 10 * SAMPLE_RATE];
        assert_eq!(chunks(&audio), vec![0..audio.len()]);
        assert!(chunks(&[]).is_empty());
    }

    #[test]
    fn long_audio_is_cut_at_its_quietest_place() {
        let mut audio = vec![0.5; 70 * SAMPLE_RATE];
        let pause = 24 * SAMPLE_RATE;
        audio[pause..pause + SAMPLE_RATE / 5].fill(0.0);
        let ranges = chunks(&audio);
        assert!(ranges.len() >= 3);
        let first_cut = ranges[0].end;
        assert!((pause..pause + SAMPLE_RATE / 5).contains(&first_cut));
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        assert_eq!(ranges.last().map(|r| r.end), Some(audio.len()));
        assert!(
            ranges
                .iter()
                .all(|r| r.len() <= MAX_CHUNK_SECS * SAMPLE_RATE)
        );
    }

    #[test]
    fn a_cut_never_leaves_a_sliver_at_the_end() {
        let mut audio = vec![0.5; MAX_CHUNK_SECS * SAMPLE_RATE + SAMPLE_RATE / 5];
        let silence = audio.len() - SAMPLE_RATE;
        audio[silence..].fill(0.0);
        let ranges = chunks(&audio);
        assert_eq!(ranges.len(), 2);
        assert!(ranges[1].len() >= MIN_TAIL);
        assert!(ranges[0].len() <= MAX_CHUNK_SECS * SAMPLE_RATE);
    }

    #[test]
    fn a_prompted_model_still_gets_the_replacements() {
        let mut settings = crate::settings::get_default_settings();
        settings.custom_words = vec!["Karat".into()];
        settings.snippets = vec![crate::settings::Snippet {
            trigger: "Carrot".into(),
            text: "Karat".into(),
        }];
        let timed = CaptureTranscript {
            texts: vec!["Carrot just sends Stripe.".into()],
            words: spread_words("Carrot just sends Stripe.", 0, 400),
            dictionary_prompted: true,
            ..Default::default()
        };
        let transcript = timed.into_transcript("Whisper".into(), &settings);
        assert_eq!(transcript.text, "Karat just sends Stripe.");
        assert_eq!(transcript.words[0].text, "Karat");
    }

    #[test]
    fn untimed_words_spread_across_their_chunk() {
        let words = spread_words("one two three four", 1000, 3000);
        assert_eq!(words.len(), 4);
        assert_eq!((words[0].t0, words[0].t1), (1000, 1500));
        assert_eq!((words[3].t0, words[3].t1), (2500, 3000));
    }
}
