use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{Local, TimeZone};
use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL};

use crate::annotate::capture::annotate_log;
use crate::annotate::handoff::Capture;
use crate::annotate::helper::{self, VideoExport};
use crate::annotate::model::{CaptureBundle, InteractionEvent, LASER_MS, RgbaFrame, Stroke};
use crate::annotate::render::{
    MAX_PIN_SCALE, PIN_BORDER, PIN_RADIUS, draw_click_ripple, draw_ink, draw_laser, mark_scale,
};
use crate::annotate::{retention, sketch};

pub const FPS: u64 = 30;

const CLICK_HOLD_MS: u64 = 250;
const CLICK_FADE_MS: u64 = 350;

const ANTIALIASED_EDGE: f32 = 1.5;
const REACH: f32 = (PIN_RADIUS + PIN_BORDER) * MAX_PIN_SCALE + ANTIALIASED_EDGE;

const CLEAR_MARKS: [u32; 4] = [0; 4];
const SAME_MARKS: [u32; 4] = [0, 0, u32::MAX, 0];

pub fn available(capture: &Capture) -> bool {
    capture.movie().is_some()
}

pub fn suggested_name(created_at_ms: u64) -> String {
    i64::try_from(created_at_ms)
        .ok()
        .and_then(|ms| Local.timestamp_millis_opt(ms).single())
        .map_or_else(
            || "Bespoke.mp4".into(),
            |time| format!("Bespoke {}.mp4", time.format("%Y-%m-%d at %H.%M.%S")),
        )
}

/// Writes the capture in `dir` to `out` as an MP4 and returns where it went, which has `.mp4`
/// added when `out` lacks it. Calls `progress` with each new percentage. An export that fails
/// leaves nothing at `out`, nor replaces what was there.
pub fn export_video(dir: &Path, out: &Path, progress: impl FnMut(u8)) -> Result<PathBuf> {
    let _claim = retention::claim(dir).context("The capture is being deleted or exported")?;
    let capture = Capture::load(dir)?;
    let movie = capture
        .movie()
        .context("The capture's recording is no longer on disk")?;
    let narration = capture.narration();
    let bundle = capture.bundle();
    let length_ms = narration
        .as_deref()
        .and_then(wav_ms)
        .unwrap_or(0)
        .max(bundle.duration_ms);
    let frames = (length_ms * FPS).div_ceil(1_000).max(1);

    let staging = Staging::for_file(out)?;
    let staged = staging.0.join("export.mp4");
    let copied = capture.marked_video().is_some_and(|marked| {
        helper::copy_video(&marked, narration.as_deref(), &staged, length_ms)
            .inspect_err(|error| annotate_log(format!("Rendering the export instead: {error:#}")))
            .is_ok()
    });
    if !copied {
        let _ = std::fs::remove_file(&staged);
        render_video(
            &movie,
            narration.as_deref(),
            &staged,
            bundle,
            frames,
            progress,
        )?;
    }
    let out = movie_path(out);
    std::fs::rename(&staged, &out).with_context(|| format!("Could not write {}", out.display()))?;
    Ok(out)
}

/// Draws the marks on the recording at `movie` and encodes the result to `out`.
fn render_video(
    movie: &Path,
    narration: Option<&Path>,
    out: &Path,
    bundle: &CaptureBundle,
    frames: u64,
    mut progress: impl FnMut(u8),
) -> Result<()> {
    let clicks: Vec<Click> = bundle.events.iter().filter_map(Click::of).collect();
    let marks = Marks {
        strokes: &bundle.strokes,
        clicks: &clicks,
    };
    helper::export_video(
        &VideoExport {
            movie,
            narration,
            out,
            video_offset_ms: bundle.video_offset_ms,
            frames,
            fps: FPS,
        },
        |width, height, pipe| {
            let mut painter = Painter::new(width, height);
            (0..frames).try_for_each(|frame| painter.write(marks, frame * 1_000 / FPS, pipe))
        },
        |encoded| progress((encoded * 100 / frames).min(99) as u8),
    )
}

