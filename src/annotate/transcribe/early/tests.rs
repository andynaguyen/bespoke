use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use super::super::{CaptureTranscript, chunks, finish_early, transcribe_chunks};
use super::*;
use crate::audio_toolkit::TimedText;
use crate::settings::{Snippet, get_default_settings};

/// Loud and quiet stretches, with samples past full scale and one that isn't a number.
fn microphone(secs: f64) -> Vec<f32> {
    let mut noise = 0x2545_f491_u32;
    let mut samples: Vec<f32> = (0..(secs * SAMPLE_RATE as f64) as usize)
        .map(|i| {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let loudness = if (i / 5_000) % 7 == 3 { 0.01 } else { 1.2 };
            (noise as f32 / u32::MAX as f32 * 2.0 - 1.0) * loudness
        })
        .collect();
    samples[9_000] = f32::NAN;
    samples
}

/// What `audio.wav` gives back for `samples`.
fn saved(samples: &[f32], offset: Offset) -> Vec<f32> {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("audio.wav");
    crate::audio_toolkit::save_wav_file(&wav, &offset.apply(samples.to_vec())).unwrap();
    crate::audio_toolkit::read_wav_samples(&wav).unwrap()
}

/// A model whose words depend on every sample it hears.
fn fake(piece: &[f32]) -> TimedTranscript {
    let word = |t0, text: String| TimedText {
        t0,
        t1: t0 + 400,
        text,
    };
    let words = vec![
        word(100, "Carrot".into()),
        word(700, format!("said{:x}", fingerprint(piece))),
    ];
    TimedTranscript {
        text: format!("{} {}", words[0].text, words[1].text),
        segments: vec![word(100, "Carrot says".into())],
        words,
        dictionary_prompted: false,
    }
}

fn settings() -> crate::settings::AppSettings {
    let mut settings = get_default_settings();
    settings.custom_words = vec!["Bespoke".into()];
    settings.snippets = vec![Snippet {
        trigger: "Carrot".into(),
        text: "Bespoke".into(),
    }];
    settings
}

fn finished(timed: CaptureTranscript) -> serde_json::Value {
    serde_json::to_value(timed.into_transcript("Model".into(), &settings())).unwrap()
}

/// The transcript, and how many pieces the model got after the stop.
fn after_stop(samples: &[f32], early: Vec<EarlyPiece>) -> (serde_json::Value, usize) {
    let calls = Cell::new(0);
    let timed = transcribe_chunks(
        samples,
        early,
        |piece| {
            calls.set(calls.get() + 1);
            Ok(fake(piece))
        },
        |_| None,
    );
    (finished(timed.unwrap()), calls.get())
}

fn heard(samples: &[f32], offset: Offset) -> mpsc::Receiver<Heard> {
    let (sender, heard) = mpsc::channel();
    let feed = Feed(sender);
    for (i, frame) in samples.chunks(480).enumerate() {
        feed.samples(frame);
        if i == 2 {
            feed.offset(offset);
        }
    }
    heard
}

fn early(
    samples: &[f32],
    offset: Offset,
    transcribe: impl FnMut(&[f32]) -> Result<Early>,
) -> Vec<EarlyPiece> {
    transcribe_pieces(&heard(samples, offset), &AtomicBool::new(false), transcribe)
}

fn at_once(piece: &[f32]) -> Result<Early> {
    Ok(Early::Transcribed(fake(piece)))
}

#[test]
fn early_pieces_give_the_transcript_the_finished_recording_does() {
    let all = microphone(95.0);
    let offsets = [(0, 0), (171, 4_000), (9_000, 0)].map(|(skip, pad)| Offset { skip, pad });
    for offset in offsets {
        for secs in [27.0, 29.9, 30.6, 52.3, 61.7, 95.0] {
            let recorded = &all[..(secs * SAMPLE_RATE as f64) as usize];
            let file = saved(recorded, offset);
            let pieces = early(recorded, offset, at_once);
            let done = pieces.len();
            let (today, all_calls) = after_stop(&file, Vec::new());
            let (now, calls) = after_stop(&file, pieces);
            assert_eq!(now, today, "{secs} s with {offset:?}");
            assert_eq!(calls, all_calls - done, "every early piece counted");
            assert!(calls <= 2, "{calls} pieces were left after {secs} s");
            assert!(today["text"].as_str().unwrap().starts_with("Bespoke said"));
        }
    }
    assert!(early(&all[..29 * SAMPLE_RATE], offsets[0], at_once).is_empty());
}

