//! Plays a scripted user in debug builds, so a Collaborate session can run end to end without a
//! microphone or a mouse. `BESPOKE_DEV_COLLABORATE=<script.json>` presses Start on every
//! invitation, allows every app an agent asks to use, and then plays each turn once its caption is up:
//!
//! ```json
//! [{"caption": 1, "delay_ms": 800, "wav": "/tmp/why.wav",
//!   "ink": [{"at_ms": 900, "circle": [200, 300, 180, 60]},
//!           {"at_ms": 2000, "arrow": [250, 330, 250, 500]}]}]
//! ```
//!
//! WAV files are 16 kHz mono. Boxes are `[x, y, width, height]` and arrows
//! `[from x, from y, to x, to y]`, in points from the top left of the display.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, mpsc};
use std::time::Duration;

use serde::Deserialize;

use super::HUB;
use super::hub::Phase;
use crate::annotate::capture::{self, SharedCaptureTelemetry};
use crate::annotate::model::{SCALE, Stroke};

const CHUNK_MS: usize = 30;
const STROKE_MS: u64 = 500;
const POINTS: u64 = 40;

#[derive(Clone, Deserialize)]
struct Turn {
    caption: usize,
    #[serde(default)]
    delay_ms: u64,
    wav: Option<PathBuf>,
    #[serde(default)]
    ink: Vec<Ink>,
}

#[derive(Clone, Deserialize)]
struct Ink {
    at_ms: u64,
    circle: Option<[f64; 4]>,
    arrow: Option<[f64; 4]>,
}

fn path() -> Option<PathBuf> {
    std::env::var_os("BESPOKE_DEV_COLLABORATE").map(PathBuf::from)
}

pub fn scripted() -> bool {
    path().is_some()
}

/// The script's audio in real time, with silence between turns. A script that can't be read
/// plays silence, so a typo never opens the real microphone.
pub fn microphone() -> Option<mpsc::Receiver<Vec<f32>>> {
    let script = std::fs::read(path()?)
        .map_err(anyhow::Error::from)
        .and_then(|json| Ok(serde_json::from_slice::<Vec<Turn>>(&json)?));
    let turns = script.unwrap_or_else(|error| {
        log::error!("BESPOKE_DEV_COLLABORATE: {error:#}");
        Vec::new()
    });
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || play(turns, &sender));
    Some(receiver)
}

fn play(turns: Vec<Turn>, sender: &mpsc::Sender<Vec<f32>>) {
    let silence = vec![0.0; CHUNK_MS * 16];
    let rest = |ms: u64| {
        (0..ms / CHUNK_MS as u64).all(|_| {
            std::thread::sleep(Duration::from_millis(CHUNK_MS as u64));
            sender.send(silence.clone()).is_ok()
        })
    };
    for turn in turns {
        while HUB.lock().captions() < turn.caption {
            if !rest(CHUNK_MS as u64) {
                return;
            }
        }
        if !rest(turn.delay_ms) {
            return;
        }
        std::thread::spawn(move || draw(turn.ink));
        let audio = turn
            .wav
            .map(|wav| crate::audio_toolkit::read_wav_samples(wav).unwrap_or_default())
            .unwrap_or_default();
        for chunk in audio.chunks(CHUNK_MS * 16) {
            std::thread::sleep(Duration::from_millis(CHUNK_MS as u64));
            if sender.send(chunk.to_vec()).is_err() {
                return;
            }
        }
    }
    while HUB.lock().phase == Phase::Live {
        if !rest(CHUNK_MS as u64) {
            return;
        }
    }
}

fn draw(ink: Vec<Ink>) {
    let Some(telemetry) = capture::telemetry() else {
        return;
    };
    let started = std::time::Instant::now();
    for ink in ink {
        let at = Duration::from_millis(ink.at_ms);
        std::thread::sleep(at.saturating_sub(started.elapsed()));
        if let Some([x, y, w, h]) = ink.circle {
            stroke(telemetry, |t| {
                let angle = t * std::f64::consts::TAU;
                [
                    x + w / 2.0 * (1.0 + angle.cos()),
                    y + h / 2.0 * (1.0 + angle.sin()),
                ]
            });
        }
        if let Some([x0, y0, x1, y1]) = ink.arrow {
            let (dx, dy) = (x1 - x0, y1 - y0);
            // The shaft, then back and out again for the two barbs.
            let path = [
                [x0, y0],
                [x1, y1],
                [x1 - 0.25 * dx - 0.2 * dy, y1 - 0.25 * dy + 0.2 * dx],
                [x1, y1],
                [x1 - 0.25 * dx + 0.2 * dy, y1 - 0.25 * dy - 0.2 * dx],
            ];
            stroke(telemetry, |t| {
                let at = t * (path.len() - 1) as f64;
                let i = (at as usize).min(path.len() - 2);
                let part = at - i as f64;
                std::array::from_fn(|k| path[i][k] + (path[i + 1][k] - path[i][k]) * part)
            });
        }
    }
}

fn stroke(telemetry: &Arc<SharedCaptureTelemetry>, at: impl Fn(f64) -> [f64; 2]) {
    let origin = {
        let frame = telemetry
            .target_frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        [frame.x, frame.y]
    };
    let t0 = telemetry.elapsed_ms();
    let mut ink = Stroke {
        t0,
        t1: t0,
        fw: 0,
        fh: 0,
        on: None,
        pin: None,
        laser: false,
        shift_released_at: None,
        pts: Vec::new(),
    };
    for i in 0..=POINTS {
        let [x, y] = at(i as f64 / POINTS as f64);
        let (nx, ny, fw, fh) = telemetry.normalize_point(origin[0] + x, origin[1] + y);
        let ms = telemetry.elapsed_ms();
        (ink.fw, ink.fh, ink.t1) = (fw, fh, ms);
        ink.pts.extend([
            (nx * SCALE as f32).round() as i32,
            (ny * SCALE as f32).round() as i32,
            (ms - t0) as i32,
        ]);
        *telemetry
            .live_ink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(ink.clone());
        std::thread::sleep(Duration::from_millis(STROKE_MS / POINTS));
    }
    ink.shift_released_at = Some(telemetry.elapsed_ms());
    // Joins the strokes before it leaves the live ink, as `drawing_since` reads them.
    telemetry
        .strokes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(ink);
    *telemetry
        .live_ink
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
}