/// A private folder on the disk `out` is on, so the finished movie replaces `out` in one rename.
struct Staging(PathBuf);

impl Staging {
    fn for_file(out: &Path) -> Result<Self> {
        let url = NSURL::from_file_path(out).context("The chosen place isn't a file")?;
        let folder = NSFileManager::defaultManager()
            .URLForDirectory_inDomain_appropriateForURL_create_error(
                NSSearchPathDirectory::ItemReplacementDirectory,
                NSSearchPathDomainMask::UserDomainMask,
                Some(&url),
                true,
            )
            .map_err(|error| anyhow::anyhow!("{}", error.localizedDescription()))
            .with_context(|| format!("Could not write beside {}", out.display()))?;
        let folder = folder
            .to_file_path()
            .context("The staging folder has no path")?;
        Ok(Self(folder))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `out`, or a free `.mp4` name beside it when it has another extension: the save panel asked
/// about replacing only the name it returned.
fn movie_path(out: &Path) -> PathBuf {
    if out
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
    {
        return out.to_path_buf();
    }
    let name = out.file_name().unwrap_or_default().to_string_lossy();
    let mut path = out.with_file_name(format!("{name}.mp4"));
    let mut copy = 2;
    while path.exists() {
        path = out.with_file_name(format!("{name} {copy}.mp4"));
        copy += 1;
    }
    path
}

fn wav_ms(path: &Path) -> Option<u64> {
    let reader = hound::WavReader::open(path).ok()?;
    let rate = u64::from(reader.spec().sample_rate).max(1);
    Some(u64::from(reader.duration()) * 1_000 / rate)
}

/// A click, at a fraction of the captured area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    pub t: u64,
    pub x: f32,
    pub y: f32,
}

impl Click {
    pub fn of(event: &InteractionEvent) -> Option<Self> {
        match *event {
            InteractionEvent::Click { t, x, y, .. } => Some(Self { t, x, y }),
            _ => None,
        }
    }
}

/// What a video shows on top of the recording.
#[derive(Clone, Copy)]
pub struct Marks<'a> {
    pub strokes: &'a [Stroke],
    pub clicks: &'a [Click],
}

/// The part of a frame its marks cover, as premultiplied RGBA.
pub struct Patch<'a> {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

#[derive(Debug, PartialEq)]
struct ShownInk {
    stroke_index: usize,
    points_drawn: usize,
    opacity: u8,
}

#[derive(Debug, PartialEq)]
struct ShownLaser {
    stroke_index: usize,
    now: u64,
}

#[derive(Debug, PartialEq)]
struct ShownClick {
    click_index: usize,
    opacity: u8,
}

#[derive(Debug, Default, PartialEq)]
struct Moment {
    ink: Vec<ShownInk>,
    lasers: Vec<ShownLaser>,
    clicks: Vec<ShownClick>,
}

impl Moment {
    fn at(marks: Marks, now: u64) -> Self {
        let mut moment = Self::default();
        for (stroke_index, stroke) in marks.strokes.iter().enumerate() {
            if stroke.t0 > now {
                continue;
            }
            let age = now.saturating_sub(stroke.t1);
            if stroke.laser {
                if age < LASER_MS {
                    moment.lasers.push(ShownLaser { stroke_index, now });
                }
            } else if let Some(alpha) = live_opacity(stroke, now) {
                let points_drawn = stroke
                    .timed_points()
                    .iter()
                    .take_while(|&&(_, _, t)| t <= now)
                    .count();
                moment.ink.push(ShownInk {
                    stroke_index,
                    points_drawn,
                    opacity: to_byte(alpha),
                });
            }
        }
        for (click_index, click) in marks.clicks.iter().enumerate() {
            if let Some(age) = now.checked_sub(click.t)
                && age < CLICK_HOLD_MS + CLICK_FADE_MS
            {
                let faded = age.saturating_sub(CLICK_HOLD_MS) as f32 / CLICK_FADE_MS as f32;
                moment.clicks.push(ShownClick {
                    click_index,
                    opacity: to_byte(1.0 - faded),
                });
            }
        }
        moment
    }