#[test]
fn a_recording_that_differs_from_what_was_heard_is_transcribed_again() {
    let offset = Offset::default();
    let recorded = microphone(70.0);
    let mut file = saved(&recorded, offset);
    file[30 * SAMPLE_RATE] += 1.0 / 32_767.0;
    let pieces = early(&recorded, offset, at_once);
    assert_eq!(pieces.len(), 2);
    let today = after_stop(&file, Vec::new());
    assert_eq!(after_stop(&file, pieces), today);

    let pieces = early(&recorded, offset, at_once);
    let cut_short = &file[..20 * SAMPLE_RATE];
    assert_eq!(
        after_stop(cut_short, pieces),
        after_stop(cut_short, Vec::new())
    );
}

#[test]
fn a_failed_piece_throws_the_early_work_away() {
    let mut calls = 0;
    let pieces = early(&microphone(95.0), Offset::default(), |piece| {
        calls += 1;
        anyhow::ensure!(calls < 2, "the picked model isn't loaded");
        at_once(piece)
    });
    assert!(pieces.is_empty());
    assert_eq!(calls, 2, "nothing runs after the failure");
}

#[test]
fn a_piece_waits_for_a_dictation_and_then_runs() {
    let recorded = microphone(95.0);
    let mut tries = 0;
    let pieces = early(&recorded, Offset::default(), |piece| {
        tries += 1;
        if tries < 900 {
            return Ok(Early::DictationFirst);
        }
        at_once(piece)
    });
    let file = saved(&recorded, Offset::default());
    let done = pieces.len();
    assert_eq!(done, early(&recorded, Offset::default(), at_once).len());
    assert_eq!(tries, 899 + done);
    assert_eq!(after_stop(&file, pieces).0, after_stop(&file, Vec::new()).0);
}

#[test]
fn a_model_that_gets_slow_leaves_the_rest_for_the_stop() {
    let recorded = microphone(95.0);
    let mut calls = 0;
    let pieces = early(&recorded, Offset::default(), |piece| {
        calls += 1;
        if calls == 2 {
            return Ok(Early::TooSlow);
        }
        at_once(piece)
    });
    assert_eq!((pieces.len(), calls), (1, 2));
    let file = saved(&recorded, Offset::default());
    let (now, left) = after_stop(&file, pieces);
    let (today, all) = after_stop(&file, Vec::new());
    assert_eq!((now, left), (today, all - 1));
}

/// A worker whose model blocks in each piece until the test lets it go.
fn gated(
    settings: EngineSettings,
) -> (Feed, EarlyTranscript, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (began, begins) = mpsc::channel();
    let (gate, open) = mpsc::channel::<()>();
    let (feed, early) = EarlyTranscript::spawn(settings, move |piece| {
        let _ = began.send(());
        let _ = open.recv();
        at_once(piece)
    })
    .unwrap();
    (feed, early, begins, gate)
}

const PATIENCE: Duration = Duration::from_secs(20);

#[test]
fn stopping_during_a_piece_keeps_it_and_starts_no_other() {
    let recorded = microphone(95.0);
    let engine = EngineSettings::of(&settings());
    let (feed, early, begins, gate) = gated(engine.clone());
    feed.offset(Offset::default());
    feed.samples(&recorded);
    begins.recv_timeout(PATIENCE).unwrap();
    let order = RefCell::new(Vec::new());
    early.stop();
    let (pieces, ()) = finish_early(Some(early), &engine, || {
        order.borrow_mut().push("hold");
        gate.send(()).unwrap();
    });
    assert_eq!(*order.borrow(), ["hold"]);
    assert_eq!(pieces.len(), 1);
    let file = saved(&recorded, Offset::default());
    assert_eq!(after_stop(&file, pieces).0, after_stop(&file, Vec::new()).0);
    assert!(begins.recv_timeout(PATIENCE).is_err(), "no second piece");
}

#[test]
fn changed_settings_drop_the_work_before_the_model_loads_again() {
    let engine = EngineSettings::of(&settings());
    let (feed, early, begins, gate) = gated(engine);
    feed.offset(Offset::default());
    feed.samples(&microphone(40.0));
    begins.recv_timeout(PATIENCE).unwrap();
    gate.send(()).unwrap();
    let changed = EngineSettings::of(&get_default_settings());
    let (pieces, worker_gone) = finish_early(Some(early), &changed, || {
        begins.try_recv() == Err(mpsc::TryRecvError::Disconnected)
    });
    drop(feed);
    assert!(pieces.is_empty());
    assert!(worker_gone, "the old model is let go before the new hold");
}

