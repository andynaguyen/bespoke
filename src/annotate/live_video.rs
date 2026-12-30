//! Encodes a capture's video with its marks while it records, so Export Video only copies it and
//! adds the sound. It uses the frames the screen recording gets and the export's `Painter`, in the
//! app's own process because the frames can't leave it cheaply. The encoder is
//! `swift/live_video.swift`.

use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use screencapturekit::cm::{CMSampleBuffer, CMSampleBufferSCExt, SCFrameStatus};
use screencapturekit::cv::CVPixelBuffer;

use crate::annotate::capture::annotate_log;
use crate::annotate::export::{Click, FPS, Marks, Painter, Patch};
use crate::annotate::handoff::{MARKED_VIDEO, MARKED_VIDEO_PARTIAL};
use crate::annotate::model::Stroke;

/// The marks drawn so far. The first `committed` strokes are finished, and any after them are still
/// being drawn.
#[derive(Clone, Debug, Default)]
pub struct LiveMarks {
    pub strokes: Vec<Stroke>,
    pub committed: usize,
    pub clicks: Vec<Click>,
}

/// The newest frame of the screen recording, and how many came before it.
#[derive(Default)]
pub struct LatestFrame(Mutex<(Option<CVPixelBuffer>, u64)>);

impl LatestFrame {
    /// Takes a frame from the capture stream. Skips the ones that only say the screen is idle.
    pub fn receive(&self, sample: &CMSampleBuffer) {
        if sample.frame_status() == Some(SCFrameStatus::Complete)
            && let Some(image) = sample.image_buffer()
            // SAFETY: a screen frame's image is a pixel buffer, alive while `image` is.
            && let Some(frame) = unsafe { CVPixelBuffer::from_raw_borrowed(image.as_ptr()) }
        {
            self.set(frame);
        }
    }

    fn set(&self, frame: CVPixelBuffer) {
        let mut latest = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let count = latest.1 + 1;
        *latest = (Some(frame), count);
    }

    fn get(&self) -> Option<(CVPixelBuffer, u64)> {
        let latest = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        latest.0.clone().map(|frame| (frame, latest.1))
    }
}