    fn is_empty(&self) -> bool {
        self.ink.is_empty() && self.lasers.is_empty() && self.clicks.is_empty()
    }
}

fn live_opacity(ink: &Stroke, now: u64) -> Option<f32> {
    if ink.shift_released_at.is_some_and(|released| now < released) {
        return Some(1.0);
    }
    sketch::ink_opacity(now.saturating_sub(ink.t1))
}

fn to_byte(alpha: f32) -> u8 {
    (alpha.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn from_byte(alpha: u8) -> f32 {
    f32::from(alpha) / 255.0
}

#[derive(Clone, Copy)]
struct Area {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

/// Draws the marks as they show at a time, and only when that differs from the time before.
pub struct Painter {
    canvas: RgbaFrame,
    shown: Moment,
    area: Option<Area>,
    patch: Vec<u8>,
}

impl Painter {
    pub fn new(width: u32, height: u32) -> Self {
        let size = width as usize * height as usize * 4;
        Self {
            canvas: RgbaFrame::new(0, width, height, vec![0; size]),
            shown: Moment::default(),
            area: None,
            patch: Vec::new(),
        }
    }

    /// Draws `marks` as they show at `now`. Returns whether they look different than last time.
    pub fn update(&mut self, marks: Marks, now: u64) -> bool {
        let moment = Moment::at(marks, now);
        if moment == self.shown {
            return false;
        }
        self.area = self.paint(marks, &moment);
        self.shown = moment;
        if let Some(area) = self.area {
            self.cut_premultiplied_patch(area);
        }
        true
    }

    /// The marks last drawn, or `None` when none show.
    pub fn patch(&self) -> Option<Patch<'_>> {
        self.area.map(|area| Patch {
            x: area.left,
            y: area.top,
            width: area.right - area.left,
            height: area.bottom - area.top,
            rgba: &self.patch,
        })
    }

    fn write(&mut self, marks: Marks, now: u64, pipe: &mut dyn Write) -> Result<()> {
        if !self.update(marks, now) {
            return write_header(pipe, SAME_MARKS);
        }
        let Some(patch) = self.patch() else {
            return write_header(pipe, CLEAR_MARKS);
        };
        write_header(pipe, [patch.x, patch.y, patch.width, patch.height])?;
        pipe.write_all(patch.rgba)?;
        Ok(())
    }

    fn paint(&mut self, marks: Marks, moment: &Moment) -> Option<Area> {
        if moment.is_empty() {
            return None;
        }
        let (w, h) = (self.canvas.width as f32, self.canvas.height as f32);
        let scale = mark_scale(w, h);
        let mut bounds = Bounds::default();
        for ink in &moment.ink {
            let stroke = &marks.strokes[ink.stroke_index];
            let points = pixels(stroke, ink.points_drawn, w, h);
            bounds.add(&points);
            draw_ink(
                &mut self.canvas,
                &points,
                stroke.pin,
                from_byte(ink.opacity),
            );
        }
        for laser in &moment.lasers {
            let stroke = &marks.strokes[laser.stroke_index];
            bounds.add(&pixels(stroke, usize::MAX, w, h));
            draw_laser(&mut self.canvas, stroke, laser.now, scale);
        }
        for shown in &moment.clicks {
            let click = marks.clicks[shown.click_index];
            let point = [click.x * w, click.y * h];
            bounds.add(&[point]);
            draw_click_ripple(&mut self.canvas, point, scale, from_byte(shown.opacity));
        }
        bounds.area(self.canvas.width, self.canvas.height)
    }

    fn cut_premultiplied_patch(&mut self, area: Area) {
        self.patch.clear();
        let row_bytes = self.canvas.width as usize * 4;
        for y in area.top as usize..area.bottom as usize {
            let row = &mut self.canvas.rgba
                [y * row_bytes + area.left as usize * 4..y * row_bytes + area.right as usize * 4];
            for pixel in row.as_chunks_mut::<4>().0 {
                let [r, g, b, a] = *pixel;
                let premultiplied = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
                self.patch.extend_from_slice(&[
                    premultiplied(r),
                    premultiplied(g),
                    premultiplied(b),
                    a,
                ]);
                *pixel = [0; 4];
            }
        }
    }
}

fn write_header(pipe: &mut dyn Write, header: [u32; 4]) -> Result<()> {
    for value in header {
        pipe.write_all(&value.to_le_bytes())?;
    }
    Ok(())
}

fn pixels(stroke: &Stroke, count: usize, w: f32, h: f32) -> Vec<[f32; 2]> {
    stroke
        .normalized_points()
        .into_iter()
        .take(count)
        .map(|[x, y]| [x * w, y * h])
        .collect()
}

#[derive(Default)]
struct Bounds(Option<[f32; 4]>);

impl Bounds {
    fn add(&mut self, points: &[[f32; 2]]) {
        for &[x, y] in points
            .iter()
            .filter(|p| p.iter().all(|value| value.is_finite()))
        {
            let [left, top, right, bottom] = self.0.unwrap_or([x, y, x, y]);
            self.0 = Some([left.min(x), top.min(y), right.max(x), bottom.max(y)]);
        }
    }

    fn area(&self, width: u32, height: u32) -> Option<Area> {
        let [left, top, right, bottom] = self.0?;
        let (w, h) = (width as f32, height as f32);
        let area = Area {
            left: (left - REACH).clamp(0.0, w).floor() as u32,
            top: (top - REACH).clamp(0.0, h).floor() as u32,
            right: (right + REACH).clamp(0.0, w).ceil() as u32,
            bottom: (bottom + REACH).clamp(0.0, h).ceil() as u32,
        };
        (area.left < area.right && area.top < area.bottom).then_some(area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::model::{CaptureMode, SCALE, TargetFrame, TargetInfo, TranscriptData};

    const W: u32 = 640;
    const H: u32 = 400;

    fn stroke(t0: u64, points: &[(f32, f32, i32)]) -> Stroke {
        Stroke {
            t0,
            t1: t0 + points.last().map_or(0, |p| p.2 as u64),
            fw: W,
            fh: H,
            on: None,
            pin: None,
            laser: false,
            shift_released_at: None,
            pts: points
                .iter()
                .flat_map(|&(x, y, t)| [(x * SCALE as f32) as i32, (y * SCALE as f32) as i32, t])
                .collect(),
        }
    }

    fn click(t: u64, x: f32, y: f32) -> InteractionEvent {
        InteractionEvent::Click {
            t,
            x,
            y,
            button: None,
            label: None,
            role: None,
        }
    }

    fn capture(strokes: Vec<Stroke>, events: Vec<InteractionEvent>) -> CaptureBundle {
        CaptureBundle {
            version: 1,
            id: "bespoke-1".into(),
            created_at_ms: 1,
            duration_ms: 3_000,
            target: TargetInfo {
                mode: CaptureMode::Display,
                app: None,
                bundle_id: None,
                window_title: None,
                window_id: None,
                display_id: 1,
                frame: TargetFrame {
                    x: 0.0,
                    y: 0.0,
                    width: f64::from(W),
                    height: f64::from(H),
                    scale: 1.0,
                },
            },
            transcript: TranscriptData::default(),
            note: None,
            strokes,
            marks: Vec::new(),
            events,
            keyframes: Vec::new(),
            contact_sheet: "contact-sheet.png".into(),
            video: None,
            video_offset_ms: 0,
            audio: None,
            windows: Vec::new(),
            cursor: Vec::new(),
            autocrop: None,
        }
    }

    fn clicks(bundle: &CaptureBundle) -> Vec<Click> {
        bundle.events.iter().filter_map(Click::of).collect()
    }

    fn marks<'a>(bundle: &'a CaptureBundle, clicks: &'a [Click]) -> Marks<'a> {
        Marks {
            strokes: &bundle.strokes,
            clicks,
        }
    }

    fn moment(bundle: &CaptureBundle, now: u64) -> Moment {
        Moment::at(marks(bundle, &clicks(bundle)), now)
    }

    fn header(record: &[u8]) -> [u32; 4] {
        let words = record[..16].as_chunks::<4>().0;
        std::array::from_fn(|i| u32::from_le_bytes(words[i]))
    }

    fn solid(points_drawn: usize) -> ShownInk {
        ShownInk {
            stroke_index: 0,
            points_drawn,
            opacity: 255,
        }
    }

    #[test]
    fn ink_appears_as_it_is_drawn_then_fades_out() {
        let bundle = capture(
            vec![stroke(
                500,
                &[(0.1, 0.1, 0), (0.2, 0.2, 100), (0.3, 0.1, 200)],
            )],
            Vec::new(),
        );
        assert!(moment(&bundle, 499).is_empty());
        assert_eq!(moment(&bundle, 610).ink, vec![solid(2)]);
        assert_eq!(moment(&bundle, 1_000).ink, vec![solid(3)]);
        let fading = moment(&bundle, 1_600).ink[0].opacity;
        assert!(fading > 0 && fading < 255, "{fading}");
        assert!(moment(&bundle, 2_000).is_empty());
    }

    #[test]
    fn ink_stays_solid_while_shift_is_held() {
        let mut held = stroke(500, &[(0.1, 0.1, 0), (0.2, 0.2, 100)]);
        held.shift_released_at = Some(5_000);
        let bundle = capture(vec![held], Vec::new());
        assert_eq!(moment(&bundle, 4_999).ink, vec![solid(2)]);
        assert!(moment(&bundle, 5_000).is_empty());
    }

    #[test]
    fn clicks_show_only_after_they_happen() {
        let bundle = capture(Vec::new(), vec![click(1_000, 0.5, 0.5)]);
        assert!(moment(&bundle, 999).is_empty());
        assert_eq!(
            moment(&bundle, 1_000).clicks,
            vec![ShownClick {
                click_index: 0,
                opacity: 255
            }]
        );
        assert!(moment(&bundle, 1_600).is_empty());
    }

    #[test]
    fn a_record_carries_pixels_only_when_the_marks_change() {
        let bundle = capture(vec![stroke(100, &[(0.4, 0.5, 0), (0.6, 0.5, 100)])], vec![]);
        let clicks = clicks(&bundle);
        let marks = marks(&bundle, &clicks);
        let mut painter = Painter::new(W, H);
        let mut record = |now| {
            let mut out = Vec::new();
            painter.write(marks, now, &mut out).unwrap();
            out
        };
        assert_eq!(header(&record(0)), SAME_MARKS, "nothing drawn yet");
        let drawn = record(300);
        let [_, _, width, height] = header(&drawn);
        assert_eq!(drawn.len(), 16 + (width * height * 4) as usize);
        assert_eq!(record(400).len(), 16);
        assert_eq!(header(&record(2_000)), CLEAR_MARKS, "the ink is gone");
    }

    #[test]
    fn a_patch_holds_everything_drawn_and_leaves_the_canvas_clear() {
        let mut pin = stroke(0, &[(0.9, 0.9, 0)]);
        pin.pin = Some(12);
        let mut laser = stroke(0, &[(0.4, 0.2, 0), (0.6, 0.3, 50), (0.7, 0.2, 100)]);
        laser.laser = true;
        let edge = stroke(0, &[(0.0, 0.5, 0), (0.02, 0.6, 100)]);
        for (width, height) in [(W, H), (2_560, 1_600)] {
            for (strokes, events) in [
                (vec![pin.clone()], vec![]),
                (vec![laser.clone()], vec![]),
                (vec![edge.clone()], vec![]),
                (vec![], vec![click(100, 0.5, 0.5)]),
            ] {
                let bundle = capture(strokes, events);
                let clicks = clicks(&bundle);
                let marks = marks(&bundle, &clicks);
                let mut painter = Painter::new(width, height);
                let mut out = Vec::new();
                painter.write(marks, 100, &mut out).unwrap();
                assert!(out[16..].iter().any(|&byte| byte != 0), "drew nothing");
                assert!(
                    painter.canvas.rgba.iter().all(|&byte| byte == 0),
                    "drew outside its area"
                );
            }
        }
    }

    #[test]
    fn a_name_without_mp4_gets_it_and_never_lands_on_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let typed = dir.path().join("Login bug v1.2");
        assert_eq!(movie_path(&typed), dir.path().join("Login bug v1.2.mp4"));
        std::fs::write(dir.path().join("Login bug v1.2.mp4"), b"mine").unwrap();
        assert_eq!(movie_path(&typed), dir.path().join("Login bug v1.2 2.mp4"));
        let chosen = dir.path().join("Login bug v1.2.mp4");
        assert_eq!(
            movie_path(&chosen),
            chosen,
            "the panel asked about this one"
        );
    }

    fn saved_capture(dir: &Path) -> PathBuf {
        let captured = dir.join("bespoke-1.scrawl");
        std::fs::create_dir(&captured).unwrap();
        std::fs::write(
            captured.join("recording.mp4"),
            include_bytes!("testdata/gray_then_blue_at_1s.mp4"),
        )
        .unwrap();
        crate::audio_toolkit::save_wav_file(captured.join("audio.wav"), &[0.1; 16_000]).unwrap();
        let line = stroke(1_000, &[(0.2, 0.25, 0), (0.8, 0.25, 200)]);
        let mut bundle = capture(vec![line], Vec::new());
        bundle.video = Some("recording.mp4".into());
        bundle.video_offset_ms = 500;
        bundle.audio = Some("audio.wav".into());
        std::fs::write(
            captured.join("scrawl.json"),
            serde_json::to_vec(&bundle).unwrap(),
        )
        .unwrap();
        captured
    }

    #[test]
    fn a_movie_that_cannot_be_saved_leaves_the_old_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let captured = saved_capture(dir.path());
        let folder = dir.path().join("locked");
        std::fs::create_dir(&folder).unwrap();
        let out = folder.join("out.mp4");
        std::fs::write(&out, b"mine").unwrap();
        let lock = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        lock(0o555);
        let mut encoded = 0;
        let result = export_video(&captured, &out, |percent| encoded = percent);
        lock(0o755);
        assert!(result.is_err());
        assert_eq!(encoded, 99, "failed before there was a movie to save");
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn the_movie_has_the_marks_the_sound_and_the_whole_length() {
        let dir = tempfile::tempdir().unwrap();
        let captured = saved_capture(dir.path());
        let mut percents = Vec::new();
        let out = export_video(&captured, &dir.path().join("out.mp4"), |p| percents.push(p));
        let out = out.unwrap();
        assert!(percents.is_sorted() && percents.len() > 50, "{percents:?}");
        assert_eq!(percents.last(), Some(&99));
        let movie = std::fs::read(&out).unwrap();
        assert!(movie.windows(4).any(|kind| kind == b"mp4a"), "no sound");

        let frames = helper::frames(&out, &[900, 1_400, 1_600, 2_900]).unwrap();
        let pixel = |frame: usize, x: f32, y: f32| {
            let frame = &frames[frame];
            let (x, y) = (x * frame.width as f32, y * frame.height as f32);
            let at = (y as usize * frame.width as usize + x as usize) * 4;
            [frame.rgba[at], frame.rgba[at + 1], frame.rgba[at + 2]]
        };
        let red = |[r, g, b]: [u8; 3]| r > 180 && g < 120 && b < 120;
        let gray = |[r, g, b]: [u8; 3]| r.abs_diff(g) < 12 && g.abs_diff(b) < 12;
        let blue = |[r, g, b]: [u8; 3]| r < 60 && g < 60 && b > 180;
        assert!(gray(pixel(0, 0.5, 0.25)), "ink before it was drawn");
        assert!(red(pixel(1, 0.5, 0.25)), "no ink over the still screen");
        assert!(gray(pixel(1, 0.5, 0.75)), "ink upside down, or blue early");
        assert!(blue(pixel(2, 0.5, 0.75)), "the recording's offset was lost");
        assert!(blue(pixel(3, 0.5, 0.25)), "ink stayed, or the end is cut");

        let encoded = video_frames(&movie);
        assert!(
            (20..45).contains(&encoded),
            "encoded {encoded} of 90 frames"
        );
    }

    /// The length in the movie's first `mdhd` box, which is the video track's.
    fn video_ms(movie: &[u8]) -> u64 {
        let at = movie.windows(4).position(|kind| kind == b"mdhd").unwrap() + 4;
        let word = |i: usize| {
            u64::from(u32::from_be_bytes(
                movie[at + i * 4..at + i * 4 + 4].try_into().unwrap(),
            ))
        };
        assert_eq!(movie[at], 0, "a 64-bit header");
        word(4) * 1_000 / word(3)
    }

    /// The sample count in the movie's first `stsz` box, which is the video track's.
    fn video_frames(movie: &[u8]) -> u32 {
        let at = movie.windows(4).position(|kind| kind == b"stsz").unwrap();
        u32::from_be_bytes(movie[at + 12..at + 16].try_into().unwrap())
    }

    /// Whether the export of `captured` is blue at 1.2 s. A rendered one turns blue at 1.5 s, because
    /// of the recording's offset. The bare recording, standing in for the marked video, does at 1 s.
    fn blue_at_1200_ms(captured: &Path, out: &Path) -> bool {
        let out = export_video(captured, out, |_| {}).unwrap();
        let frame = &helper::frames(&out, &[1_200]).unwrap()[0];
        let at = (frame.height as usize * 3 / 4 * frame.width as usize) * 4;
        frame.rgba[at + 2] > 180 && frame.rgba[at] < 60
    }

    #[test]
    fn an_export_copies_the_marked_video_and_renders_when_it_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let captured = saved_capture(dir.path());
        assert!(!blue_at_1200_ms(&captured, &dir.path().join("a.mp4")));

        let marked = captured.join(crate::annotate::handoff::MARKED_VIDEO);
        std::fs::copy(captured.join("recording.mp4"), &marked).unwrap();
        let copy = dir.path().join("b.mp4");
        assert!(blue_at_1200_ms(&captured, &copy), "rendered instead");
        let movie = std::fs::read(&copy).unwrap();
        assert!(movie.windows(4).any(|kind| kind == b"mp4a"), "no sound");
        assert_eq!(video_frames(&movie), 2, "encoded the picture again");
        assert_eq!(video_ms(&movie), 3_000, "the last frame doesn't hold");

        std::fs::write(&marked, b"cut short").unwrap();
        assert!(!blue_at_1200_ms(&captured, &dir.path().join("c.mp4")));
    }

    #[test]
    fn a_capture_without_its_recording_does_not_export() {
        let dir = tempfile::tempdir().unwrap();
        let captured = dir.path().join("bespoke-1.scrawl");
        std::fs::create_dir(&captured).unwrap();
        let mut bundle = capture(Vec::new(), Vec::new());
        bundle.video = Some("recording.mp4".into());
        std::fs::write(
            captured.join("scrawl.json"),
            serde_json::to_vec(&bundle).unwrap(),
        )
        .unwrap();
        assert!(!available(&Capture::load(&captured).unwrap()));
        let out = dir.path().join("out.mp4");
        std::fs::write(&out, b"mine").unwrap();
        assert!(export_video(&captured, &out, |_| {}).is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
    }
}
