//! Transcribes the narration of a capture that is still recording, one piece at a time, so only
//! its end is left when the capture stops. It cuts pieces in the places `chunks` will, once no later
//! sound can move a cut. The results only count when they match the finished recording, and
//! `transcribe_chunks` checks that.

use std::hash::{DefaultHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use anyhow::Result;

use super::{CUT_WINDOW_SECS, MAX_CHUNK_SECS, MIN_TAIL, SAMPLE_RATE, local_model, quietest};
use crate::annotate::audio::Offset;
use crate::app_handle::AppHandle;
use crate::audio_toolkit::audio::{from_pcm16, pcm16};
use crate::managers::transcription::{
    Early, EngineSettings, TimedTranscript, TranscriptionManager,
};
use crate::settings::get_settings;

enum Heard {
    Samples(Vec<f32>),
    Offset(Offset),
    /// Wakes the worker to see that it should stop.
    Stop,
}

/// Sends the worker what the microphone hears. It only copies the samples, so it never holds up
/// the recorder.
#[derive(Clone)]
pub struct Feed(mpsc::Sender<Heard>);

impl Feed {
    pub fn samples(&self, samples: &[f32]) {
        let _ = self.0.send(Heard::Samples(samples.to_vec()));
    }

    /// Says how the samples line up with the capture's clock. No piece is cut before this.
    pub fn offset(&self, offset: Offset) {
        let _ = self.0.send(Heard::Offset(offset));
    }
}

/// A piece transcribed before the capture stopped, and what it was made from.
pub struct EarlyPiece {
    len: usize,
    fingerprint: u64,
    pub part: TimedTranscript,
}

impl EarlyPiece {
    fn new(samples: &[f32], part: TimedTranscript) -> Self {
        Self {
            len: samples.len(),
            fingerprint: fingerprint(samples),
            part,
        }
    }

    pub fn is_of(&self, samples: &[f32]) -> bool {
        self.len == samples.len() && self.fingerprint == fingerprint(samples)
    }
}

fn fingerprint(samples: &[f32]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for sample in samples {
        hasher.write_u32(sample.to_bits());
    }
    hasher.finish()
}

/// The early work of one recording. Dropping it stops the work after the piece that is running.
pub struct EarlyTranscript {
    settings: EngineSettings,
    feed: Feed,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<Vec<EarlyPiece>>>,
}

impl EarlyTranscript {
    /// Starts the worker, which does nothing until about 30 seconds of narration are in. `None`
    /// when no model is picked, because Apple Speech transcribes a whole file at once.
    pub fn start() -> Option<(Feed, Self)> {
        let app = AppHandle::try_global()?;
        let settings = get_settings(app);
        local_model(app, &settings)?;
        let manager = Arc::clone(&app.state::<Arc<TranscriptionManager>>());
        let settings = EngineSettings::of(&settings);
        let expected = settings.clone();
        Self::spawn(settings, move |piece| {
            manager.transcribe_early(piece, &expected)
        })
    }

    pub(super) fn spawn(
        settings: EngineSettings,
        transcribe: impl FnMut(&[f32]) -> Result<Early> + Send + 'static,
    ) -> Option<(Feed, Self)> {
        let (feed, heard) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stopping);
        let worker = std::thread::Builder::new()
            .name("annotate-early-text".into())
            .spawn(move || transcribe_pieces(&heard, &stopped, transcribe))
            .inspect_err(|error| log::warn!("Couldn't start transcribing early: {error}"))
            .ok()?;
        let feed = Feed(feed);
        let early = Self {
            settings,
            feed: feed.clone(),
            stopping,
            worker: Some(worker),
        };
        Some((feed, early))
    }

    pub fn used(&self, settings: &EngineSettings) -> bool {
        self.settings == *settings
    }

    /// Starts no more pieces.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        let _ = self.feed.0.send(Heard::Stop);
    }

    /// The pieces done, after waiting for the one that is running.
    pub fn finish(mut self) -> Vec<EarlyPiece> {
        self.stop();
        self.worker
            .take()
            .and_then(|worker| worker.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for EarlyTranscript {
    fn drop(&mut self) {
        self.stop();
    }
}

fn transcribe_pieces(
    heard: &mpsc::Receiver<Heard>,
    stopping: &AtomicBool,
    mut transcribe: impl FnMut(&[f32]) -> Result<Early>,
) -> Vec<EarlyPiece> {
    let mut pieces = Vec::new();
    let mut narration = Narration::default();
    let mut due = None;
    while let Ok(heard) = heard.recv() {
        if stopping.load(Ordering::Acquire) {
            return pieces;
        }
        match heard {
            Heard::Samples(samples) => narration.samples.extend(samples.into_iter().map(pcm16)),
            Heard::Offset(offset) => narration.offset = Some(offset),
            Heard::Stop => return pieces,
        }
        while let Some(piece) = due.take().or_else(|| narration.next_piece()) {
            if stopping.load(Ordering::Acquire) {
                return pieces;
            }
            match transcribe(&piece) {
                Ok(Early::Transcribed(part)) => pieces.push(EarlyPiece::new(&piece, part)),
                Ok(Early::DictationFirst) => {
                    due = Some(piece);
                    break;
                }
                Ok(Early::TooSlow) => return pieces,
                Err(error) => {
                    log::info!("Annotate transcribes this capture after it stops: {error:#}");
                    return Vec::new();
                }
            }
        }
    }
    pieces
}

/// What the worker heard and hasn't cut yet, as the 16-bit samples that `audio.wav` will hold.
#[derive(Default)]
struct Narration {
    samples: Vec<i16>,
    offset: Option<Offset>,
    aligned: bool,
}

impl Narration {
    fn next_piece(&mut self) -> Option<Vec<f32>> {
        if !self.aligned {
            let offset = self.offset?;
            if self.samples.len() < offset.skip {
                return None;
            }
            self.samples = offset.apply(std::mem::take(&mut self.samples));
            self.aligned = true;
        }
        let max = MAX_CHUNK_SECS * SAMPLE_RATE;
        if self.samples.len() < max + MIN_TAIL {
            return None;
        }
        let mut piece: Vec<f32> = self.samples[..max]
            .iter()
            .copied()
            .map(from_pcm16)
            .collect();
        let cut = quietest(&piece, max - CUT_WINDOW_SECS * SAMPLE_RATE..max);
        piece.truncate(cut);
        self.samples.drain(..cut);
        Some(piece)
    }
}

#[cfg(test)]
mod tests;