#[test]
fn a_cancelled_capture_leaves_no_worker_and_no_audio() {
    let (feed, early, begins, gate) = gated(EngineSettings::of(&settings()));
    feed.offset(Offset::default());
    feed.samples(&microphone(95.0));
    begins.recv_timeout(PATIENCE).unwrap();
    drop(early);
    gate.send(()).unwrap();
    assert_eq!(
        begins.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected),
        "the worker ended after its piece"
    );
    assert!(feed.0.send(Heard::Samples(Vec::new())).is_err());

    let (feed, early, begins, _gate) = gated(EngineSettings::of(&settings()));
    drop(early);
    assert_eq!(
        begins.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected),
        "a microphone that heard nothing ends it too"
    );
    drop(feed);
}

/// The wait for text after the stop, replaying BENCH_SECS of speech at 20 times its speed. Apple
/// Speech transcribes one piece at a time, or with BENCH_FAKE_MS a fake that takes that long.
#[test]
#[ignore]
fn bench_wait_after_stop() {
    const SPEEDUP: u32 = 20;
    let env = |name: &str| std::env::var(name).ok();
    let number = |name: &str, or: u64| env(name).map_or(or, |v| v.parse().unwrap());
    let speech = format!("{}/t600.wav", env("BENCH_MEDIA").unwrap());
    let speech = crate::audio_toolkit::read_wav_samples(speech).unwrap();
    let secs = number("BENCH_SECS", 37) as usize;
    let recorded: Vec<f32> = speech
        .iter()
        .copied()
        .cycle()
        .take(secs * SAMPLE_RATE)
        .collect();
    let file = saved(&recorded, Offset::default());
    let fake_ms = env("BENCH_FAKE_MS").map(|ms| ms.parse().unwrap());
    let model = move |piece: &[f32]| -> Result<TimedTranscript> {
        if let Some(ms) = fake_ms {
            std::thread::sleep(Duration::from_millis(ms));
            return Ok(fake(piece));
        }
        let transcript = crate::apple_speech::transcribe(piece, &[])?;
        Ok(TimedTranscript {
            text: transcript.text,
            segments: Vec::new(),
            words: Vec::new(),
            dictionary_prompted: false,
        })
    };
    let engine = EngineSettings::of(&settings());
    let text = |timed: Result<CaptureTranscript>| timed.unwrap().texts;
    model(&file[..5 * SAMPLE_RATE]).unwrap();
    let (mut today, mut now, mut longest) = (Vec::new(), Vec::new(), Duration::ZERO);
    let mut changed = Vec::new();
    for _ in 0..number("BENCH_RUNS", 3) {
        // The replay below leaves the CPU idle for at least this long too.
        std::thread::sleep(Duration::from_millis(500));
        let begun = Instant::now();
        let before = text(transcribe_chunks(&file, Vec::new(), model, |_| None));
        today.push(begun.elapsed().as_millis());

        let (took, times) = mpsc::channel();
        let (feed, early) = EarlyTranscript::spawn(engine.clone(), move |piece| {
            let begun = Instant::now();
            let part = model(piece)?;
            let _ = took.send(begun.elapsed());
            Ok(Early::Transcribed(part))
        })
        .unwrap();
        feed.offset(Offset::default());
        let begun = Instant::now();
        for (i, frame) in recorded.chunks(480).enumerate() {
            feed.samples(frame);
            let due = Duration::from_millis(30) * i as u32 / SPEEDUP;
            std::thread::sleep(due.saturating_sub(begun.elapsed()));
        }
        let begun = Instant::now();
        let (pieces, ()) = finish_early(Some(early), &engine, || ());
        let after = text(transcribe_chunks(&file, pieces, model, |_| None));
        now.push(begun.elapsed().as_millis());
        assert_eq!(before.len(), after.len());
        changed.push(before.iter().zip(&after).filter(|(a, b)| a != b).count());
        longest = times.try_iter().fold(longest, Duration::max);
    }
    today.sort_unstable();
    now.sort_unstable();
    println!(
        "{secs} s, {} pieces: today median {} min {} ms {today:?}, early median {} min {} ms {now:?}, longest early piece {} ms, pieces whose text differs {changed:?}",
        chunks(&file).len(),
        today[today.len() / 2],
        today[0],
        now[now.len() / 2],
        now[0],
        longest.as_millis()
    );
}