/// A running live video. Dropping it ends the video without waiting for the file.
pub struct LiveVideo {
    frames: Arc<LatestFrame>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LiveVideo {
    /// Starts writing `MARKED_VIDEO` into the capture folder `dir`. `marks` returns `None` once the
    /// recording is over. Times count from `started_at`, as the marks' do.
    pub fn start(
        dir: PathBuf,
        started_at: Instant,
        marks: impl Fn() -> Option<LiveMarks> + Send + 'static,
    ) -> Option<Self> {
        let frames = Arc::new(LatestFrame::default());
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_frames = Arc::clone(&frames);
        let thread_stopping = Arc::clone(&stopping);
        let thread = std::thread::Builder::new()
            .name("annotate-live-video".into())
            .spawn(move || {
                let result = record(&dir, started_at, &thread_frames, &thread_stopping, &marks);
                if let Err(reason) = result {
                    annotate_log(format!(
                        "No live video, so exporting will render it: {reason}"
                    ));
                }
            })
            .ok()?;
        Some(Self {
            frames,
            stopping,
            thread: Some(thread),
        })
    }

    pub fn frames(&self) -> Arc<LatestFrame> {
        Arc::clone(&self.frames)
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    /// Waits until the file is finished or deleted.
    pub fn wait(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for LiveVideo {
    fn drop(&mut self) {
        self.stop();
    }
}

fn frame_index(elapsed: Duration) -> i64 {
    (elapsed.as_millis() as u64 * FPS / 1_000) as i64
}

fn record(
    dir: &Path,
    started_at: Instant,
    frames: &LatestFrame,
    stopping: &AtomicBool,
    marks: &dyn Fn() -> Option<LiveMarks>,
) -> Result<(), &'static str> {
    let partial = dir.join(MARKED_VIDEO_PARTIAL);
    let mut video: Option<(Encoder, Painter)> = None;
    let mut frames_seen = 0;
    let mut strokes_seen = 0;
    let mut last_index = -1;
    let mut changed = false;
    while !stopping.load(Ordering::Acquire) {
        let now = started_at.elapsed();
        let Some(live) = marks() else {
            break;
        };
        if live.committed < strokes_seen {
            // The video already shows the ink that was taken back.
            return Err("a mark was undone");
        }
        strokes_seen = live.committed;
        if let Some((frame, count)) = frames.get() {
            let (encoder, painter) = match &mut video {
                Some(video) => video,
                None => {
                    let (width, height) = (frame.width(), frame.height());
                    let encoder = Encoder::start(&partial, width, height)
                        .ok_or("the encoder didn't start")?;
                    video.insert((encoder, Painter::new(width as u32, height as u32)))
                }
            };
            let marks = Marks {
                strokes: &live.strokes,
                clicks: &live.clicks,
            };
            changed |= painter.update(marks, now.as_millis() as u64);
            changed |= count != frames_seen;
            frames_seen = count;
            // The first frame stands for everything before it.
            let index = if last_index < 0 { 0 } else { frame_index(now) };
            if changed && index > last_index && encoder.append(&frame, index, painter.patch())? {
                changed = false;
                last_index = index;
            }
        }
        let next_frame =
            Duration::from_millis(((frame_index(now) + 1) as u64 * 1_000).div_ceil(FPS));
        std::thread::park_timeout(next_frame.saturating_sub(started_at.elapsed()));
    }
    let (encoder, _) = video.ok_or("the screen recording sent no frames")?;
    let end = frame_index(started_at.elapsed()).max(last_index);
    if !encoder.finish(end) {
        let _ = std::fs::remove_file(&partial);
        return Err("the encoder couldn't finish the file");
    }
    std::fs::rename(&partial, dir.join(MARKED_VIDEO)).map_err(|_| "the file couldn't be renamed")
}

unsafe extern "C" {
    fn bespoke_live_video_start(
        out: *const c_char,
        width: isize,
        height: isize,
        fps: i32,
    ) -> *mut c_void;
    fn bespoke_live_video_append(
        video: *const c_void,
        frame: *const c_void,
        index: i64,
        rgba: *const u8,
        x: isize,
        y: isize,
        width: isize,
        height: isize,
    ) -> i32;
    fn bespoke_live_video_finish(video: *const c_void, end: i64) -> bool;
    fn bespoke_live_video_cancel(video: *const c_void);
}

/// The Swift encoder. Dropping it before `finish` deletes its file.
struct Encoder(*mut c_void);

impl Encoder {
    fn start(out: &Path, width: usize, height: usize) -> Option<Self> {
        let out = CString::new(out.to_str()?).ok()?;
        // SAFETY: `out` outlives the call, which copies it.
        let video = unsafe {
            bespoke_live_video_start(out.as_ptr(), width as isize, height as isize, FPS as i32)
        };
        (!video.is_null()).then_some(Self(video))
    }

    /// Whether the frame was written. `false` means the encoder is busy, so try again later.
    fn append(
        &self,
        frame: &CVPixelBuffer,
        index: i64,
        patch: Option<Patch>,
    ) -> Result<bool, &'static str> {
        let (rgba, area) = patch.map_or((std::ptr::null(), [0; 4]), |patch| {
            debug_assert_eq!(patch.rgba.len(), (patch.width * patch.height * 4) as usize);
            (
                patch.rgba.as_ptr(),
                [patch.x, patch.y, patch.width, patch.height].map(|v| v as isize),
            )
        });
        let [x, y, width, height] = area;
        // SAFETY: `self.0` came from `start` and is freed only by `finish` or `drop`. The call
        // copies `width * height * 4` bytes from `rgba` and retains `frame` if it keeps it.
        let written = unsafe {
            bespoke_live_video_append(
                self.0,
                frame.as_ptr().cast(),
                index,
                rgba,
                x,
                y,
                width,
                height,
            )
        };
        match written {
            1 => Ok(true),
            0 => Ok(false),
            _ => Err("the encoder failed"),
        }
    }

    fn finish(self, end: i64) -> bool {
        let video = std::mem::ManuallyDrop::new(self);
        // SAFETY: frees the encoder, and `ManuallyDrop` keeps `drop` from freeing it again.
        unsafe { bespoke_live_video_finish(video.0, end) }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: `finish` never runs this, so the encoder is still alive.
        unsafe { bespoke_live_video_cancel(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use screencapturekit::cv::CVPixelBufferLockFlags;

    const W: usize = 640;
    const H: usize = 400;
    const GRAY: [u8; 4] = [128, 128, 128, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    fn screen(bgra: [u8; 4]) -> CVPixelBuffer {
        let frame = CVPixelBuffer::create(W, H, u32::from_be_bytes(*b"BGRA")).unwrap();
        let mut pixels = frame.lock(CVPixelBufferLockFlags::NONE).unwrap();
        // SAFETY: nothing else has this buffer yet.
        let bytes = unsafe { pixels.as_slice_mut() }.unwrap();
        for pixel in bytes.as_chunks_mut::<4>().0 {
            *pixel = bgra;
        }
        drop(pixels);
        frame
    }

    fn line(t0: u64) -> Stroke {
        Stroke {
            t0,
            t1: t0,
            fw: W as u32,
            fh: H as u32,
            on: None,
            pin: None,
            laser: false,
            shift_released_at: Some(u64::MAX),
            pts: vec![2_000, 2_500, 0, 8_000, 2_500, 0],
        }
    }

    /// Records a gray screen that turns blue at 600 ms, with `marks` giving the marks at a time.
    /// Both count from when the encoder is running, because starting it can take longer than a mark
    /// lasts on a busy Mac. Returns that moment in the video, in milliseconds.
    fn record_for(
        ms: u64,
        dir: &Path,
        marks: impl Fn(u64) -> Option<LiveMarks> + Send + 'static,
    ) -> u64 {
        let started_at = Instant::now();
        let has_frame = Arc::new(AtomicBool::new(false));
        let thread_has_frame = Arc::clone(&has_frame);
        let (running, wait_until_running) = std::sync::mpsc::channel();
        let calls_with_frame = std::cell::Cell::new(0);
        let running_at = std::cell::Cell::new(None);
        let live = LiveVideo::start(dir.to_path_buf(), started_at, move || {
            let now = started_at.elapsed().as_millis() as u64;
            if running_at.get().is_none() && thread_has_frame.load(Ordering::Acquire) {
                // The first call with a frame comes before the encoder starts, the second after.
                calls_with_frame.set(calls_with_frame.get() + 1);
                if calls_with_frame.get() == 2 {
                    running_at.set(Some(now));
                    let _ = running.send(now);
                }
            }
            marks(running_at.get().map_or(0, |at| now - at))
        })
        .unwrap();
        live.frames().set(screen(GRAY));
        has_frame.store(true, Ordering::Release);
        let running_at = wait_until_running
            .recv_timeout(Duration::from_secs(20))
            .expect("the encoder never started");
        let sleep_until = |ms| {
            let at = Duration::from_millis(running_at + ms);
            std::thread::sleep(at.saturating_sub(started_at.elapsed()));
        };
        sleep_until(600);
        live.frames().set(screen(BLUE));
        sleep_until(ms);
        live.wait();
        running_at
    }

    fn drawn(strokes: Vec<Stroke>) -> Option<LiveMarks> {
        Some(LiveMarks {
            committed: strokes.len(),
            strokes,
            clicks: Vec::new(),
        })
    }

    #[test]
    fn the_live_video_shows_the_screen_and_the_marks_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let start = record_for(1_500, dir.path(), |now| {
            drawn(if (300..1_000).contains(&now) {
                vec![line(300)]
            } else if now < 300 {
                Vec::new()
            } else {
                let mut faded = line(300);
                faded.shift_released_at = Some(1_000);
                faded.t1 = 0;
                vec![faded]
            })
        });
        assert!(!dir.path().join(MARKED_VIDEO_PARTIAL).exists());
        let marked = dir.path().join(MARKED_VIDEO);
        let out = dir.path().join("copy.mp4");
        crate::annotate::helper::copy_video(&marked, None, &out, start + 3_000).unwrap();
        for movie in [marked, out] {
            let times = [100, 450, 800, 1_350].map(|ms| start + ms);
            let frames = crate::annotate::helper::frames(&movie, &times).unwrap();
            let pixel = |frame: usize, y: f32| {
                let frame = &frames[frame];
                let at = (frame.height as f32 * y) as usize * frame.width as usize
                    + frame.width as usize / 2;
                [0, 1, 2].map(|c| frame.rgba[at * 4 + c])
            };
            // A thin line picks up some of the color behind it.
            let red = |[r, g, _]: [u8; 3]| r > 150 && g < 100;
            let gray = |[r, g, b]: [u8; 3]| r.abs_diff(g) < 12 && g.abs_diff(b) < 12;
            let blue = |[r, g, b]: [u8; 3]| r < 60 && g < 60 && b > 180;
            assert!(gray(pixel(0, 0.25)), "ink before it was drawn");
            assert!(
                red(pixel(1, 0.25)) && gray(pixel(1, 0.75)),
                "ink missing or misplaced"
            );
            assert!(
                red(pixel(2, 0.25)) && blue(pixel(2, 0.75)),
                "screen change missing"
            );
            assert!(blue(pixel(3, 0.25)), "ink stayed");
        }
    }

    #[test]
    fn undoing_a_mark_leaves_no_live_video() {
        let dir = tempfile::tempdir().unwrap();
        record_for(900, dir.path(), |now| {
            drawn(if now < 400 { vec![line(0)] } else { Vec::new() })
        });
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
